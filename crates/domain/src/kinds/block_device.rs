use std::collections::BTreeSet;
use std::fmt::Write;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::access::ClusterPolicy;
use crate::name::{NodeName, ObjectName};
use crate::resource::{Resource, Scope};
use crate::validation::{Validate, ValidationError};

const LONGEST_NAME: usize = 63;
const NAME_DIGEST_CHARACTERS: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockDevice;

impl Resource for BlockDevice {
    const KIND: &'static str = "BlockDevice";
    const PLURAL_NAME: &'static str = "block-devices";
    const VERSION: u32 = 1;
    const SCOPE: Scope = Scope::Cluster;
    const CLUSTER_POLICY: ClusterPolicy = ClusterPolicy::ManagedByNodes;
    type Specification = BlockDeviceSpecification;
    type Status = BlockDeviceStatus;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockDeviceSpecification {
    pub node: NodeName,
    pub path: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub serial: String,
    #[serde(default)]
    pub is_rotational: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub erase: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeviceClass {
    Nvme,
    Ssd,
    Hdd,
}

impl std::fmt::Display for DeviceClass {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Nvme => "nvme",
            Self::Ssd => "ssd",
            Self::Hdd => "hdd",
        })
    }
}

impl std::str::FromStr for DeviceClass {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "nvme" => Ok(Self::Nvme),
            "ssd" => Ok(Self::Ssd),
            "hdd" => Ok(Self::Hdd),
            other => Err(format!("{other} is not a device class; use nvme, ssd or hdd")),
        }
    }
}

impl BlockDeviceSpecification {
    #[must_use]
    pub fn class(&self) -> DeviceClass {
        let name = self.path.rsplit('/').next().unwrap_or_default();
        if name.starts_with("nvme-") {
            DeviceClass::Nvme
        } else if self.is_rotational {
            DeviceClass::Hdd
        } else {
            DeviceClass::Ssd
        }
    }
}

impl Validate for BlockDeviceSpecification {
    fn validate(&self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        error.check(
            self.path.starts_with("/dev/disk/by-id/") && !self.path.contains(".."),
            "specification.path",
            "must be a stable path under /dev/disk/by-id",
        );
        error.check(self.size_bytes > 0, "specification.size_bytes", "must be more than zero");
        error.into_result()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum DeviceState {
    #[default]
    Available,
    Unavailable {
        reason: String,
    },
    Claimed {
        backend: ObjectName,
        disk: DiskId,
    },
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DiskId(pub uuid::Uuid);

impl std::fmt::Display for DiskId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BlockDeviceStatus {
    #[serde(flatten)]
    pub state: DeviceState,
    #[serde(default, with = "time::serde::rfc3339::option", skip_serializing_if = "Option::is_none")]
    pub last_heartbeat: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub extent_slots: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub used_extent_slots: u64,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unreachable_peers: BTreeSet<DiskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io: Option<DiskIo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<DiskHealth>,
    #[serde(default, with = "time::serde::rfc3339::option", skip_serializing_if = "Option::is_none")]
    pub erased_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DiskHealth {
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature_celsius: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_on_hours: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reallocated_sectors: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_errors: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percentage_used: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DiskIo {
    pub slow_milliseconds: u64,
    pub errors: u64,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl BlockDeviceStatus {
    #[must_use]
    pub fn is_failing(&self) -> bool {
        self.health.is_some_and(|health| !health.passed)
    }

    #[must_use]
    pub fn claimed_disk(&self) -> Option<DiskId> {
        match &self.state {
            DeviceState::Claimed { disk, .. } => Some(*disk),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_available(&self) -> bool {
        self.state == DeviceState::Available
    }
}

fn readable_part(path: &str) -> String {
    let stable_name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let mut readable = String::new();
    for character in stable_name.chars() {
        let kept = if character.is_ascii_alphanumeric() { character } else { '-' };
        if !(kept == '-' && readable.ends_with('-')) {
            readable.push(kept);
        }
    }
    readable.trim_matches('-').to_owned()
}

#[must_use]
pub fn block_device_name(node: &NodeName, path: &str) -> ObjectName {
    let full = format!("{node}-{}", readable_part(path));
    if full.len() <= LONGEST_NAME
        && let Ok(name) = ObjectName::new(full.trim_end_matches('-'))
    {
        return name;
    }
    let digest = hex_prefix(&Sha256::digest(path.as_bytes()));
    let room = LONGEST_NAME - NAME_DIGEST_CHARACTERS - 1;
    let shortened = full[..room.min(full.len())].trim_end_matches('-');
    ObjectName::new(format!("{shortened}-{digest}")).unwrap_or_else(|_| unreachable!())
}

fn hex_prefix(digest: &[u8]) -> String {
    let mut text = String::new();
    for byte in digest {
        let _ = write!(text, "{byte:02x}");
    }
    text.truncate(NAME_DIGEST_CHARACTERS);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disk_is_nvme_by_its_name_hdd_when_it_spins_and_ssd_otherwise() {
        let disk = |path: &str, is_rotational| BlockDeviceSpecification {
            node: NodeName::new("node-1").unwrap(),
            path: path.to_owned(),
            size_bytes: 1 << 30,
            model: String::new(),
            serial: String::new(),
            is_rotational,
            erase: false,
        };
        assert_eq!(disk("/dev/disk/by-id/nvme-Samsung_990_S1", false).class(), DeviceClass::Nvme);
        assert_eq!(disk("/dev/disk/by-id/ata-WDC_WD40_X", true).class(), DeviceClass::Hdd);
        assert_eq!(disk("/dev/disk/by-id/scsi-QEMU_HARDDISK_lxd", false).class(), DeviceClass::Ssd);
        assert_eq!("hdd".parse::<DeviceClass>(), Ok(DeviceClass::Hdd));
        assert!("tape".parse::<DeviceClass>().is_err());
    }

    #[test]
    fn a_device_is_named_after_its_node_and_its_stable_path() {
        let node = NodeName::new("node-1").unwrap();
        let name = block_device_name(&node, "/dev/disk/by-id/nvme-Samsung_SSD_980_PRO_1TB");
        assert_eq!(name.as_str(), "node-1-nvme-samsung-ssd-980-pro-1tb");
    }

    #[test]
    fn a_long_stable_path_still_gives_a_short_distinct_name() {
        let node = NodeName::new("node-1").unwrap();
        let first =
            block_device_name(&node, &format!("/dev/disk/by-id/scsi-{}-a", "0QEMU_QEMU_HARDDISK_".repeat(4)));
        let second =
            block_device_name(&node, &format!("/dev/disk/by-id/scsi-{}-b", "0QEMU_QEMU_HARDDISK_".repeat(4)));
        assert!(first.as_str().len() <= LONGEST_NAME);
        assert_ne!(first, second);
    }

    #[test]
    fn a_claimed_device_names_its_disk() {
        let disk = DiskId(uuid::Uuid::from_u128(7));
        let status = BlockDeviceStatus {
            state: DeviceState::Claimed { backend: ObjectName::new("pool").unwrap(), disk },
            ..BlockDeviceStatus::default()
        };
        assert_eq!(status.claimed_disk(), Some(disk));
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["state"], "claimed");
    }
}
