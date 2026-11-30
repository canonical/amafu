#[cfg(test)]
mod sharded_placement {
    use std::collections::BTreeMap;

    use amafu_domain::durability::Durability;
    use amafu_domain::kinds::block_device::DiskId;
    use amafu_domain::kinds::storage_placement::{
        GroupMember, MemberRole, PlacedDisk, PlacementGroup, StoragePlacementShard,
        StoragePlacementSpecification,
    };
    use amafu_domain::{NodeName, ObjectId, ObjectName};
    use amafu_interfaces::Consistency;
    use amafu_interfaces::objects::list;
    use amafu_interfaces::placements::{create_placement, read_placement, remove_placement, write_placement};
    use amafu_simulated_world::fakes::store::MemoryStore;
    use futures::executor::block_on;

    fn disk(number: u128) -> DiskId {
        DiskId(uuid::Uuid::from_u128(number))
    }

    fn placed(number: u128) -> PlacedDisk {
        PlacedDisk {
            device: ObjectName::new(format!("disk-{number}")).unwrap(),
            node: NodeName::new(format!("node-{number}")).unwrap(),
            failure_domain: format!("node-{number}"),
            weight: 1,
            address: None,
            is_reachable: true,
        }
    }

    fn placement(groups: usize, disks: &[u128]) -> StoragePlacementSpecification {
        let members: Vec<GroupMember> = disks
            .iter()
            .map(|number| GroupMember { disk: disk(*number), role: MemberRole::Active })
            .collect();
        StoragePlacementSpecification {
            durability: Durability::default(),
            disks: disks.iter().map(|number| (disk(*number), placed(*number))).collect(),
            groups: (0..groups).map(|_| PlacementGroup { epoch: 1, members: members.clone() }).collect(),
            revoked_nodes: BTreeMap::new(),
            shards: 0,
        }
    }

    fn backend() -> ObjectName {
        ObjectName::new("pool").unwrap()
    }

    fn shards_in(store: &MemoryStore) -> usize {
        block_on(list::<StoragePlacementShard>(store, None, Consistency::Linearizable)).unwrap().len()
    }

    fn assert_members_are_placed(specification: &StoragePlacementSpecification) {
        for group in &specification.groups {
            for member in &group.members {
                assert!(specification.disks.contains_key(&member.disk), "{member:?} is not placed");
            }
        }
    }

    #[test]
    fn a_placement_moves_into_shards_changes_one_group_and_moves_back() {
        let store = MemoryStore::new();
        let id = ObjectId::from_uuid(uuid::Uuid::new_v4());
        let original = placement(150, &[1, 2, 3]);
        block_on(create_placement(&store, &backend(), id, original.clone(), false)).unwrap();
        assert_eq!(shards_in(&store), 0);

        let stored = block_on(read_placement(&store, &backend())).unwrap().unwrap();
        block_on(write_placement(&store, &backend(), &stored, original.clone(), true)).unwrap();
        let sharded = block_on(read_placement(&store, &backend())).unwrap().unwrap();
        assert_eq!(sharded.index.specification.shards, 3);
        assert_eq!(sharded.index.specification.groups, Vec::new());
        assert_eq!(shards_in(&store), 3);
        assert_eq!(sharded.specification.groups, original.groups);

        let mut changed = sharded.specification.clone();
        changed.groups[100].epoch = 2;
        let before: Vec<u64> = sharded.shards.iter().map(|shard| shard.metadata.generation).collect();
        block_on(write_placement(&store, &backend(), &sharded, changed.clone(), true)).unwrap();
        let after = block_on(read_placement(&store, &backend())).unwrap().unwrap();
        let generations: Vec<u64> = after.shards.iter().map(|shard| shard.metadata.generation).collect();
        assert_eq!(after.generation(), sharded.generation());
        assert_eq!(generations[0], before[0]);
        assert_eq!(generations[2], before[2]);
        assert_ne!(generations[1], before[1]);
        assert_eq!(after.specification.groups, changed.groups);

        block_on(write_placement(&store, &backend(), &after, changed.clone(), false)).unwrap();
        let unsharded = block_on(read_placement(&store, &backend())).unwrap().unwrap();
        assert_eq!(unsharded.index.specification.shards, 0);
        assert_eq!(unsharded.specification.groups, changed.groups);
        assert_eq!(shards_in(&store), 0);
    }

    #[test]
    fn a_new_disk_is_placed_before_any_group_names_it() {
        let store = MemoryStore::new();
        let id = ObjectId::from_uuid(uuid::Uuid::new_v4());
        block_on(create_placement(&store, &backend(), id, placement(100, &[1, 2, 3]), true)).unwrap();
        let stored = block_on(read_placement(&store, &backend())).unwrap().unwrap();
        let mut grown = placement(100, &[1, 2, 4]);
        grown.disks.insert(disk(3), placed(3));
        block_on(write_placement(&store, &backend(), &stored, grown.clone(), true)).unwrap();
        let read = block_on(read_placement(&store, &backend())).unwrap().unwrap();
        assert_members_are_placed(&read.specification);
        assert_eq!(read.specification.groups, grown.groups);
        assert!(read.specification.disks.contains_key(&disk(4)));
    }

    #[test]
    fn removing_a_placement_removes_its_shards() {
        let store = MemoryStore::new();
        let id = ObjectId::from_uuid(uuid::Uuid::new_v4());
        block_on(create_placement(&store, &backend(), id, placement(200, &[1, 2, 3]), true)).unwrap();
        assert_eq!(shards_in(&store), 4);
        block_on(remove_placement(&store, &backend())).unwrap();
        assert_eq!(shards_in(&store), 0);
        assert!(block_on(read_placement(&store, &backend())).unwrap().is_none());
    }
}
