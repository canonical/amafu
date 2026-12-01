use amafu_domain::MacAddress;
use rtnetlink::packet_route::link::{BondLacpRate, BondMode as KernelBondMode, BondXmitHashPolicy};
use rtnetlink::{Handle, LinkBond, LinkUnspec, LinkVlan};
use serde::{Deserialize, Serialize};

pub const BOND_NAME: &str = "bond0";
pub const LONGEST_INTERFACE_NAME: usize = 15;
pub const LOWEST_VLAN: u16 = 1;
pub const HIGHEST_VLAN: u16 = 4094;
const LINK_MONITOR_MILLISECONDS: u32 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BondMode {
    #[default]
    #[serde(rename = "active-backup")]
    ActiveBackup,
    #[serde(rename = "802.3ad")]
    Lacp,
    #[serde(rename = "balance-xor")]
    BalanceXor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum HashPolicy {
    #[serde(rename = "layer2")]
    Layer2,
    #[serde(rename = "layer2+3")]
    Layer23,
    #[default]
    #[serde(rename = "layer3+4")]
    Layer34,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LacpRate {
    #[default]
    Fast,
    Slow,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BondConfiguration {
    #[serde(default)]
    pub mode: BondMode,
    pub members: Vec<MacAddress>,
    #[serde(default)]
    pub hash_policy: HashPolicy,
    #[serde(default)]
    pub lacp_rate: LacpRate,
}

impl BondMode {
    #[must_use]
    pub fn hashes(self) -> bool {
        matches!(self, Self::Lacp | Self::BalanceXor)
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::ActiveBackup => "active-backup",
            Self::Lacp => "802.3ad",
            Self::BalanceXor => "balance-xor",
        }
    }
}

#[must_use]
pub fn vlan_name(parent: &str, vlan: u16) -> String {
    let dotted = format!("{parent}.{vlan}");
    if dotted.len() <= LONGEST_INTERFACE_NAME { dotted } else { format!("vlan{vlan}") }
}

#[must_use]
pub fn is_valid_vlan(vlan: u16) -> bool {
    (LOWEST_VLAN..=HIGHEST_VLAN).contains(&vlan)
}

fn kernel_mode(mode: BondMode) -> KernelBondMode {
    match mode {
        BondMode::ActiveBackup => KernelBondMode::ActiveBackup,
        BondMode::Lacp => KernelBondMode::Ieee8023Ad,
        BondMode::BalanceXor => KernelBondMode::BalanceXor,
    }
}

fn kernel_hash_policy(policy: HashPolicy) -> BondXmitHashPolicy {
    match policy {
        HashPolicy::Layer2 => BondXmitHashPolicy::Layer2,
        HashPolicy::Layer23 => BondXmitHashPolicy::Layer23,
        HashPolicy::Layer34 => BondXmitHashPolicy::Layer34,
    }
}

fn kernel_lacp_rate(rate: LacpRate) -> BondLacpRate {
    match rate {
        LacpRate::Fast => BondLacpRate::Fast,
        LacpRate::Slow => BondLacpRate::Slow,
    }
}

pub async fn create_bond(handle: &Handle, bond: &BondConfiguration) -> Result<(), rtnetlink::Error> {
    let mut builder = LinkBond::new(BOND_NAME).mode(kernel_mode(bond.mode)).miimon(LINK_MONITOR_MILLISECONDS);
    if bond.mode.hashes() {
        builder = builder.xmit_hash_policy(kernel_hash_policy(bond.hash_policy));
    }
    if bond.mode == BondMode::Lacp {
        builder = builder.ad_lacp_rate(kernel_lacp_rate(bond.lacp_rate));
    }
    handle.link().add(builder.build()).execute().await
}

pub async fn enslave(handle: &Handle, member: u32, bond: u32) -> Result<(), rtnetlink::Error> {
    handle.link().set(LinkUnspec::new_with_index(member).down().build()).execute().await?;
    handle.link().set(LinkUnspec::new_with_index(member).controller(bond).build()).execute().await?;
    handle.link().set(LinkUnspec::new_with_index(member).up().build()).execute().await
}

pub async fn create_vlan(
    handle: &Handle,
    name: &str,
    parent: u32,
    vlan: u16,
) -> Result<(), rtnetlink::Error> {
    handle.link().add(LinkVlan::new(name, parent, vlan).build()).execute().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vlan_interfaces_fit_the_kernel_name_limit() {
        assert_eq!(vlan_name("bond0", 120), "bond0.120");
        assert_eq!(vlan_name("enp5s0", 4094), "enp5s0.4094");
        assert_eq!(vlan_name("enx3cecef000001", 120), "vlan120");
        assert!(is_valid_vlan(1) && is_valid_vlan(4094) && !is_valid_vlan(0) && !is_valid_vlan(4095));
    }

    #[test]
    fn a_bond_reads_with_its_defaults() {
        let bond: BondConfiguration =
            serde_yaml_ng::from_str("members: [\"3c:ec:ef:00:00:01\", \"3c:ec:ef:00:00:02\"]\n").unwrap();
        assert_eq!(bond.mode, BondMode::ActiveBackup);
        assert_eq!(bond.hash_policy, HashPolicy::Layer34);
        let lacp: BondConfiguration =
            serde_yaml_ng::from_str("mode: 802.3ad\nlacp_rate: slow\nmembers: []\n").unwrap();
        assert_eq!((lacp.mode, lacp.lacp_rate), (BondMode::Lacp, LacpRate::Slow));
    }
}
