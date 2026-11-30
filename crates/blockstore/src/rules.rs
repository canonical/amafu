use std::time::Duration;

use amafu_domain::NodeName;
use amafu_domain::kinds::block_device::DiskId;
use amafu_domain::kinds::storage_placement::{MemberRole, StoragePlacementSpecification};
use serde::{Deserialize, Serialize};

pub const PLACEMENT_LEASE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub group: u32,
    pub epoch: u64,
    pub client: NodeName,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "refusal", rename_all = "kebab-case")]
pub enum Refusal {
    #[error("placement group {group} is at epoch {epoch} now")]
    NewerEpoch { group: u32, epoch: u64 },
    #[error("this disk has not seen epoch {epoch} yet")]
    UnseenEpoch { epoch: u64 },
    #[error("this disk is not the primary of placement group {group}")]
    NotPrimary { group: u32 },
    #[error("this disk is not a member of placement group {group}")]
    NotMember { group: u32 },
    #[error("placement group {group} does not exist")]
    UnknownGroup { group: u32 },
    #[error("{node} is fenced off this storage")]
    Revoked { node: NodeName },
    #[error("this disk's view of the placement is too old to act on")]
    PlacementExpired,
    #[error("the primary is still sealing epoch {epoch}")]
    Sealing { epoch: u64 },
    #[error("the extent is at version {have} here, so the write needs the whole extent")]
    Stale { have: u64 },
    #[error("the disk failed: {reason}")]
    Failed { reason: String },
}

impl Refusal {
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        !matches!(self, Self::Revoked { .. } | Self::UnknownGroup { .. })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct DiskView<'a> {
    pub me: DiskId,
    pub placement: &'a StoragePlacementSpecification,
    pub placement_age: Duration,
}

fn check_epoch(view: &DiskView<'_>, stamp: &Stamp) -> Result<(), Refusal> {
    if view.placement_age > PLACEMENT_LEASE {
        return Err(Refusal::PlacementExpired);
    }
    let group = view.placement.group(stamp.group).ok_or(Refusal::UnknownGroup { group: stamp.group })?;
    if stamp.epoch < group.epoch {
        return Err(Refusal::NewerEpoch { group: stamp.group, epoch: group.epoch });
    }
    if stamp.epoch > group.epoch {
        return Err(Refusal::UnseenEpoch { epoch: stamp.epoch });
    }
    Ok(())
}

pub fn check_client_request(view: &DiskView<'_>, stamp: &Stamp, is_sealed: bool) -> Result<(), Refusal> {
    if view.placement.is_revoked(&stamp.client) {
        return Err(Refusal::Revoked { node: stamp.client.clone() });
    }
    check_epoch(view, stamp)?;
    let group = view.placement.group(stamp.group).ok_or(Refusal::UnknownGroup { group: stamp.group })?;
    if group.primary() != Some(view.me) {
        return Err(Refusal::NotPrimary { group: stamp.group });
    }
    if !is_sealed {
        return Err(Refusal::Sealing { epoch: stamp.epoch });
    }
    Ok(())
}

pub fn check_replication(view: &DiskView<'_>, stamp: &Stamp, sender: DiskId) -> Result<MemberRole, Refusal> {
    check_epoch(view, stamp)?;
    let group = view.placement.group(stamp.group).ok_or(Refusal::UnknownGroup { group: stamp.group })?;
    if group.primary() != Some(sender) {
        return Err(Refusal::NotPrimary { group: stamp.group });
    }
    group.role_of(view.me).ok_or(Refusal::NotMember { group: stamp.group })
}

