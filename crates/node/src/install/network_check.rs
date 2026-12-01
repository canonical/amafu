use std::net::Ipv4Addr;
use std::time::Duration;

use amafu_install_wizard::{CheckOutcome, NetworkCheck};
use amafu_installation::answers::NetworkAnswer;
use amafu_network::probes::{resolver_answers, who_has};
use amafu_network::{configure_underlay, prepare_underlay};
use tokio::runtime::Handle;

const LINK_SETTLE: Duration = Duration::from_secs(4);
const PROBE_WAIT: Duration = Duration::from_secs(2);

fn check(label: String, outcome: CheckOutcome) -> NetworkCheck {
    NetworkCheck { label, outcome }
}

fn address_is_free(interface: &str, address: Ipv4Addr, what: &str) -> NetworkCheck {
    let label = format!("{what} {address} is free");
    let outcome = match who_has(interface, Ipv4Addr::UNSPECIFIED, address, PROBE_WAIT) {
        Ok(None) => CheckOutcome::Passed,
        Ok(Some(owner)) => CheckOutcome::Failed(format!("{owner} answers for it")),
        Err(error) => CheckOutcome::Warning(format!("it cannot be probed: {error}")),
    };
    check(label, outcome)
}

fn gateway_answers(interface: &str, address: Ipv4Addr, gateway: Ipv4Addr) -> NetworkCheck {
    let outcome = match who_has(interface, address, gateway, PROBE_WAIT) {
        Ok(Some(_)) => CheckOutcome::Passed,
        Ok(None) => CheckOutcome::Warning(String::from("no answer to ARP")),
        Err(error) => CheckOutcome::Warning(format!("it cannot be probed: {error}")),
    };
    check(format!("the gateway {gateway} answers"), outcome)
}

fn resolver_check(resolver: Ipv4Addr) -> NetworkCheck {
    let outcome = if resolver_answers(resolver, PROBE_WAIT) {
        CheckOutcome::Passed
    } else {
        CheckOutcome::Warning(String::from("no answer to a DNS query"))
    };
    check(format!("the DNS server {resolver} answers"), outcome)
}

pub fn check_network(
    runtime: &Handle,
    network: &NetworkAnswer,
    cluster_address: Option<Ipv4Addr>,
) -> Vec<NetworkCheck> {
    let underlay = network.underlay();
    let interface = match runtime.block_on(prepare_underlay(&underlay)) {
        Ok(interface) => interface,
        Err(error) => {
            return vec![check(
                format!("the interface {} comes up", network.interface_name()),
                CheckOutcome::Failed(error.to_string()),
            )];
        }
    };
    std::thread::sleep(LINK_SETTLE);
    let mut checks = vec![check(format!("the interface {interface} comes up"), CheckOutcome::Passed)];
    checks.push(address_is_free(&interface, network.address.address, "the address"));
    if let Some(cluster_address) = cluster_address {
        checks.push(address_is_free(&interface, cluster_address, "the cluster address"));
    }
    if checks.iter().any(|done| matches!(done.outcome, CheckOutcome::Failed(_))) {
        return checks;
    }
    if let Err(error) = runtime.block_on(configure_underlay(&underlay)) {
        checks.push(check(String::from("the address is set"), CheckOutcome::Failed(error.to_string())));
        return checks;
    }
    if let Some(gateway) = network.gateway {
        checks.push(gateway_answers(&interface, network.address.address, gateway));
    }
    checks.extend(network.resolvers.iter().map(|resolver| resolver_check(*resolver)));
    checks
}
