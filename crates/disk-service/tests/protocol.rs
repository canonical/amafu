#[cfg(test)]
mod protocol {
    use std::collections::{BTreeMap, BTreeSet};
    use std::os::unix::fs::FileExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use amafu_blockstore::membership::{self, GroupView};
    use amafu_blockstore::protocol::{
        Adopt, ClientDiscard, ClientRead, ClientWrite, DeleteExtents, FetchExtent, GroupInventory,
        InventoryEntry, Outcome, Ping, ReplicatedWrite, WholeExtent,
    };
    use amafu_blockstore::rules::{Refusal, Stamp};
    use amafu_blockstore::{BLOCK_BYTES, ExtentAddress};
    use amafu_disk_service::disk::{Answer, DiskService};
    use amafu_disk_service::extents::{DATA_START, ExtentStore, SLOT_BYTES};
    use amafu_disk_service::placement::{
        FetchedExtent, PeerError, Peers, PlacementCache, PlacementSource, Promotion, apply_promotions,
    };
    use amafu_domain::NodeName;
    use amafu_domain::durability::Durability;
    use amafu_domain::kinds::block_device::DiskId;
    use amafu_domain::kinds::storage_placement::{
        MemberRole, PlacedDisk, Revocation, StoragePlacementSpecification,
    };
    use bytes::Bytes;

    const GROUPS: u32 = 16;

    fn disk(number: u128) -> DiskId {
        DiskId(uuid::Uuid::from_u128(number))
    }

    fn outcome(answer: Answer<()>) -> Outcome {
        match answer {
            Ok(()) => Outcome::Done,
            Err(refusal) => Outcome::Refused(refusal),
        }
    }

    #[derive(Default)]
    struct SharedPlacement {
        placement: Mutex<Option<StoragePlacementSpecification>>,
        writes: AtomicUsize,
    }

    impl SharedPlacement {
        fn get(&self) -> StoragePlacementSpecification {
            self.placement.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap()
        }

        fn set(&self, placement: StoragePlacementSpecification) {
            *self.placement.lock().unwrap_or_else(PoisonError::into_inner) = Some(placement);
        }
    }

    #[async_trait::async_trait]
    impl PlacementSource for SharedPlacement {
        async fn read(&self) -> Result<StoragePlacementSpecification, String> {
            Ok(self.get())
        }

        async fn promote(&self, promotions: &[Promotion]) -> Result<Vec<Promotion>, String> {
            let mut placement = self.get();
            let applied = apply_promotions(&mut placement, promotions);
            if !applied.is_empty() {
                self.writes.fetch_add(1, Ordering::SeqCst);
                self.set(placement);
            }
            Ok(applied)
        }
    }

    #[derive(Default)]
    struct LocalPeers {
        services: Mutex<BTreeMap<DiskId, Arc<DiskService>>>,
        down: Mutex<BTreeSet<DiskId>>,
        calls_to_down_disks: AtomicUsize,
    }