pub fn check_member_request(view: &DiskView<'_>, stamp: &Stamp, sender: DiskId) -> Result<(), Refusal> {
    check_epoch(view, stamp)?;
    let group = view.placement.group(stamp.group).ok_or(Refusal::UnknownGroup { group: stamp.group })?;
    if group.role_of(sender).is_none() || group.role_of(view.me).is_none() {
        return Err(Refusal::NotMember { group: stamp.group });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use amafu_domain::durability::Durability;
    use amafu_domain::kinds::storage_placement::{GroupMember, PlacementGroup, Revocation};
    use time::OffsetDateTime;

    use super::*;

    fn disk(number: u128) -> DiskId {
        DiskId(uuid::Uuid::from_u128(number))
    }

    fn placement() -> StoragePlacementSpecification {
        let members = [1, 2, 3].map(|number| GroupMember { disk: disk(number), role: MemberRole::Active });
        StoragePlacementSpecification {
            durability: Durability::default(),
            disks: BTreeMap::new(),
            groups: vec![PlacementGroup { epoch: 7, members: members.to_vec() }],
            revoked_nodes: BTreeMap::new(),
            shards: 0,
        }
    }

    fn stamp(epoch: u64) -> Stamp {
        Stamp { group: 0, epoch, client: NodeName::new("node-9").unwrap() }
    }

    fn view(me: u128, placement: &StoragePlacementSpecification) -> DiskView<'_> {
        DiskView { me: disk(me), placement, placement_age: Duration::from_secs(1) }
    }

    #[test]
    fn only_the_sealed_primary_of_the_current_epoch_takes_client_writes() {
        let placement = placement();
        assert_eq!(check_client_request(&view(1, &placement), &stamp(7), true), Ok(()));
        assert_eq!(
            check_client_request(&view(1, &placement), &stamp(7), false),
            Err(Refusal::Sealing { epoch: 7 })
        );
        assert_eq!(
            check_client_request(&view(2, &placement), &stamp(7), true),
            Err(Refusal::NotPrimary { group: 0 })
        );
        assert_eq!(
            check_client_request(&view(1, &placement), &stamp(6), true),
            Err(Refusal::NewerEpoch { group: 0, epoch: 7 })
        );
        assert_eq!(
            check_client_request(&view(1, &placement), &stamp(8), true),
            Err(Refusal::UnseenEpoch { epoch: 8 })
        );
    }

    #[test]
    fn a_disk_whose_placement_is_too_old_refuses_everything() {
        let placement = placement();
        let stale =
            DiskView { placement_age: PLACEMENT_LEASE + Duration::from_millis(1), ..view(1, &placement) };
        assert_eq!(check_client_request(&stale, &stamp(7), true), Err(Refusal::PlacementExpired));
        assert_eq!(check_replication(&stale, &stamp(7), disk(1)), Err(Refusal::PlacementExpired));
    }

    #[test]
    fn a_fenced_node_cannot_write_at_all() {
        let mut placement = placement();
        let node = NodeName::new("node-9").unwrap();
        placement.revoked_nodes.insert(node.clone(), Revocation { at: OffsetDateTime::UNIX_EPOCH });
        assert_eq!(
            check_client_request(&view(1, &placement), &stamp(7), true),
            Err(Refusal::Revoked { node })
        );
    }

    #[test]
    fn any_member_may_ask_another_for_an_extent_but_strangers_may_not() {
        let placement = placement();
        assert_eq!(check_member_request(&view(1, &placement), &stamp(7), disk(3)), Ok(()));
        assert_eq!(
            check_member_request(&view(1, &placement), &stamp(7), disk(4)),
            Err(Refusal::NotMember { group: 0 })
        );
    }

    #[test]
    fn members_accept_replication_only_from_the_primary_of_their_epoch() {
        let placement = placement();
        assert_eq!(check_replication(&view(2, &placement), &stamp(7), disk(1)), Ok(MemberRole::Active));
        assert_eq!(
            check_replication(&view(2, &placement), &stamp(7), disk(3)),
            Err(Refusal::NotPrimary { group: 0 })
        );
        assert_eq!(
            check_replication(&view(4, &placement), &stamp(7), disk(1)),
            Err(Refusal::NotMember { group: 0 })
        );
        assert_eq!(
            check_replication(&view(2, &placement), &stamp(6), disk(1)),
            Err(Refusal::NewerEpoch { group: 0, epoch: 7 })
        );
    }
}
