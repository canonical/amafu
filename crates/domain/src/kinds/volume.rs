use serde::{Deserialize, Serialize};

use crate::access::ClusterPolicy;
use crate::name::{NodeName, ObjectName};
use crate::resource::{Resource, Scope};
use crate::validation::{Validate, ValidationError};

pub const MAXIMUM_SIZE_GIBIBYTES: u32 = 16 * 1024;
pub const BYTES_PER_GIBIBYTE: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume;

impl Resource for Volume {
    const KIND: &'static str = "Volume";
    const PLURAL_NAME: &'static str = "volumes";
    const VERSION: u32 = 1;
    const SCOPE: Scope = Scope::Project;
    type Specification = VolumeSpecification;
    type Status = VolumeStatus;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeSpecification {
    pub size_gibibytes: u32,
    pub backend: ObjectName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_image: Option<ObjectName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qos: Option<VolumeQos>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub encrypted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_snapshot: Option<ObjectName>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

pub const VOLUME_KEYRING_NAME: &str = "volumes";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeKeyring;

impl Resource for VolumeKeyring {
    const KIND: &'static str = "VolumeKeyring";
    const PLURAL_NAME: &'static str = "volume-keyrings";
    const VERSION: u32 = 1;
    const SCOPE: Scope = Scope::Cluster;
    const CLUSTER_POLICY: ClusterPolicy = ClusterPolicy::NodeSecret;
    type Specification = VolumeKeyringSpecification;
    type Status = VolumeKeyringStatus;
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeKeyringSpecification {
    pub key_encryption_key_hexadecimal: String,
}

impl std::fmt::Debug for VolumeKeyringSpecification {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("VolumeKeyringSpecification").finish_non_exhaustive()
    }
}

impl Validate for VolumeKeyringSpecification {
    fn validate(&self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        error.check(
            self.key_encryption_key_hexadecimal.len() == 64
                && self.key_encryption_key_hexadecimal.chars().all(|digit| digit.is_ascii_hexdigit()),
            "specification.key_encryption_key_hexadecimal",
            "must be 32 bytes written as 64 hexadecimal digits",
        );
        error.into_result()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VolumeKeyringStatus {}

pub const DEFAULT_BURST_SECONDS: u32 = 10;
const LONGEST_BURST_SECONDS: u32 = 3600;

fn default_burst_seconds() -> u32 {
    DEFAULT_BURST_SECONDS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeQos {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iops: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_per_second: Option<u64>,
    #[serde(default = "default_burst_seconds")]
    pub burst_seconds: u32,
}

impl VolumeQos {
    fn is_valid(&self) -> bool {
        (self.iops.is_some() || self.bytes_per_second.is_some())
            && self.iops != Some(0)
            && self.bytes_per_second != Some(0)
            && (1..=LONGEST_BURST_SECONDS).contains(&self.burst_seconds)
    }
}

impl VolumeSpecification {
    #[must_use]
    pub fn size_bytes(&self) -> u64 {
        u64::from(self.size_gibibytes) * BYTES_PER_GIBIBYTE
    }
}

impl Validate for VolumeSpecification {
    fn validate(&self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        error.check(
            (1..=MAXIMUM_SIZE_GIBIBYTES).contains(&self.size_gibibytes),
            "specification.size_gibibytes",
            "must be between 1 and 16384",
        );
        error.check(
            self.qos.as_ref().is_none_or(VolumeQos::is_valid),
            "specification.qos",
            "needs a positive iops or bytes_per_second limit, and a burst of 1 to 3600 seconds",
        );
        error.into_result()
    }

    fn validate_update(&self, previous: &Self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        let grown_only = Self { size_gibibytes: previous.size_gibibytes, qos: previous.qos, ..self.clone() };
        error.check(grown_only == *previous, "specification", "only a volume's size can change once created");
        error.check(
            self.size_gibibytes >= previous.size_gibibytes,
            "specification.size_gibibytes",
            "a volume can grow but never shrink",
        );
        error.into_result()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvisionedVolume {
    pub identifier: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeName>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub generation: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub device_generation: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bases: Vec<VolumeBase>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeBase {
    pub identifier: String,
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeSnapshot;

impl Resource for VolumeSnapshot {
    const KIND: &'static str = "VolumeSnapshot";
    const PLURAL_NAME: &'static str = "volume-snapshots";
    const VERSION: u32 = 1;
    const SCOPE: Scope = Scope::Project;
    type Specification = VolumeSnapshotSpecification;
    type Status = VolumeSnapshotStatus;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeSnapshotSpecification {
    pub volume: ObjectName,
}

impl Validate for VolumeSnapshotSpecification {
    fn validate(&self) -> Result<(), ValidationError> {
        Ok(())
    }

    fn validate_update(&self, previous: &Self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        error.check(self == previous, "specification", "a snapshot cannot be changed once taken");
        error.into_result()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnapshotPhase {
    #[default]
    Pending,
    Ready,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VolumeSnapshotStatus {
    pub phase: SnapshotPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<VolumeBase>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chain: Vec<VolumeBase>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VolumePhase {
    #[default]
    Pending,
    Available,
    Attached,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VolumeStatus {
    pub phase: VolumePhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisioned: Option<ProvisionedVolume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attached_to: Option<ObjectName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl VolumeStatus {
    #[must_use]
    pub fn is_reserved_for(&self, vm: &ObjectName) -> bool {
        self.provisioned.is_some() && self.attached_to.as_ref() == Some(vm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(size_gibibytes: u32) -> VolumeSpecification {
        VolumeSpecification {
            size_gibibytes,
            backend: ObjectName::new("local").unwrap(),
            source_image: None,
            qos: None,
            encrypted: false,
            source_snapshot: None,
        }
    }

    #[test]
    fn sizes_are_bounded() {
        assert_eq!(volume(1).validate(), Ok(()));
        assert!(volume(0).validate().is_err());
        assert!(volume(MAXIMUM_SIZE_GIBIBYTES + 1).validate().is_err());
        assert_eq!(volume(2).size_bytes(), 2 * BYTES_PER_GIBIBYTE);
    }

    #[test]
    fn a_volume_can_only_grow() {
        assert_eq!(volume(2).validate_update(&volume(1)), Ok(()));
        assert_eq!(volume(1).validate_update(&volume(1)), Ok(()));
        assert!(volume(1).validate_update(&volume(2)).is_err());
        let moved = VolumeSpecification { backend: ObjectName::new("other").unwrap(), ..volume(2) };
        assert!(moved.validate_update(&volume(1)).is_err());
    }
}
