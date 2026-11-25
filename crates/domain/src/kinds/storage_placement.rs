use std::collections::BTreeMap;
use std::net::SocketAddrV4;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::access::ClusterPolicy;
use crate::durability::Durability;
use crate::kinds::block_device::DiskId;
use crate::name::{NodeName, ObjectName};
use crate::resource::{Resource, Scope};
use crate::validation::{Validate, ValidationError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoragePlacement;

impl Resource for StoragePlacement {
    const KIND: &'static str = "StoragePlacement";
    const PLURAL_NAME: &'static str = "storage-placements";
    const VERSION: u32 = 1;
    const SCOPE: Scope = Scope::Cluster;
    const CLUSTER_POLICY: ClusterPolicy = ClusterPolicy::ManagedByNodes;
    type Specification = StoragePlacementSpecification;
    type Status = StoragePlacementStatus;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoragePlacementSpecification {
    pub durability: Durability,
    pub disks: BTreeMap<DiskId, PlacedDisk>,
    pub groups: Vec<PlacementGroup>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub revoked_nodes: BTreeMap<NodeName, Revocation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacedDisk {
    pub device: ObjectName,
    pub node: NodeName,
    pub failure_domain: String,
    pub weight: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<SocketAddrV4>,
    pub is_reachable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemberRole {
    Active,
    Recovering,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupMember {
    pub disk: DiskId,
    pub role: MemberRole,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacementGroup {
    pub epoch: u64,
    pub members: Vec<GroupMember>,
}

impl PlacementGroup {
    #[must_use]
    pub fn primary(&self) -> Option<DiskId> {
        self.active_members().next()
    }

    pub fn active_members(&self) -> impl Iterator<Item = DiskId> + '_ {
        self.members.iter().filter(|member| member.role == MemberRole::Active).map(|member| member.disk)
    }

    pub fn recovering_members(&self) -> impl Iterator<Item = DiskId> + '_ {
        self.members.iter().filter(|member| member.role == MemberRole::Recovering).map(|member| member.disk)
    }

    #[must_use]
    pub fn role_of(&self, disk: DiskId) -> Option<MemberRole> {
        self.members.iter().find(|member| member.disk == disk).map(|member| member.role)
    }

    #[must_use]
    pub fn health(&self, wanted_pieces: usize) -> GroupHealth {
        let active = self.active_members().count();
        if active == 0 {
            GroupHealth::Unavailable
        } else if active >= wanted_pieces {
            GroupHealth::Healthy
        } else if self.members.iter().any(|member| member.role == MemberRole::Recovering) {
            GroupHealth::Recovering
        } else {
            GroupHealth::Degraded
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GroupHealth {
    Healthy,
    Recovering,
    Degraded,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revocation {
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

impl StoragePlacementSpecification {
    #[must_use]
    pub fn group(&self, group: u32) -> Option<&PlacementGroup> {
        self.groups.get(usize::try_from(group).ok()?)
    }

    #[must_use]
    pub fn is_revoked(&self, node: &NodeName) -> bool {
        self.revoked_nodes.contains_key(node)
    }

    #[must_use]
    pub fn health_counts(&self) -> BTreeMap<GroupHealth, usize> {
        let mut counts = BTreeMap::new();
        for group in &self.groups {
            *counts.entry(group.health(self.durability.pieces())).or_insert(0) += 1;
        }
        counts
    }
}

impl Validate for StoragePlacementSpecification {
    fn validate(&self) -> Result<(), ValidationError> {
        let mut error = ValidationError::new();
        error.check(
            self.groups
                .iter()
                .all(|group| group.members.iter().all(|member| self.disks.contains_key(&member.disk))),
            "specification.groups",
            "every member must be a placed disk",
        );
        error.check(
            self.groups.iter().all(|group| {
                let mut disks: Vec<DiskId> = group.members.iter().map(|member| member.disk).collect();
                disks.sort();
                disks.windows(2).all(|pair| pair[0] != pair[1])
            }),
            "specification.groups",
            "a disk is a member of a placement group at most once",
        );
        error.into_result()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StoragePlacementStatus {}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(number: u128) -> DiskId {
        DiskId(uuid::Uuid::from_u128(number))
    }

    fn group(roles: &[MemberRole]) -> PlacementGroup {
        let members = (0_u128..)
            .zip(roles)
            .map(|(number, role)| GroupMember { disk: disk(number), role: *role })
            .collect();
        PlacementGroup { epoch: 1, members }
    }

    #[test]
    fn the_primary_is_the_first_active_member() {
        let group = group(&[MemberRole::Recovering, MemberRole::Active, MemberRole::Active]);
        assert_eq!(group.primary(), Some(disk(1)));
        assert_eq!(group.recovering_members().collect::<Vec<_>>(), vec![disk(0)]);
    }

    #[test]
    fn a_group_is_healthy_only_with_every_piece_active() {
        use MemberRole::{Active, Recovering};
        assert_eq!(group(&[Active, Active, Active]).health(3), GroupHealth::Healthy);
        assert_eq!(group(&[Active, Active, Recovering]).health(3), GroupHealth::Recovering);
        assert_eq!(group(&[Active, Active]).health(3), GroupHealth::Degraded);
        assert_eq!(group(&[Recovering]).health(3), GroupHealth::Unavailable);
    }
}
