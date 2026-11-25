use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::path::Path;

use amafu_domain::kinds::cluster_address::ClusterAddressSpecification;
use amafu_domain::kinds::node::NodeRole;
use amafu_domain::node_image::NodeImage;
use amafu_domain::{NodeName, Sha256Digest, ZoneName};
use amafu_network::UnderlayConfiguration;
use serde::{Deserialize, Serialize};

pub const SUPPORTED_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallDescription {
    pub version: u32,
    pub cluster: ClusterSection,
    pub maas: MaasSection,
    pub machines: Vec<MachineSection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterSection {
    pub name: String,
    pub image: NodeImage,
    pub boot_loader: BootLoader,
    pub image_keys: Vec<String>,
    #[serde(default)]
    pub resolvers: Vec<Ipv4Addr>,
    #[serde(default = "default_confirm_after_seconds")]
    pub confirm_after_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "optional_text")]
    pub address: Option<ClusterAddressSpecification>,
}

mod optional_text {
    use std::fmt::Display;
    use std::str::FromStr;

    use serde::{Deserialize, Deserializer, Serializer};

    #[allow(clippy::ref_option)]
    pub fn serialize<S: Serializer, T: Display>(value: &Option<T>, serializer: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => serializer.collect_str(value),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
    where
        D: Deserializer<'de>,
        T: FromStr<Err: Display>,
    {
        Option::<String>::deserialize(deserializer)?
            .map(|text| text.parse().map_err(serde::de::Error::custom))
            .transpose()
    }
}

fn default_confirm_after_seconds() -> u64 {
    120
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootLoader {
    pub url: String,
    pub digest: Sha256Digest,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MaasSection {
    pub url: String,
    pub api_key: String,
    #[serde(default)]
    pub certificate_authority: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineSection {
    pub hostname: String,
    pub node: NodeName,
    pub roles: BTreeSet<NodeRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<ZoneName>,
    pub underlay: UnderlayConfiguration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub management: Option<UnderlayConfiguration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<UnderlayConfiguration>,
}

impl MachineSection {
    #[must_use]
    pub fn is_core(&self) -> bool {
        self.roles.contains(&NodeRole::Core)
    }

    #[must_use]
    pub fn underlay_address(&self) -> Ipv4Addr {
        self.underlay.address.address
    }

    #[must_use]
    pub fn reachable_address(&self) -> Ipv4Addr {
        self.management
            .as_ref()
            .map_or_else(|| self.underlay_address(), |management| management.address.address)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DescriptionError {
    #[error("the install description cannot be read: {0}")]
    Read(#[from] std::io::Error),
    #[error("the install description is malformed: {0}")]
    Malformed(#[from] serde_yaml_ng::Error),
    #[error("install description version {0} is not supported")]
    UnsupportedVersion(u32),
    #[error("the cluster needs at least one core member")]
    NoCore,
    #[error("{0} is named more than once")]
    Duplicate(String),
    #[error("the MAAS API key must be three parts joined by colons")]
    MalformedApiKey,
}

impl InstallDescription {
    pub fn parse(contents: &str) -> Result<Self, DescriptionError> {
        let description: Self = serde_yaml_ng::from_str(contents)?;
        if description.version != SUPPORTED_VERSION {
            return Err(DescriptionError::UnsupportedVersion(description.version));
        }
        if !description.machines.iter().any(MachineSection::is_core) {
            return Err(DescriptionError::NoCore);
        }
        let mut seen = BTreeSet::new();
        for machine in &description.machines {
            for name in [machine.hostname.clone(), machine.node.to_string()] {
                if !seen.insert(name.clone()) {
                    return Err(DescriptionError::Duplicate(name));
                }
            }
        }
        if description.maas.api_key.split(':').count() != 3 {
            return Err(DescriptionError::MalformedApiKey);
        }
        Ok(description)
    }

    pub fn load(path: &Path) -> Result<Self, DescriptionError> {
        Self::parse(&std::fs::read_to_string(path)?)
    }

    #[must_use]
    pub fn roles_of(&self, machine: &MachineSection) -> BTreeSet<NodeRole> {
        let mut roles = machine.roles.clone();
        if machine.is_core() && self.cluster.address.is_some() {
            roles.insert(NodeRole::Dashboard);
        }
        roles
    }

    pub fn core_members(&self) -> impl Iterator<Item = &MachineSection> {
        self.machines.iter().filter(|machine| machine.is_core())
    }

    #[must_use]
    pub fn ordered_nodes(&self) -> Vec<NodeName> {
        let (core, others): (Vec<&MachineSection>, Vec<&MachineSection>) =
            self.machines.iter().partition(|machine| machine.is_core());
        core.into_iter().chain(others).map(|machine| machine.node.clone()).collect()
    }

    #[must_use]
    pub fn machine(&self, node: &NodeName) -> Option<&MachineSection> {
        self.machines.iter().find(|machine| machine.node == *node)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESCRIPTION: &str = r#"
version: 1
cluster:
  name: lab
  image:
    version: 0.2.0
    feature_level: 1
    digest: sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
    size_bytes: 1024
    url: http://images.lab/node-image.tar
    signature: "00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000"
  boot_loader:
    url: http://images.lab/boot-loader.tar
    digest: sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
  image_keys: []
maas:
  url: http://maas.lab:5240/MAAS
  api_key: consumer:token:secret
machines:
  - hostname: amafu-1
    node: node-1
    roles: [compute]
    underlay: { address: 10.0.1.11/24 }
  - hostname: amafu-0
    node: node-0
    roles: [core, compute]
    underlay: { address: 10.0.1.10/24 }
"#;

    #[test]
    fn core_members_are_deployed_first() {
        let description = InstallDescription::parse(DESCRIPTION).unwrap();
        let order: Vec<String> = description.ordered_nodes().iter().map(ToString::to_string).collect();
        assert_eq!(order, vec!["node-0", "node-1"]);
    }

    #[test]
    fn the_cluster_address_is_written_with_its_prefix_length() {
        assert_eq!(InstallDescription::parse(DESCRIPTION).unwrap().cluster.address, None);
        let with_address =
            DESCRIPTION.replace("  image_keys: []", "  image_keys: []\n  address: 10.20.0.50/24");
        let address = InstallDescription::parse(&with_address).unwrap().cluster.address.unwrap();
        assert_eq!(address.to_string(), "10.20.0.50/24");
        let malformed = DESCRIPTION.replace("  image_keys: []", "  image_keys: []\n  address: 10.20.0.50");
        assert!(InstallDescription::parse(&malformed).is_err());
    }

    #[test]
    fn core_members_serve_the_dashboard_when_the_cluster_has_an_address() {
        let roles = |description: &InstallDescription, hostname: &str| {
            let machine = description.machines.iter().find(|machine| machine.hostname == hostname).unwrap();
            description.roles_of(machine)
        };
        let without_address = InstallDescription::parse(DESCRIPTION).unwrap();
        assert!(!roles(&without_address, "amafu-0").contains(&NodeRole::Dashboard));
        let with_address = InstallDescription::parse(
            &DESCRIPTION.replace("  image_keys: []", "  image_keys: []\n  address: 10.0.1.50/24"),
        )
        .unwrap();
        assert!(roles(&with_address, "amafu-0").contains(&NodeRole::Dashboard));
        assert_eq!(roles(&with_address, "amafu-1"), BTreeSet::from([NodeRole::Compute]));
    }

    #[test]
    fn a_cluster_without_core_or_with_duplicates_is_refused() {
        let without_core = DESCRIPTION.replace("[core, compute]", "[compute]");
        assert!(matches!(InstallDescription::parse(&without_core), Err(DescriptionError::NoCore)));
        let duplicate = DESCRIPTION.replace("hostname: amafu-0", "hostname: amafu-1");
        assert!(matches!(InstallDescription::parse(&duplicate), Err(DescriptionError::Duplicate(_))));
        let bad_key = DESCRIPTION.replace("consumer:token:secret", "secret");
        assert!(matches!(InstallDescription::parse(&bad_key), Err(DescriptionError::MalformedApiKey)));
    }
}
