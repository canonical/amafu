use std::collections::BTreeSet;
use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::access::ClusterPolicy;
use crate::name::ZoneName;
use crate::node_image::{ImageIdentity, NodeImage};
use crate::resource::{Resource, Scope};
use crate::validation::{Validate, ValidationError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node;

impl Resource for Node {
    const KIND: &'static str = "Node";
    const PLURAL_NAME: &'static str = "nodes";
    const VERSION: u32 = 1;
    const SCOPE: Scope = Scope::Cluster;
    const CLUSTER_POLICY: ClusterPolicy = ClusterPolicy::ManagedByNodes;
    type Specification = NodeSpecification;
    type Status = NodeStatus;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NodeRole {
    Core,
    Compute,
    Dashboard,
}

impl NodeRole {
    #[must_use]
    pub fn is_granted_by_certificate(self) -> bool {
        matches!(self, Self::Core | Self::Compute)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeSpecification {
    pub roles: BTreeSet<NodeRole>,
    #[serde(default)]
    pub is_cordoned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<ZoneName>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<NodeImageRequest>,
}

impl Default for NodeSpecification {
    fn default() -> Self {
        Self {
            roles: BTreeSet::from([NodeRole::Core, NodeRole::Compute]),
            is_cordoned: false,
            zone: None,
            image: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeImageRequest {
    pub image: NodeImage,
    #[serde(default)]
    pub should_boot: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum BootSlot {
    #[serde(rename = "a")]
    First,
    #[serde(rename = "b")]
    Second,
}

impl BootSlot {
    #[must_use]
    pub fn other(self) -> Self {
        match self {
            Self::First => Self::Second,
            Self::Second => Self::First,
        }
    }

    #[must_use]
    pub fn letter(self) -> &'static str {
        match self {
            Self::First => "a",
            Self::Second => "b",
        }
    }

    #[must_use]
    pub fn from_letter(letter: &str) -> Option<Self> {
        match letter {
            "a" => Some(Self::First),
            "b" => Some(Self::Second),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BootReport {
    pub booted_slot: BootSlot,
    pub default_slot: BootSlot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub booted_image: Option<ImageIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_image: Option<ImageIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallen_back_from: Option<ImageIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<RefusedImage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedImage {
    pub image: ImageIdentity,
    pub reason: String,
}

impl BootReport {
    #[must_use]
    pub fn is_confirmed(&self) -> bool {
        self.booted_slot == self.default_slot
    }

    #[must_use]
    pub fn runs(&self, image: &NodeImage) -> bool {
        self.booted_image.as_ref().is_some_and(|booted| image.is(booted))
    }

    #[must_use]
    pub fn holds_in_inactive_slot(&self, image: &NodeImage) -> bool {
        self.inactive_image.as_ref().is_some_and(|inactive| image.is(inactive))
    }

    #[must_use]
    pub fn refusal_of(&self, image: &NodeImage) -> Option<&str> {
        self.refused
            .as_ref()
            .filter(|refused| image.is(&refused.image))
            .map(|refused| refused.reason.as_str())
    }

    #[must_use]
    pub fn fell_back_from(&self, image: &NodeImage) -> bool {
        self.fallen_back_from.as_ref().is_some_and(|failed| image.is(failed))
    }
}

impl NodeSpecification {
    #[must_use]
    pub fn accepts_workloads(&self) -> bool {
        self.roles.contains(&NodeRole::Compute) && !self.is_cordoned
    }
}

impl NodeSpecification {
    #[must_use]
    pub fn serves_dashboard(&self) -> bool {
        self.roles.contains(&NodeRole::Dashboard)
    }

    fn roles_granted_by_certificate(&self) -> BTreeSet<NodeRole> {
        self.roles.iter().copied().filter(|role| role.is_granted_by_certificate()).collect()
    }
}

impl Validate for NodeSpecification {
    fn validate_update(&self, previous: &Self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        error.check(
            self.roles_granted_by_certificate() == previous.roles_granted_by_certificate(),
            "specification.roles",
            "only the dashboard role can change; core and compute come from the node's certificate",
        );
        error.into_result()
    }

    fn validate(&self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        error.check(!self.roles.is_empty(), "specification.roles", "must name at least one role");
        error.check(
            !self.serves_dashboard() || self.roles.contains(&NodeRole::Core),
            "specification.roles",
            "only core members can serve the dashboard for now",
        );
        if let Some(request) = &self.image {
            request.image.check("specification.image.image", &mut error);
        }
        error.into_result()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NodePhase {
    #[default]
    Unknown,
    Ready,
    NotReady,
    Suspect,
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub enum CpuBaseline {
    #[default]
    #[serde(rename = "x86-64")]
    X86_64,
    #[serde(rename = "x86-64-v2")]
    X86_64Version2,
    #[serde(rename = "x86-64-v3")]
    X86_64Version3,
    #[serde(rename = "x86-64-v4")]
    X86_64Version4,
}

impl CpuBaseline {
    const VERSION_2_FLAGS: &'static [&'static str] =
        &["cx16", "lahf_lm", "popcnt", "sse4_1", "sse4_2", "ssse3"];
    const VERSION_3_FLAGS: &'static [&'static str] =
        &["avx", "avx2", "bmi1", "bmi2", "f16c", "fma", "abm", "movbe", "xsave"];
    const VERSION_4_FLAGS: &'static [&'static str] =
        &["avx512f", "avx512bw", "avx512cd", "avx512dq", "avx512vl"];

    #[must_use]
    pub fn from_flags<'flags>(flags: impl IntoIterator<Item = &'flags str>) -> Self {
        let present: BTreeSet<&str> = flags.into_iter().collect();
        let has_all = |required: &[&str]| required.iter().all(|flag| present.contains(flag));
        if !has_all(Self::VERSION_2_FLAGS) {
            Self::X86_64
        } else if !has_all(Self::VERSION_3_FLAGS) {
            Self::X86_64Version2
        } else if !has_all(Self::VERSION_4_FLAGS) {
            Self::X86_64Version3
        } else {
            Self::X86_64Version4
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NodeCapacity {
    pub cpu_count: u32,
    pub memory_mebibytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NodeStatus {
    pub phase: NodePhase,
    pub capacity: NodeCapacity,
    #[serde(default)]
    pub cpu_baseline: CpuBaseline,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underlay_address: Option<Ipv4Addr>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub software_version: String,
    #[serde(default, with = "time::serde::rfc3339::option", skip_serializing_if = "Option::is_none")]
    pub last_heartbeat: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot: Option<BootReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<StoreHealth>,
    #[serde(default)]
    pub holds_cluster_address: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_address: Option<Ipv4Addr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<LeaseHealth>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underlay: Option<UnderlayReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UnderlayReport {
    pub interface: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vlan: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bond: Option<BondReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BondReport {
    pub mode: String,
    pub members: Vec<BondMemberReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BondMemberReport {
    pub name: String,
    pub mac: String,
    pub has_link: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_megabits: Option<u32>,
}

impl UnderlayReport {
    #[must_use]
    pub fn members_down(&self) -> Vec<&str> {
        self.bond
            .iter()
            .flat_map(|bond| bond.members.iter())
            .filter(|member| !member.has_link)
            .map(|member| member.name.as_str())
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LeaseHealth {
    pub last_renewal_milliseconds: u64,
    pub slowest_recent_renewal_milliseconds: u64,
    pub failed_renewals: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StoreHealth {
    pub is_stable: bool,
    pub elections_started: u64,
    pub leader_changes: u64,
    pub leaderless_seconds: u64,
    #[serde(default)]
    pub followers_catching_up: u32,
}

impl StoreHealth {
    #[must_use]
    pub fn is_settled(&self) -> bool {
        self.is_stable && self.followers_catching_up == 0
    }
}

impl NodeStatus {
    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.phase == NodePhase::Ready
    }

    #[must_use]
    pub fn is_store_settled(&self) -> bool {
        self.store.is_none_or(|store| store.is_settled())
    }

    #[must_use]
    pub fn runs_confirmed(&self, image: &NodeImage) -> bool {
        self.boot.as_ref().is_some_and(|boot| boot.runs(image) && boot.is_confirmed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cpu_baseline_is_the_highest_level_whose_flags_are_all_present() {
        assert_eq!(CpuBaseline::from_flags(["sse2"]), CpuBaseline::X86_64);
        let version_2 = CpuBaseline::VERSION_2_FLAGS.to_vec();
        assert_eq!(CpuBaseline::from_flags(version_2.clone()), CpuBaseline::X86_64Version2);
        let version_3: Vec<&str> = version_2.iter().chain(CpuBaseline::VERSION_3_FLAGS).copied().collect();
        assert_eq!(CpuBaseline::from_flags(version_3.clone()), CpuBaseline::X86_64Version3);
        let version_4: Vec<&str> = version_3.iter().chain(CpuBaseline::VERSION_4_FLAGS).copied().collect();
        assert_eq!(CpuBaseline::from_flags(version_4), CpuBaseline::X86_64Version4);
        assert!(CpuBaseline::X86_64Version2 < CpuBaseline::X86_64Version3);
    }

    #[test]
    fn baselines_are_written_with_their_standard_names() {
        assert_eq!(serde_json::to_string(&CpuBaseline::X86_64Version3).unwrap(), "\"x86-64-v3\"");
    }
}
