use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use amafu_domain::kinds::node::NodeRole;
use amafu_domain::{NodeName, ZoneName};
use amafu_install_wizard::Invitation;
use amafu_installation::answers::NetworkAnswer;
use amafu_installation::configuration::API_PORT;
use amafu_joining::wire::{
    DISCOVERY_PORT, DISCOVERY_QUESTION, DiscoveryAnswer, EXCHANGE_PATH, ExchangeRequest, ExchangeResponse,
    FINISH_PATH, FinishRequest, FinishResponse, InvitationDetails,
};
use amafu_joining::{JoinCode, NodeExchange, SharedKey, Side};
use amafu_node_configuration::NodeConfiguration;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::runtime::Handle;

use crate::joining::JoinRequest;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const DISCOVERY_WAIT: Duration = Duration::from_secs(3);
const LINK_SETTLE: Duration = Duration::from_secs(4);

struct PendingJoin {
    api: String,
    session: String,
    key: SharedKey,
}

#[derive(Clone)]
pub struct Joiner {
    runtime: Handle,
    pending: Arc<Mutex<Option<PendingJoin>>>,
}

fn role_named(name: &str) -> Option<NodeRole> {
    match name {
        "core" => Some(NodeRole::Core),
        "compute" => Some(NodeRole::Compute),
        "dashboard" => Some(NodeRole::Dashboard),
        _ => None,
    }
}

fn discover(interface: &str) -> Result<DiscoveryAnswer, String> {
    let socket =
        socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))
            .map_err(|error| error.to_string())?;
    socket
        .bind_device(Some(interface.as_bytes()))
        .map_err(|error| format!("{interface} cannot be used: {error}"))?;
    socket.set_broadcast(true).map_err(|error| error.to_string())?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0).into()).map_err(|error| error.to_string())?;
    let socket: UdpSocket = socket.into();
    socket.set_read_timeout(Some(DISCOVERY_WAIT)).map_err(|error| error.to_string())?;
    socket
        .send_to(DISCOVERY_QUESTION, SocketAddrV4::new(Ipv4Addr::BROADCAST, DISCOVERY_PORT))
        .map_err(|error| error.to_string())?;
    let mut answer = [0_u8; 512];
    let length = socket
        .recv(&mut answer)
        .map_err(|_| String::from("no cluster answered on this network; type its address"))?;
    serde_json::from_slice(&answer[..length])
        .map_err(|_| String::from("an answer on the network cannot be read"))
}

impl Joiner {
    #[must_use]
    pub fn new(runtime: Handle) -> Self {
        Self { runtime, pending: Arc::new(Mutex::new(None)) }
    }

    fn post<Request: Serialize, Answer: DeserializeOwned>(
        &self,
        url: String,
        request: &Request,
    ) -> Result<Answer, String> {
        let tls = amafu_client_tls::self_signed().map_err(|error| error.to_string())?;
        let client = reqwest::Client::builder()
            .use_preconfigured_tls(tls)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|error| error.to_string())?;
        let body = serde_json::to_vec(request).map_err(|error| error.to_string())?;
        self.runtime.block_on(async move {
            let response = client
                .post(&url)
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(body)
                .send()
                .await
                .map_err(|error| format!("the cluster cannot be reached: {error}"))?;
            let status = response.status();
            let answer: serde_json::Value = response.json().await.unwrap_or_default();
            if !status.is_success() {
                return Err(answer["error"]
                    .as_str()
                    .unwrap_or("the cluster refused the join code")
                    .to_owned());
            }
            serde_json::from_value(answer).map_err(|error| error.to_string())
        })
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, Option<PendingJoin>> {
        self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn check(
        &self,
        code: &str,
        address: Option<Ipv4Addr>,
        network: &NetworkAnswer,
    ) -> Result<Invitation, String> {
        let code: JoinCode =
            code.parse().map_err(|error: amafu_joining::code::InvalidCode| error.to_string())?;
        let api = match address {
            Some(address) => format!("https://{address}:{API_PORT}"),
            None => discover(&network.interface_name())?.api,
        };
        let (exchange, message) = NodeExchange::start(&code);
        let response: ExchangeResponse = self.post(
            format!("{api}{EXCHANGE_PATH}"),
            &ExchangeRequest { invitation: code.invitation(), message },
        )?;
        let key = exchange.finish(&response.message).map_err(|error| error.to_string())?;
        key.check_confirmation(Side::Cluster, &response.confirmation)
            .map_err(|_| String::from("The code is wrong, or belongs to another cluster."))?;
        let details: InvitationDetails = key
            .open(&response.details)
            .ok()
            .and_then(|plain| serde_json::from_slice(&plain).ok())
            .ok_or("the cluster's answer cannot be read")?;
        let invitation = Invitation {
            cluster: details.cluster,
            roles: details.roles.iter().filter_map(|role| role_named(role)).collect::<BTreeSet<_>>(),
            zone: details.zone.and_then(|zone| ZoneName::new(zone).ok()),
            proposed_name: NodeName::new(details.proposed_name).map_err(|error| error.to_string())?,
            minutes_left: details.minutes_left,
        };
        *self.pending() = Some(PendingJoin { api, session: response.session, key });
        Ok(invitation)
    }

    pub fn finish(&self, name: &NodeName, network: &NetworkAnswer) -> anyhow::Result<NodeConfiguration> {
        let pending = self
            .pending()
            .take()
            .ok_or_else(|| anyhow::anyhow!("the join code was not checked with the cluster"))?;
        let request = JoinRequest { name: name.clone(), underlay: network.underlay() };
        let sealed = pending.key.seal(&serde_json::to_vec(&request)?)?;
        let finish = FinishRequest {
            session: pending.session,
            confirmation: pending.key.confirmation(Side::Node),
            request: sealed,
        };
        let response: FinishResponse = self
            .post(format!("{}{FINISH_PATH}", pending.api), &finish)
            .map_err(|error| anyhow::anyhow!(error))?;
        let configuration = pending.key.open(&response.configuration)?;
        Ok(NodeConfiguration::parse(std::str::from_utf8(&configuration)?)?)
    }

    pub fn configure(&self, network: &NetworkAnswer) -> anyhow::Result<()> {
        self.runtime.block_on(amafu_network::configure_underlay(&network.underlay()))?;
        std::thread::sleep(LINK_SETTLE);
        Ok(())
    }

    #[must_use]
    pub fn is_checked(&self) -> bool {
        self.pending().is_some()
    }
}
