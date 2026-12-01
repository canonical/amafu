use std::fmt;
use std::net::{IpAddr, Ipv4Addr};
use std::str::FromStr;

use amafu_domain::MacAddress;
use futures::TryStreamExt;
use rtnetlink::packet_route::link::{LinkAttribute, LinkFlags, LinkMessage};
use rtnetlink::{Handle, LinkUnspec, RouteMessageBuilder, new_connection};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::links::{BOND_NAME, BondConfiguration, create_bond, create_vlan, enslave, vlan_name};

const LOOPBACK: &str = "lo";
const ALREADY_EXISTS: i32 = -17;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StaticAddress {
    pub address: Ipv4Addr,
    pub prefix_length: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not an IPv4 address with a prefix length, such as 10.0.0.5/24")]
pub struct InvalidStaticAddress(String);

impl FromStr for StaticAddress {
    type Err = InvalidStaticAddress;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidStaticAddress(value.to_owned());
        let (address, prefix_length) = value.split_once('/').ok_or_else(invalid)?;
        let address = address.parse().map_err(|_| invalid())?;
        let prefix_length = prefix_length.parse().ok().filter(|length| *length <= 32).ok_or_else(invalid)?;
        Ok(Self { address, prefix_length })
    }
}

impl fmt::Display for StaticAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.address, self.prefix_length)
    }
}

impl Serialize for StaticAddress {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for StaticAddress {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnderlayConfiguration {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<MacAddress>,
    pub address: StaticAddress,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<Ipv4Addr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtu: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bond: Option<BondConfiguration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vlan: Option<u16>,
}

impl UnderlayConfiguration {
    #[must_use]
    pub fn on_interface(interface: &str, address: StaticAddress) -> Self {
        Self {
            interface: Some(interface.to_owned()),
            mac: None,
            address,
            gateway: None,
            mtu: None,
            bond: None,
            vlan: None,
        }
    }

