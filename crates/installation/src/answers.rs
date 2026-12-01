use std::collections::BTreeSet;
use std::net::Ipv4Addr;
use std::path::Path;

use amafu_domain::kinds::node::NodeRole;
use amafu_domain::{NodeName, ZoneName};
use amafu_network::{StaticAddress, UnderlayConfiguration};
use serde::{Deserialize, Serialize};

use crate::layout::DiskUse;

pub const ANSWERS_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answers {
    pub version: u32,
    #[serde(with = "serde_yaml_ng::with::singleton_map")]
    pub cluster: ClusterAnswer,
    pub network: NetworkAnswer,
    pub disk: DiskAnswer,
    pub node: NodeAnswer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum ClusterAnswer {
    Create {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        address: Option<StaticAddress>,
    },
    Join {
        code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        address: Option<Ipv4Addr>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkAnswer {
    pub interface: String,
    pub address: StaticAddress,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway: Option<Ipv4Addr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolvers: Vec<Ipv4Addr>,
}

impl NetworkAnswer {
    #[must_use]
    pub fn underlay(&self) -> UnderlayConfiguration {
        UnderlayConfiguration {
            interface: Some(self.interface.clone()),
            mac: None,
            address: self.address,
            gateway: self.gateway,
            mtu: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiskAnswer {
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_gibibytes: Option<u64>,
}

impl DiskAnswer {
    #[must_use]
    pub fn new(device: String, disk_use: DiskUse) -> Self {
        let data_gibibytes = match disk_use {
            DiskUse::Whole => None,
            DiskUse::Split { data_gibibytes } => Some(data_gibibytes),
        };
        Self { device, data_gibibytes }
    }

    #[must_use]
    pub fn disk_use(&self) -> DiskUse {
        self.data_gibibytes.map_or(DiskUse::Whole, |data_gibibytes| DiskUse::Split { data_gibibytes })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeAnswer {
    pub name: NodeName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<ZoneName>,
    #[serde(default = "default_roles")]
    pub roles: BTreeSet<NodeRole>,
}

fn default_roles() -> BTreeSet<NodeRole> {
    BTreeSet::from([NodeRole::Core, NodeRole::Compute])
}

#[derive(Debug, thiserror::Error)]
pub enum AnswersError {
    #[error("the answer file cannot be read: {0}")]
    Read(#[from] std::io::Error),
    #[error("the answer file is not valid: {0}")]
    Invalid(String),
}

impl Answers {
    pub fn load(path: &Path) -> Result<Option<Self>, AnswersError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn parse(text: &str) -> Result<Self, AnswersError> {
        let answers: Self =
            serde_yaml_ng::from_str(text).map_err(|error| AnswersError::Invalid(error.to_string()))?;
        answers.check()?;
        Ok(answers)
    }

    fn check(&self) -> Result<(), AnswersError> {
        if self.version != ANSWERS_VERSION {
            return Err(AnswersError::Invalid(format!("version {} is not {ANSWERS_VERSION}", self.version)));
        }
        let creates = matches!(self.cluster, ClusterAnswer::Create { .. });
        if creates && !self.node.roles.contains(&NodeRole::Core) {
            return Err(AnswersError::Invalid(String::from(
                "the first machine of a cluster must be a core member",
            )));
        }
        Ok(())
    }

    pub fn save(&self, path: &Path) -> Result<(), AnswersError> {
        let text =
            serde_yaml_ng::to_string(self).map_err(|error| AnswersError::Invalid(error.to_string()))?;
        std::fs::write(path, text)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CREATE: &str = "
version: 1
cluster:
  create:
    name: prod-east
    address: 10.0.0.50/24
network:
  interface: eno1
  address: 10.0.0.11/24
  gateway: 10.0.0.1
  resolvers: [10.0.0.2]
disk:
  device: nvme0n1
  data_gibibytes: 200
node:
  name: node-1
  zone: rack-a
";

    #[test]
    fn an_answer_file_for_a_new_cluster_reads_back_the_same() {
        let answers = Answers::parse(CREATE).unwrap();
        assert_eq!(answers.disk.disk_use(), DiskUse::Split { data_gibibytes: 200 });
        assert_eq!(answers.node.roles, BTreeSet::from([NodeRole::Core, NodeRole::Compute]));
        assert!(
            matches!(&answers.cluster, ClusterAnswer::Create { name, address: Some(_) } if name == "prod-east")
        );
        let written = serde_yaml_ng::to_string(&answers).unwrap();
        assert_eq!(Answers::parse(&written).unwrap(), answers);
    }

    #[test]
    fn a_new_cluster_needs_a_core_member_and_joining_does_not() {
        let compute_only = CREATE.replace("  zone: rack-a\n", "  zone: rack-a\n  roles: [compute]\n");
        assert!(Answers::parse(&compute_only).is_err());
        let joining = compute_only.replace(
            "  create:\n    name: prod-east\n    address: 10.0.0.50/24\n",
            "  join:\n    code: R7QK-M2TX-D9HF\n",
        );
        assert!(matches!(Answers::parse(&joining).unwrap().cluster, ClusterAnswer::Join { .. }));
    }
}
