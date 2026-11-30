use amafu_domain::kinds::block_device::DiskId;
use amafu_domain::kinds::storage_backend::DistributedStatus;
use amafu_domain::kinds::storage_placement::{GroupHealth, StoragePlacementSpecification};

const FULL_PERCENT: u64 = 95;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskUsage {
    pub disk: DiskId,
    pub capacity_bytes: u64,
    pub used_bytes: u64,
}

#[must_use]
pub fn backend_status(placement: &StoragePlacementSpecification, usage: &[DiskUsage]) -> DistributedStatus {
    let placed = |disk: &DiskUsage| placement.disks.contains_key(&disk.disk);
    let raw_bytes: u64 = usage.iter().filter(|disk| placed(disk)).map(|disk| disk.capacity_bytes).sum();
    let stored_bytes: u64 = usage.iter().filter(|disk| placed(disk)).map(|disk| disk.used_bytes).sum();
    let pieces = u64::try_from(placement.durability.pieces()).unwrap_or(1).max(1);
    let counts = placement.health_counts();
    let count = |health| counts.get(&health).copied().unwrap_or(0);
    DistributedStatus {
        raw_bytes,
        usable_bytes: placement.durability.usable_bytes(raw_bytes),
        used_bytes: stored_bytes / pieces,
        healthy_groups: count(GroupHealth::Healthy),
        recovering_groups: count(GroupHealth::Recovering),
        degraded_groups: count(GroupHealth::Degraded),
        unavailable_groups: count(GroupHealth::Unavailable),
        cannot_heal: cannot_heal(placement, count(GroupHealth::Healthy)),
    }
}

fn cannot_heal(placement: &StoragePlacementSpecification, healthy_groups: usize) -> bool {
    let domains: std::collections::BTreeSet<&str> = placement
        .disks
        .values()
        .filter(|disk| disk.is_reachable)
        .map(|disk| disk.failure_domain.as_str())
        .collect();
    healthy_groups < placement.groups.len() && domains.len() < placement.durability.pieces()
}

#[must_use]
pub fn is_full(status: &DistributedStatus) -> bool {
    status.used_bytes.saturating_mul(100) >= status.usable_bytes.saturating_mul(FULL_PERCENT)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use amafu_domain::durability::Durability;
    use amafu_domain::kinds::storage_placement::{GroupMember, MemberRole, PlacedDisk, PlacementGroup};
    use amafu_domain::{NodeName, ObjectName};

    use super::*;

    fn disk(number: u128) -> DiskId {
        DiskId(uuid::Uuid::from_u128(number))
    }

    fn placement() -> StoragePlacementSpecification {
        let disks = (1..=3)
            .map(|number| {
                let placed = PlacedDisk {
                    device: ObjectName::new(format!("disk-{number}")).unwrap(),
                    node: NodeName::new(format!("node-{number}")).unwrap(),
                    failure_domain: format!("node-{number}"),
                    weight: 100,
                    address: None,
                    is_reachable: true,
                };
                (disk(number), placed)
            })
            .collect();
        let active = |number| GroupMember { disk: disk(number), role: MemberRole::Active };
        StoragePlacementSpecification {
            durability: Durability::default(),
            disks,
            groups: vec![
                PlacementGroup { epoch: 1, members: vec![active(1), active(2), active(3)] },
                PlacementGroup { epoch: 2, members: vec![active(1), active(2)] },
            ],
            revoked_nodes: BTreeMap::new(),
            shards: 0,
        }
    }

    #[test]
    fn a_degraded_backend_says_when_no_failure_domain_is_left_to_rebuild_in() {
        let mut lost_a_node = placement();
        assert!(!backend_status(&lost_a_node, &[]).cannot_heal);
        lost_a_node.disks.get_mut(&disk(3)).unwrap().is_reachable = false;
        assert!(backend_status(&lost_a_node, &[]).cannot_heal);
    }

    #[test]
    fn three_copies_of_three_hundred_bytes_hold_a_hundred() {
        let usage: Vec<DiskUsage> = (1..=3)
            .map(|number| DiskUsage { disk: disk(number), capacity_bytes: 100, used_bytes: 30 })
            .collect();
        let status = backend_status(&placement(), &usage);
        assert_eq!((status.raw_bytes, status.usable_bytes, status.used_bytes), (300, 100, 30));
        assert_eq!((status.healthy_groups, status.degraded_groups), (1, 1));
        assert!(!is_full(&status));
        assert!(is_full(&DistributedStatus { used_bytes: 95, ..status }));
    }
}