    #[must_use]
    pub fn is_layered(&self) -> bool {
        self.bond.is_some() || self.vlan.is_some()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum UnderlayError {
    #[error("the netlink socket cannot be opened: {0}")]
    Connection(std::io::Error),
    #[error("no network interface named {0} exists")]
    MissingInterface(String),
    #[error("no network interface has the address {0}")]
    MissingAddress(MacAddress),
    #[error("no network interface other than loopback exists")]
    NoInterface,
    #[error("none of the bond's members is present")]
    EmptyBond,
    #[error("netlink refused a request: {0}")]
    Netlink(#[from] rtnetlink::Error),
}

fn link_name(link: &LinkMessage) -> Option<&str> {
    link.attributes.iter().find_map(|attribute| match attribute {
        LinkAttribute::IfName(name) => Some(name.as_str()),
        _ => None,
    })
}

fn ignore_existing(result: Result<(), rtnetlink::Error>) -> Result<(), UnderlayError> {
    match result {
        Err(rtnetlink::Error::NetlinkError(message)) if message.raw_code() == ALREADY_EXISTS => Ok(()),
        other => Ok(other?),
    }
}

async fn links(handle: &Handle) -> Result<Vec<LinkMessage>, UnderlayError> {
    Ok(handle.link().get().execute().try_collect().await?)
}

async fn bring_up_index(handle: &Handle, index: u32) -> Result<(), UnderlayError> {
    Ok(handle.link().set(LinkUnspec::new_with_index(index).up().build()).execute().await?)
}

fn mac_of(bytes: &[u8]) -> Option<MacAddress> {
    <[u8; 6]>::try_from(bytes).ok().map(MacAddress::new)
}

fn hardware_address(link: &LinkMessage) -> Option<MacAddress> {
    let permanent = link.attributes.iter().find_map(|attribute| match attribute {
        LinkAttribute::PermAddress(bytes) => mac_of(bytes),
        _ => None,
    });
    permanent.or_else(|| {
        link.attributes.iter().find_map(|attribute| match attribute {
            LinkAttribute::Address(bytes) => mac_of(bytes),
            _ => None,
        })
    })
}

fn choose_configured<'links>(
    links: &'links [LinkMessage],
    configuration: &UnderlayConfiguration,
) -> Result<&'links LinkMessage, UnderlayError> {
    match configuration.mac {
        Some(mac) => links
            .iter()
            .find(|link| hardware_address(link) == Some(mac))
            .ok_or(UnderlayError::MissingAddress(mac)),
        None => choose_interface(links, configuration.interface.as_deref()),
    }
}

fn choose_interface<'links>(
    links: &'links [LinkMessage],
    wanted: Option<&str>,
) -> Result<&'links LinkMessage, UnderlayError> {
    match wanted {
        Some(name) => links
            .iter()
            .find(|link| link_name(link) == Some(name))
            .ok_or_else(|| UnderlayError::MissingInterface(name.to_owned())),
        None => links
            .iter()
            .find(|link| !link.header.flags.contains(LinkFlags::Loopback))
            .ok_or(UnderlayError::NoInterface),
    }
}

pub async fn bring_up(interface: Option<&str>) -> Result<String, UnderlayError> {
    let unspecified = StaticAddress { address: Ipv4Addr::UNSPECIFIED, prefix_length: 0 };
    let configuration = interface.map(|name| UnderlayConfiguration::on_interface(name, unspecified));
    bring_up_underlay(configuration.as_ref()).await
}

pub async fn bring_up_underlay(
    configuration: Option<&UnderlayConfiguration>,
) -> Result<String, UnderlayError> {
    let (connection, handle, _) = new_connection().map_err(UnderlayError::Connection)?;
    let connection_task = tokio::spawn(connection);
    let result = async {
        let all_links = links(&handle).await?;
        if let Some(loopback) = all_links.iter().find(|link| link_name(link) == Some(LOOPBACK)) {
            bring_up_index(&handle, loopback.header.index).await?;
        }
        let chosen = match configuration {
            Some(configuration) if configuration.is_layered() => {
                let name = configured_name(&all_links, configuration)?;
                choose_interface(&all_links, Some(&name))?
            }
            Some(configuration) => choose_configured(&all_links, configuration)?,
            None => choose_interface(&all_links, None)?,
        };
        bring_up_index(&handle, chosen.header.index).await?;
        Ok(link_name(chosen).unwrap_or_default().to_owned())
    }
    .await;
    connection_task.abort();
    result
}

pub async fn configure_underlay(configuration: &UnderlayConfiguration) -> Result<String, UnderlayError> {
    let (connection, handle, _) = new_connection().map_err(UnderlayError::Connection)?;
    let connection_task = tokio::spawn(connection);
    let result = apply(&handle, configuration).await;
    connection_task.abort();
    result
}

fn index_of(links: &[LinkMessage], name: &str) -> Option<u32> {
    links.iter().find(|link| link_name(link) == Some(name)).map(|link| link.header.index)
}

fn base_name(links: &[LinkMessage], configuration: &UnderlayConfiguration) -> Result<String, UnderlayError> {
    if configuration.bond.is_some() {
        return Ok(BOND_NAME.to_owned());
    }
    Ok(link_name(choose_configured(links, configuration)?).unwrap_or_default().to_owned())
}

fn configured_name(
    links: &[LinkMessage],
    configuration: &UnderlayConfiguration,
) -> Result<String, UnderlayError> {
    let base = base_name(links, configuration)?;
    Ok(configuration.vlan.map_or(base.clone(), |vlan| vlan_name(&base, vlan)))
}

async fn set_mtu(handle: &Handle, index: u32, mtu: Option<u32>) -> Result<(), UnderlayError> {
    if let Some(mtu) = mtu {
        handle.link().set(LinkUnspec::new_with_index(index).mtu(mtu).build()).execute().await?;
    }
    Ok(())
}

async fn bond_up(handle: &Handle, bond: &BondConfiguration, mtu: Option<u32>) -> Result<u32, UnderlayError> {
    if bond.members.is_empty() {
        return Err(UnderlayError::EmptyBond);
    }
    let existing = links(handle).await?;
    let mut members = Vec::new();
    for mac in &bond.members {
        let found = existing
            .iter()
            .find(|link| hardware_address(link) == Some(*mac) && link_name(link) != Some(BOND_NAME));
        if let Some(link) = found {
            members.push(link.header.index);
        } else {
            tracing::warn!(%mac, "a bond member is missing; the bond comes up without it");
        }
    }
    if members.is_empty() {
        return Err(UnderlayError::EmptyBond);
    }
    if let Some(stale) = index_of(&existing, BOND_NAME) {
        handle.link().del(stale).execute().await?;
    }
    create_bond(handle, bond).await?;
    let index = index_of(&links(handle).await?, BOND_NAME)
        .ok_or_else(|| UnderlayError::MissingInterface(BOND_NAME.to_owned()))?;
    for member in members {
        enslave(handle, member, index).await?;
    }
    set_mtu(handle, index, mtu).await?;
    bring_up_index(handle, index).await?;
    Ok(index)
}

async fn base_up(
    handle: &Handle,
    configuration: &UnderlayConfiguration,
) -> Result<(u32, String), UnderlayError> {
    if let Some(bond) = &configuration.bond {
        return Ok((bond_up(handle, bond, configuration.mtu).await?, BOND_NAME.to_owned()));
    }
    let all_links = links(handle).await?;
    let interface = choose_configured(&all_links, configuration)?;
    let index = interface.header.index;
    let name = link_name(interface).unwrap_or_default().to_owned();
    set_mtu(handle, index, configuration.mtu).await?;
    bring_up_index(handle, index).await?;
    Ok((index, name))
}

async fn vlan_up(
    handle: &Handle,
    parent: (u32, &str),
    vlan: u16,
    mtu: Option<u32>,
) -> Result<(u32, String), UnderlayError> {
    let name = vlan_name(parent.1, vlan);
    if index_of(&links(handle).await?, &name).is_none() {
        ignore_existing(create_vlan(handle, &name, parent.0, vlan).await)?;
    }
    let index = index_of(&links(handle).await?, &name)
        .ok_or_else(|| UnderlayError::MissingInterface(name.clone()))?;
    set_mtu(handle, index, mtu).await?;
    bring_up_index(handle, index).await?;
    Ok((index, name))
}

async fn links_up(
    handle: &Handle,
    configuration: &UnderlayConfiguration,
) -> Result<(u32, String), UnderlayError> {
    let all_links = links(handle).await?;
    if let Some(loopback) = all_links.iter().find(|link| link_name(link) == Some(LOOPBACK)) {
        bring_up_index(handle, loopback.header.index).await?;
    }
    let (base_index, base) = base_up(handle, configuration).await?;
    match configuration.vlan {
        Some(vlan) => vlan_up(handle, (base_index, &base), vlan, configuration.mtu).await,
        None => Ok((base_index, base)),
    }
}

pub async fn prepare_underlay(configuration: &UnderlayConfiguration) -> Result<String, UnderlayError> {
    let (connection, handle, _) = new_connection().map_err(UnderlayError::Connection)?;
    let connection_task = tokio::spawn(connection);
    let result = links_up(&handle, configuration).await.map(|(_, name)| name);
    connection_task.abort();
    result
}

async fn apply(handle: &Handle, configuration: &UnderlayConfiguration) -> Result<String, UnderlayError> {
    let (index, name) = links_up(handle, configuration).await?;
    let address = configuration.address;
    ignore_existing(
        handle.address().add(index, IpAddr::V4(address.address), address.prefix_length).execute().await,
    )?;
    if let Some(gateway) = configuration.gateway {
        let route = RouteMessageBuilder::<Ipv4Addr>::new().gateway(gateway).output_interface(index).build();
        ignore_existing(handle.route().add(route).execute().await)?;
    }
    tracing::info!(interface = %name, %address, gateway = ?configuration.gateway, "the underlay is configured");
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_addresses_parse_and_print() {
        let address: StaticAddress = "10.215.2.50/24".parse().unwrap();
        assert_eq!(address, StaticAddress { address: Ipv4Addr::new(10, 215, 2, 50), prefix_length: 24 });
        assert_eq!(address.to_string(), "10.215.2.50/24");
        for invalid in ["10.215.2.50", "10.215.2.50/33", "nonsense/24", "10.215.2/24"] {
            assert!(invalid.parse::<StaticAddress>().is_err(), "{invalid}");
        }
    }

    #[test]
    fn the_configuration_reads_from_yaml() {
        let configuration: UnderlayConfiguration =
            serde_yaml_ng::from_str("address: 10.215.2.50/24\ngateway: 10.215.2.1\n").unwrap();
        assert_eq!(configuration.interface, None);
        assert_eq!(configuration.gateway, Some(Ipv4Addr::new(10, 215, 2, 1)));
    }
}
