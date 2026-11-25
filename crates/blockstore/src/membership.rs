use std::collections::BTreeSet;

use amafu_domain::kinds::block_device::DiskId;
use amafu_domain::kinds::storage_placement::{GroupMember, MemberRole, PlacementGroup};

#[derive(Debug, Clone)]
pub struct GroupView<'a> {
    pub wanted: &'a [DiskId],
    pub pieces: usize,
    pub reachable: &'a BTreeSet<DiskId>,
    pub may_add_members: bool,
}

#[must_use]
pub fn initial(wanted: &[DiskId]) -> PlacementGroup {
    PlacementGroup {
        epoch: 1,
        members: wanted.iter().map(|disk| GroupMember { disk: *disk, role: MemberRole::Active }).collect(),
    }
}

fn demote_unreachable(members: &mut [GroupMember], reachable: &BTreeSet<DiskId>) {
    let is_reachable_active =
        |member: &GroupMember| member.role == MemberRole::Active && reachable.contains(&member.disk);
    if !members.iter().any(is_reachable_active) {
        return;
    }
    for member in members.iter_mut().filter(|member| !reachable.contains(&member.disk)) {
        member.role = MemberRole::Recovering;
    }
}

fn add_missing(members: &mut Vec<GroupMember>, view: &GroupView<'_>) {
    for disk in view.wanted {
        let is_member = members.iter().any(|member| member.disk == *disk);
        if !is_member && view.reachable.contains(disk) {
            members.push(GroupMember { disk: *disk, role: MemberRole::Recovering });
        }
    }
}

fn retire_unwanted(members: &mut Vec<GroupMember>, view: &GroupView<'_>) {
    let wanted_active = members
        .iter()
        .filter(|member| member.role == MemberRole::Active && view.wanted.contains(&member.disk))
        .count();
    if wanted_active >= view.pieces.min(view.wanted.len()) {
        members.retain(|member| view.wanted.contains(&member.disk));
    }
}

#[must_use]
pub fn next(current: &PlacementGroup, view: &GroupView<'_>) -> PlacementGroup {
    let mut members = current.members.clone();
    demote_unreachable(&mut members, view.reachable);
    if view.may_add_members {
        add_missing(&mut members, view);
    }
    retire_unwanted(&mut members, view);
    let epoch = if members == current.members { current.epoch } else { current.epoch + 1 };
    PlacementGroup { epoch, members }
}

#[must_use]
pub fn promote(current: &PlacementGroup, disk: DiskId) -> Option<PlacementGroup> {
    if current.role_of(disk) != Some(MemberRole::Recovering) {
        return None;
    }
    let mut members: Vec<GroupMember> =
        current.members.iter().filter(|member| member.disk != disk).copied().collect();
    members.push(GroupMember { disk, role: MemberRole::Active });
    Some(PlacementGroup { epoch: current.epoch + 1, members })
}

#[cfg(test)]
mod tests {
    use MemberRole::{Active, Recovering};

    use super::*;

    fn disk(number: u128) -> DiskId {
        DiskId(uuid::Uuid::from_u128(number))
    }

    fn group(epoch: u64, members: &[(u128, MemberRole)]) -> PlacementGroup {
        PlacementGroup {
            epoch,
            members: members
                .iter()
                .map(|(number, role)| GroupMember { disk: disk(*number), role: *role })
                .collect(),
        }
    }

    fn reachable(numbers: &[u128]) -> BTreeSet<DiskId> {
        numbers.iter().map(|number| disk(*number)).collect()
    }

    fn view<'a>(wanted: &'a [DiskId], reachable: &'a BTreeSet<DiskId>) -> GroupView<'a> {
        GroupView { wanted, pieces: 3, reachable, may_add_members: true }
    }

    #[test]
    fn nothing_changes_while_every_member_answers() {
        let current = group(4, &[(1, Active), (2, Active), (3, Active)]);
        let wanted = [disk(1), disk(2), disk(3)];
        let reachable = reachable(&[1, 2, 3]);
        assert_eq!(next(&current, &view(&wanted, &reachable)), current);
    }

    #[test]
    fn an_unreachable_primary_is_demoted_and_the_next_active_member_leads_in_a_new_epoch() {
        let current = group(4, &[(1, Active), (2, Active), (3, Active)]);
        let wanted = [disk(1), disk(2), disk(3)];
        let next = next(&current, &view(&wanted, &reachable(&[2, 3])));
        assert_eq!(next, group(5, &[(1, Recovering), (2, Active), (3, Active)]));
        assert_eq!(next.primary(), Some(disk(2)));
    }

    #[test]
    fn the_last_active_members_are_never_demoted_even_when_none_answers() {
        let current = group(4, &[(1, Active), (2, Active), (3, Recovering)]);
        let wanted = [disk(1), disk(2), disk(3)];
        assert_eq!(next(&current, &view(&wanted, &reachable(&[3]))), current);
    }

    #[test]
    fn a_new_wanted_disk_joins_as_recovering_and_the_unwanted_one_stays_until_it_is_promoted() {
        let current = group(4, &[(1, Active), (2, Active), (3, Active)]);
        let wanted = [disk(1), disk(2), disk(4)];
        let joined = next(&current, &view(&wanted, &reachable(&[1, 2, 3, 4])));
        assert_eq!(joined, group(5, &[(1, Active), (2, Active), (3, Active), (4, Recovering)]));
        let promoted = promote(&joined, disk(4)).unwrap();
        let settled = next(&promoted, &view(&wanted, &reachable(&[1, 2, 3, 4])));
        assert_eq!(settled, group(7, &[(1, Active), (2, Active), (4, Active)]));
    }

    #[test]
    fn a_disk_comes_back_as_recovering_and_is_promoted_behind_the_current_primary() {
        let current = group(5, &[(1, Recovering), (2, Active), (3, Active)]);
        let promoted = promote(&current, disk(1)).unwrap();
        assert_eq!(promoted, group(6, &[(2, Active), (3, Active), (1, Active)]));
        assert_eq!(promoted.primary(), Some(disk(2)));
        assert_eq!(promote(&promoted, disk(1)), None);
    }

    #[test]
    fn members_are_only_added_when_the_recovery_budget_allows() {
        let current = group(4, &[(1, Active), (2, Active)]);
        let wanted = [disk(1), disk(2), disk(3)];
        let reachable = reachable(&[1, 2, 3]);
        let waiting = GroupView { may_add_members: false, ..view(&wanted, &reachable) };
        assert_eq!(next(&current, &waiting), current);
    }
}