    impl LocalPeers {
        fn service(&self, disk: DiskId) -> Result<Arc<DiskService>, PeerError> {
            if self.down.lock().unwrap_or_else(PoisonError::into_inner).contains(&disk) {
                self.calls_to_down_disks.fetch_add(1, Ordering::SeqCst);
                return Err(PeerError(format!("{disk} is down")));
            }
            self.services
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&disk)
                .cloned()
                .ok_or_else(|| PeerError(format!("{disk} is unknown")))
        }
    }

    #[async_trait::async_trait]
    impl Peers for LocalPeers {
        async fn replicate(
            &self,
            to: DiskId,
            request: &ReplicatedWrite,
            data: Bytes,
        ) -> Result<Outcome, PeerError> {
            Ok(outcome(self.service(to)?.replicate(request.clone(), data).await))
        }

        async fn put_whole(
            &self,
            to: DiskId,
            request: &WholeExtent,
            data: Bytes,
        ) -> Result<Outcome, PeerError> {
            Ok(outcome(self.service(to)?.put_whole(request.clone(), data).await))
        }

        async fn fetch_whole(
            &self,
            from: DiskId,
            request: &FetchExtent,
        ) -> Result<Option<FetchedExtent>, PeerError> {
            self.service(from)?
                .fetch_whole(request.clone())
                .await
                .map_err(|refusal| PeerError(refusal.to_string()))
        }

        async fn inventory(
            &self,
            of: DiskId,
            request: &GroupInventory,
        ) -> Result<Vec<InventoryEntry>, PeerError> {
            self.service(of)?
                .inventory(request.clone())
                .await
                .map_err(|refusal| PeerError(refusal.to_string()))
        }

        async fn delete(&self, on: DiskId, request: &DeleteExtents) -> Result<Outcome, PeerError> {
            Ok(outcome(self.service(on)?.delete(request.clone()).await))
        }

        async fn adopt(&self, on: DiskId, request: &Adopt) -> Result<Outcome, PeerError> {
            Ok(outcome(self.service(on)?.adopt(request.clone()).await))
        }

        async fn ping(&self, on: DiskId, _request: &Ping) -> Result<Outcome, PeerError> {
            self.service(on).map(|_| Outcome::Done)
        }
    }

    struct Cluster {
        placement: Arc<SharedPlacement>,
        peers: Arc<LocalPeers>,
        caches: Vec<Arc<PlacementCache>>,
        disks: Vec<tempfile::NamedTempFile>,
        client: NodeName,
    }

    impl Cluster {
        async fn of_three() -> Self {
            let placement = Arc::new(SharedPlacement::default());
            let peers = Arc::new(LocalPeers::default());
            let members = [disk(1), disk(2), disk(3)];
            let disks: BTreeMap<DiskId, PlacedDisk> = members
                .iter()
                .zip(1..)
                .map(|(disk, number)| {
                    let placed = PlacedDisk {
                        device: amafu_domain::ObjectName::new(format!("disk-{number}")).unwrap(),
                        node: NodeName::new(format!("node-{number}")).unwrap(),
                        failure_domain: format!("node-{number}"),
                        weight: 1,
                        address: None,
                        is_reachable: true,
                    };
                    (*disk, placed)
                })
                .collect();
            placement.set(StoragePlacementSpecification {
                durability: Durability::default(),
                disks,
                groups: (0..GROUPS).map(|_| membership::initial(&members)).collect(),
                revoked_nodes: BTreeMap::new(),
                shards: 0,
            });
            let mut files = Vec::new();
            let mut caches = Vec::new();
            for (number, member) in (1..).zip(members) {
                let file = tempfile::NamedTempFile::new().unwrap();
                file.as_file().set_len(DATA_START + 16 * SLOT_BYTES).unwrap();
                let cache = Arc::new(PlacementCache::new(Arc::clone(&placement) as Arc<dyn PlacementSource>));
                cache.refresh().await.unwrap();
                caches.push(Arc::clone(&cache));
                let service = DiskService::new(
                    member,
                    NodeName::new(format!("node-{number}")).unwrap(),
                    Arc::new(ExtentStore::open(file.path()).unwrap()),
                    cache,
                    Arc::clone(&peers) as Arc<dyn Peers>,
                );
                peers.services.lock().unwrap().insert(member, Arc::new(service));
                files.push(file);
            }
            Self { placement, peers, caches, disks: files, client: NodeName::new("node-9").unwrap() }
        }

        fn service(&self, disk: DiskId) -> Arc<DiskService> {
            self.peers.services.lock().unwrap()[&disk].clone()
        }

        fn take_down(&self, disk: DiskId) {
            self.peers.down.lock().unwrap().insert(disk);
        }

        fn bring_back(&self, disk: DiskId) {
            self.peers.down.lock().unwrap().remove(&disk);
        }

        async fn reconcile(&self) {
            let mut placement = self.placement.get();
            let down = self.peers.down.lock().unwrap().clone();
            let reachable: BTreeSet<DiskId> =
                placement.disks.keys().filter(|disk| !down.contains(disk)).copied().collect();
            let wanted: Vec<DiskId> = placement.disks.keys().copied().collect();
            for group in &mut placement.groups {
                let view =
                    GroupView { wanted: &wanted, pieces: 3, reachable: &reachable, may_add_members: true };
                *group = membership::next(group, &view);
            }
            for (disk, placed) in &mut placement.disks {
                placed.is_reachable = reachable.contains(disk);
            }
            self.placement.set(placement);
            for cache in &self.caches {
                cache.refresh().await.unwrap();
            }
        }

        fn primary_of(&self, extent: ExtentAddress) -> (u32, u64, DiskId) {
            let placement = self.placement.get();
            let group = extent.group(GROUPS);
            let members = placement.group(group).unwrap();
            (group, members.epoch, members.primary().unwrap())
        }

        async fn write(&self, extent: ExtentAddress, byte: u8) -> Answer<()> {
            self.write_in(extent, byte, 0).await
        }

        async fn write_in(&self, extent: ExtentAddress, byte: u8, generation: u64) -> Answer<()> {
            let (group, epoch, primary) = self.primary_of(extent);
            let request = ClientWrite {
                stamp: Stamp { group, epoch, client: self.client.clone() },
                extent,
                offset: 0,
                generation,
            };
            self.service(primary).client_write(request, Bytes::from(vec![byte; 4096])).await
        }

        async fn read_as_of(&self, extent: ExtentAddress, as_of: Option<u64>) -> Answer<(Vec<u8>, bool)> {
            let (group, epoch, primary) = self.primary_of(extent);
            let stamp = Stamp { group, epoch, client: self.client.clone() };
            let request = ClientRead { stamp, extent, offset: 0, length: BLOCK_BYTES, as_of };
            let (data, is_absent) = self.service(primary).client_read(request).await?;
            Ok((data.to_vec(), is_absent))
        }

        async fn read(&self, extent: ExtentAddress) -> Answer<Vec<u8>> {
            Ok(self.read_as_of(extent, None).await?.0)
        }

        async fn discard(&self, extent: ExtentAddress) -> Answer<()> {
            self.discard_in(extent, 0).await
        }

        async fn discard_in(&self, extent: ExtentAddress, generation: u64) -> Answer<()> {
            let (group, epoch, primary) = self.primary_of(extent);
            let request = ClientDiscard {
                stamp: Stamp { group, epoch, client: self.client.clone() },
                extent,
                generation,
            };
            self.service(primary).client_discard(request).await
        }

        fn version_on(&self, disk: DiskId, extent: ExtentAddress) -> Option<u64> {
            let index = usize::try_from(disk.0.as_u128() - 1).unwrap();
            ExtentStore::open(self.disks[index].path()).unwrap().version(extent)
        }
    }

    fn extent(index: u64) -> ExtentAddress {
        ExtentAddress { volume: uuid::Uuid::from_u128(77), index }
    }

    #[tokio::test]
    async fn a_write_lands_on_every_copy_and_reads_back_from_the_primary() {
        let cluster = Cluster::of_three().await;
        cluster.write(extent(0), 5).await.unwrap();
        assert_eq!(cluster.read(extent(0)).await.unwrap(), vec![5; 4096]);
        for member in [disk(1), disk(2), disk(3)] {
            assert_eq!(cluster.version_on(member, extent(0)), Some(1), "{member}");
        }
    }

    #[tokio::test]
    async fn a_discarded_extent_is_gone_from_every_copy_reads_as_zeros_and_can_be_written_again() {
        let cluster = Cluster::of_three().await;
        cluster.write(extent(0), 5).await.unwrap();
        cluster.write(extent(0), 6).await.unwrap();
        cluster.discard(extent(0)).await.unwrap();
        for member in [disk(1), disk(2), disk(3)] {
            assert_eq!(cluster.version_on(member, extent(0)), None, "{member}");
        }
        assert_eq!(cluster.read(extent(0)).await.unwrap(), vec![0; 4096]);
        cluster.write(extent(0), 7).await.unwrap();
        assert_eq!(cluster.read(extent(0)).await.unwrap(), vec![7; 4096]);
        for member in [disk(1), disk(2), disk(3)] {
            assert_eq!(cluster.version_on(member, extent(0)), Some(1), "{member}");
        }
    }

    #[tokio::test]
    async fn every_copy_keeps_what_a_snapshot_saw_and_a_discard_leaves_the_snapshot_readable() {
        let cluster = Cluster::of_three().await;
        cluster.write_in(extent(4), 1, 0).await.unwrap();
        cluster.write_in(extent(4), 2, 1).await.unwrap();
        assert_eq!(cluster.read(extent(4)).await.unwrap(), vec![2; 4096]);
        assert_eq!(cluster.read_as_of(extent(4), Some(1)).await.unwrap(), (vec![1; 4096], false));
        assert_eq!(cluster.read_as_of(extent(5), Some(1)).await.unwrap(), (vec![0; 4096], true));
        assert_eq!(cluster.read_as_of(extent(5), None).await.unwrap(), (vec![0; 4096], true));
        cluster.discard_in(extent(4), 2).await.unwrap();
        assert_eq!(cluster.read(extent(4)).await.unwrap(), vec![0; 4096]);
        assert_eq!(cluster.read_as_of(extent(4), Some(1)).await.unwrap().0, vec![1; 4096]);
        assert_eq!(cluster.read_as_of(extent(4), Some(2)).await.unwrap().0, vec![2; 4096]);
        for member in [disk(1), disk(2), disk(3)] {
            let index = usize::try_from(member.0.as_u128() - 1).unwrap();
            let store = ExtentStore::open(cluster.disks[index].path()).unwrap();
            assert_eq!(store.read_as_of(extent(4), 1, 0, BLOCK_BYTES).unwrap(), vec![1; 4096], "{member}");
            assert_eq!(store.read_as_of(extent(4), 2, 0, BLOCK_BYTES).unwrap(), vec![2; 4096], "{member}");
        }
    }

    #[tokio::test]
    async fn a_discard_fails_while_an_active_copy_cannot_be_reached() {
        let cluster = Cluster::of_three().await;
        cluster.write(extent(1), 5).await.unwrap();
        let (_, _, primary) = cluster.primary_of(extent(1));
        let secondary = [disk(1), disk(2), disk(3)].into_iter().find(|disk| *disk != primary).unwrap();
        cluster.take_down(secondary);
        assert!(cluster.discard(extent(1)).await.is_err());
    }

    #[tokio::test]
    async fn a_write_waits_for_every_active_copy_until_the_placement_moves_on() {
        let cluster = Cluster::of_three().await;
        let (_, _, primary) = cluster.primary_of(extent(1));
        let secondary = [disk(1), disk(2), disk(3)].into_iter().find(|disk| *disk != primary).unwrap();
        cluster.take_down(secondary);
        assert!(cluster.write(extent(1), 1).await.is_err());
        cluster.reconcile().await;
        cluster.write(extent(1), 2).await.unwrap();
        assert_eq!(cluster.read(extent(1)).await.unwrap(), vec![2; 4096]);
    }

    #[tokio::test]
    async fn when_the_primary_dies_the_next_one_seals_its_epoch_and_keeps_every_acknowledged_write() {
        let cluster = Cluster::of_three().await;
        cluster.write(extent(2), 7).await.unwrap();
        let (_, old_epoch, old_primary) = cluster.primary_of(extent(2));
        cluster.take_down(old_primary);
        cluster.reconcile().await;
        let (_, new_epoch, new_primary) = cluster.primary_of(extent(2));
        assert_ne!(new_primary, old_primary);
        assert!(new_epoch > old_epoch);
        assert_eq!(cluster.read(extent(2)).await.unwrap(), vec![7; 4096]);
        cluster.write(extent(2), 8).await.unwrap();
        assert_eq!(cluster.read(extent(2)).await.unwrap(), vec![8; 4096]);
    }

    #[tokio::test]
    async fn a_returning_copy_is_brought_up_to_date_then_promoted() {
        let cluster = Cluster::of_three().await;
        let (_, _, primary) = cluster.primary_of(extent(3));
        let lagging = [disk(1), disk(2), disk(3)].into_iter().find(|disk| *disk != primary).unwrap();
        cluster.take_down(lagging);
        cluster.reconcile().await;
        for round in 0..3 {
            cluster.write(extent(3), round).await.unwrap();
        }
        cluster.bring_back(lagging);
        cluster.reconcile().await;
        for _ in 0..3 {
            for member in [disk(1), disk(2), disk(3)] {
                cluster.service(member).look_after_groups().await;
            }
        }
        let placement = cluster.placement.get();
        let group = placement.group(extent(3).group(GROUPS)).unwrap();
        assert_eq!(group.active_members().count(), 3);
        assert_eq!(cluster.version_on(lagging, extent(3)), cluster.version_on(primary, extent(3)));
    }

    #[tokio::test]
    async fn a_returning_copy_also_receives_what_snapshots_froze_while_it_was_away() {
        let cluster = Cluster::of_three().await;
        let (_, _, primary) = cluster.primary_of(extent(6));
        let lagging = [disk(1), disk(2), disk(3)].into_iter().find(|disk| *disk != primary).unwrap();
        cluster.write_in(extent(6), 1, 0).await.unwrap();
        cluster.take_down(lagging);
        cluster.reconcile().await;
        cluster.write_in(extent(6), 2, 1).await.unwrap();
        cluster.write_in(extent(6), 3, 2).await.unwrap();
        cluster.bring_back(lagging);
        cluster.reconcile().await;
        for _ in 0..3 {
            for member in [disk(1), disk(2), disk(3)] {
                cluster.service(member).look_after_groups().await;
            }
        }
        let placement = cluster.placement.get();
        assert_eq!(placement.group(extent(6).group(GROUPS)).unwrap().active_members().count(), 3);
        let index = usize::try_from(lagging.0.as_u128() - 1).unwrap();
        let store = ExtentStore::open(cluster.disks[index].path()).unwrap();
        assert_eq!(store.read_as_of(extent(6), 1, 0, BLOCK_BYTES).unwrap(), vec![1; 4096]);
        assert_eq!(store.read_as_of(extent(6), 2, 0, BLOCK_BYTES).unwrap(), vec![2; 4096]);
        assert_eq!(store.read(extent(6), 0, BLOCK_BYTES).unwrap(), vec![3; 4096]);
        assert_eq!(store.label(extent(6)), Some(2));
    }

    #[tokio::test]
    async fn a_copy_the_placement_calls_unreachable_stays_recovering() {
        let cluster = Cluster::of_three().await;
        let (_, _, primary) = cluster.primary_of(extent(3));
        let lagging = [disk(1), disk(2), disk(3)].into_iter().find(|disk| *disk != primary).unwrap();
        cluster.take_down(lagging);
        cluster.reconcile().await;
        cluster.bring_back(lagging);
        for member in [disk(1), disk(2), disk(3)] {
            cluster.service(member).look_after_groups().await;
        }
        let placement = cluster.placement.get();
        let group = placement.group(extent(3).group(GROUPS)).unwrap();
        assert_eq!(group.role_of(lagging), Some(MemberRole::Recovering));
    }

    #[tokio::test]
    async fn a_recovery_pass_writes_the_placement_at_most_once_per_primary() {
        let cluster = Cluster::of_three().await;
        cluster.take_down(disk(3));
        cluster.reconcile().await;
        for index in 0..8 {
            cluster.write(extent(index), 1).await.unwrap();
        }
        cluster.bring_back(disk(3));
        cluster.reconcile().await;
        let before = cluster.placement.writes.load(Ordering::SeqCst);
        for _ in 0..2 {
            let pass_started = cluster.placement.writes.load(Ordering::SeqCst);
            for member in [disk(1), disk(2), disk(3)] {
                cluster.service(member).look_after_groups().await;
            }
            assert!(cluster.placement.writes.load(Ordering::SeqCst) - pass_started <= 3);
        }
        let placement = cluster.placement.get();
        assert!(placement.groups.iter().all(|group| group.active_members().count() == 3));
        assert!(cluster.placement.writes.load(Ordering::SeqCst) - before <= 6);
    }

    #[tokio::test]
    async fn two_copies_returning_to_the_same_group_are_both_promoted() {
        let cluster = Cluster::of_three().await;
        let (_, _, primary) = cluster.primary_of(extent(3));
        let returning: Vec<DiskId> =
            [disk(1), disk(2), disk(3)].into_iter().filter(|disk| *disk != primary).collect();
        for disk in &returning {
            cluster.take_down(*disk);
        }
        cluster.reconcile().await;
        cluster.write(extent(3), 7).await.unwrap();
        for disk in &returning {
            cluster.bring_back(*disk);
        }
        cluster.reconcile().await;
        for _ in 0..3 {
            for member in [disk(1), disk(2), disk(3)] {
                tokio::time::timeout(Duration::from_secs(30), cluster.service(member).look_after_groups())
                    .await
                    .expect("a recovery pass must finish");
            }
        }
        let placement = cluster.placement.get();
        assert!(placement.groups.iter().all(|group| group.active_members().count() == 3));
        for disk in returning {
            assert_eq!(cluster.version_on(disk, extent(3)), cluster.version_on(primary, extent(3)));
        }
    }

    #[tokio::test]
    async fn writes_skip_a_recovering_copy_the_placement_calls_unreachable() {
        let cluster = Cluster::of_three().await;
        let (_, _, primary) = cluster.primary_of(extent(3));
        let dead = [disk(1), disk(2), disk(3)].into_iter().find(|disk| *disk != primary).unwrap();
        cluster.take_down(dead);
        cluster.reconcile().await;
        let before = cluster.peers.calls_to_down_disks.load(Ordering::SeqCst);
        for round in 0..5 {
            cluster.write(extent(3), round).await.unwrap();
        }
        assert_eq!(cluster.peers.calls_to_down_disks.load(Ordering::SeqCst), before);
    }

    #[tokio::test]
    async fn a_disk_reports_a_peer_after_it_misses_two_pings_in_a_row() {
        let cluster = Cluster::of_three().await;
        cluster.take_down(disk(3));
        assert!(!cluster.service(disk(1)).probe_peers().await);
        assert!(cluster.service(disk(1)).unreachable_peers().is_empty());
        assert!(cluster.service(disk(1)).probe_peers().await);
        assert_eq!(cluster.service(disk(1)).unreachable_peers(), BTreeSet::from([disk(3)]));
        cluster.bring_back(disk(3));
        assert!(cluster.service(disk(1)).probe_peers().await);
        assert!(cluster.service(disk(1)).unreachable_peers().is_empty());
    }

    #[tokio::test]
    async fn a_damaged_block_is_repaired_from_another_copy_when_it_is_read() {
        let cluster = Cluster::of_three().await;
        cluster.write(extent(4), 9).await.unwrap();
        let (_, _, primary) = cluster.primary_of(extent(4));
        let index = usize::try_from(primary.0.as_u128() - 1).unwrap();
        cluster.disks[index].as_file().write_all_at(&[0xee; 16], DATA_START + 8192 + 10).unwrap();
        assert_eq!(cluster.read(extent(4)).await.unwrap(), vec![9; 4096]);
    }

    #[tokio::test]
    async fn a_fenced_node_cannot_write() {
        let cluster = Cluster::of_three().await;
        let mut placement = cluster.placement.get();
        placement
            .revoked_nodes
            .insert(cluster.client.clone(), Revocation { at: time::OffsetDateTime::UNIX_EPOCH });
        cluster.placement.set(placement);
        for member in [disk(1), disk(2), disk(3)] {
            cluster.service(member).look_after_groups().await;
        }
        let refused = loop {
            match cluster.write(extent(5), 1).await {
                Err(refusal @ Refusal::Revoked { .. }) => break refusal,
                Err(_) | Ok(()) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        };
        assert!(matches!(refused, Refusal::Revoked { .. }));
    }
}
