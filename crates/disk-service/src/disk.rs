use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use amafu_blockstore::protocol::{
    Adopt, ClientDiscard, ClientRead, ClientWrite, DeleteExtents, FetchExtent, GroupInventory,
    InventoryEntry, Outcome, Ping, ReplicatedWrite, Tombstone, WholeExtent,
};
use amafu_blockstore::recovery::{ExtentState, ExtentVersions, FrozenCopy, differences, unneeded_frozen};
use amafu_blockstore::rules::{
    DiskView, Refusal, Stamp, check_client_request, check_member_request, check_replication,
};
use amafu_blockstore::versions::{Replicated, next_version, on_replicated_write};
use amafu_blockstore::{EXTENT_BYTES, ExtentAddress};
use amafu_domain::NodeName;
use amafu_domain::kinds::block_device::{DiskId, DiskIo};
use amafu_domain::kinds::storage_placement::{MemberRole, StoragePlacementSpecification};
use bytes::Bytes;
use futures::future::join_all;
use uuid::Uuid;

use crate::extents::{ExtentError, ExtentStore};
use crate::locks::{Gates, KeyedLocks};
use crate::placement::{FetchedExtent, PeerError, Peers, PlacementCache, Promotion};
use crate::throttle::{RECOVERY_BYTES_PER_SECOND, RecoveryBudget};

pub type Answer<T> = Result<T, Refusal>;

const ADOPTION_ATTEMPTS: u32 = 15;
const ADOPTION_PAUSE: Duration = Duration::from_millis(200);
const RECOVERY_WARNING_INTERVAL: Duration = Duration::from_secs(60);
const MISSED_PINGS_TO_REPORT: u32 = 2;
const RECENT_IO: usize = 512;

type Placement = Arc<StoragePlacementSpecification>;

fn failed(reason: impl std::fmt::Display) -> Refusal {
    Refusal::Failed { reason: reason.to_string() }
}

fn unreachable_peer(error: PeerError) -> Refusal {
    failed(error)
}

fn done(outcome: Outcome) -> Answer<()> {
    match outcome {
        Outcome::Done => Ok(()),
        Outcome::Refused(refusal) => Err(refusal),
    }
}

pub struct DiskService {
    me: DiskId,
    node: NodeName,
    extents: Arc<ExtentStore>,
    placement: Arc<PlacementCache>,
    peers: Arc<dyn Peers>,
    sealed: Mutex<BTreeMap<u32, u64>>,
    extent_locks: KeyedLocks<ExtentAddress>,
    gates: Gates<u32>,
    last_recovery_warning: Mutex<Option<Instant>>,
    unreachable_peers: Mutex<BTreeSet<DiskId>>,
    missed_pings: Mutex<BTreeMap<DiskId, u32>>,
    io: Mutex<IoRecord>,
    recovery: RecoveryBudget,
}

#[derive(Default)]
struct IoRecord {
    recent: std::collections::VecDeque<Duration>,
    errors: u64,
}

impl IoRecord {
    fn record(&mut self, took: Option<Duration>, is_error: bool) {
        if let Some(took) = took {
            if self.recent.len() == RECENT_IO {
                self.recent.pop_front();
            }
            self.recent.push_back(took);
        }
        self.errors += u64::from(is_error);
    }

    fn summary(&self) -> DiskIo {
        let mut sorted: Vec<Duration> = self.recent.iter().copied().collect();
        sorted.sort_unstable();
        let index = (sorted.len() * 99 / 100).min(sorted.len().saturating_sub(1));
        let slow = sorted.get(index).copied().unwrap_or_default();
        DiskIo { slow_milliseconds: u64::try_from(slow.as_millis()).unwrap_or(u64::MAX), errors: self.errors }
    }
}

impl DiskService {
    #[must_use]
    pub fn new(
        me: DiskId,
        node: NodeName,
        extents: Arc<ExtentStore>,
        placement: Arc<PlacementCache>,
        peers: Arc<dyn Peers>,
    ) -> Self {
        Self {
            me,
            node,
            extents,
            placement,
            peers,
            sealed: Mutex::default(),
            extent_locks: KeyedLocks::default(),
            gates: Gates::default(),
            last_recovery_warning: Mutex::default(),
            unreachable_peers: Mutex::default(),
            missed_pings: Mutex::default(),
            io: Mutex::default(),
            recovery: RecoveryBudget::new(RECOVERY_BYTES_PER_SECOND, Instant::now()),
        }
    }

    #[must_use]
    pub fn disk(&self) -> DiskId {
        self.me
    }

    #[must_use]
    pub fn node_of(&self, disk: DiskId) -> Option<NodeName> {
        let (placement, _) = self.placement.current()?;
        placement.disks.get(&disk).map(|placed| placed.node.clone())
    }

    #[must_use]
    pub fn usage(&self) -> (u64, u64) {
        self.extents.usage()
    }

    async fn timed<T: Send + 'static>(
        &self,
        is_guest_path: bool,
        work: impl FnOnce(&ExtentStore) -> Result<T, ExtentError> + Send + 'static,
    ) -> Result<T, ExtentError> {
        let extents = Arc::clone(&self.extents);
        let started = Instant::now();
        let outcome =
            tokio::task::spawn_blocking(move || work(&extents)).await.map_err(std::io::Error::other)?;
        let is_error = matches!(outcome, Err(ExtentError::Io(_) | ExtentError::Corrupt { .. }));
        let took = is_guest_path.then(|| started.elapsed());
        self.io.lock().unwrap_or_else(PoisonError::into_inner).record(took, is_error);
        outcome
    }

    async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&ExtentStore) -> Result<T, ExtentError> + Send + 'static,
    ) -> Result<T, ExtentError> {
        self.timed(false, work).await
    }

    async fn on_guest_path<T: Send + 'static>(
        &self,
        work: impl FnOnce(&ExtentStore) -> Result<T, ExtentError> + Send + 'static,
    ) -> Result<T, ExtentError> {
        self.timed(true, work).await
    }

    #[must_use]
    pub fn io_health(&self) -> DiskIo {
        self.io.lock().unwrap_or_else(PoisonError::into_inner).summary()
    }

    async fn on_disk<T: Send + 'static>(
        &self,
        work: impl FnOnce(&ExtentStore) -> Result<T, ExtentError> + Send + 'static,
    ) -> Answer<T> {
        self.blocking(work).await.map_err(failed)
    }

    fn is_sealed(&self, group: u32, epoch: u64) -> bool {
        self.sealed.lock().unwrap_or_else(PoisonError::into_inner).get(&group) == Some(&epoch)
    }

    fn stamp(&self, group: u32, epoch: u64) -> Stamp {
        Stamp { group, epoch, client: self.node.clone() }
    }

    async fn checked<T>(&self, check: impl Fn(&DiskView<'_>) -> Answer<T>) -> Answer<(Placement, T)> {
        for attempt in 0..2 {
            let Some((placement, age)) = self.placement.current() else {
                self.placement.refresh().await.map_err(failed)?;
                continue;
            };
            let view = DiskView { me: self.me, placement: &placement, placement_age: age };
            match check(&view) {
                Ok(value) => return Ok((placement, value)),
                Err(Refusal::UnseenEpoch { .. } | Refusal::PlacementExpired) if attempt == 0 => {
                    self.placement.refresh().await.map_err(failed)?;
                }
                Err(refusal) => return Err(refusal),
            }
        }
        Err(Refusal::PlacementExpired)
    }

    async fn as_primary(&self, stamp: &Stamp) -> Answer<Placement> {
        let check = |view: &DiskView<'_>| check_client_request(view, stamp, true);
        let (placement, ()) = self.checked(check).await?;
        if !self.is_sealed(stamp.group, stamp.epoch) {
            self.seal(&placement, stamp.group, stamp.epoch).await?;
        }
        Ok(placement)
    }

    async fn seal(&self, placement: &StoragePlacementSpecification, group: u32, epoch: u64) -> Answer<()> {
        let members = placement.group(group).ok_or(Refusal::UnknownGroup { group })?;
        let others = members.active_members().filter(|disk| *disk != self.me);
        let adoptions = others.map(|member| async move {
            self.peers.adopt(member, &Adopt { group, epoch }).await.map_err(unreachable_peer).and_then(done)
        });
        for adoption in join_all(adoptions).await {
            adoption?;
        }
        self.sealed.lock().unwrap_or_else(PoisonError::into_inner).insert(group, epoch);
        Ok(())
    }

    async fn send_whole(&self, to: DiskId, stamp: &Stamp, extent: ExtentAddress) -> Answer<()> {
        let Some((version, data)) = self.on_disk(move |extents| extents.whole(extent)).await? else {
            return Ok(());
        };
        let label = self.extents.label(extent).unwrap_or_default();
        let request =
            WholeExtent { stamp: stamp.clone(), sender: self.me, extent, version, label, is_frozen: false };
        self.peers.put_whole(to, &request, Bytes::from(data)).await.map_err(unreachable_peer).and_then(done)
    }

    async fn send_frozen(&self, to: DiskId, stamp: &Stamp, copy: FrozenCopy) -> Answer<()> {
        let Some((version, data)) = self.on_disk(move |extents| extents.whole_frozen(copy)).await? else {
            return Ok(());
        };
        let request = WholeExtent {
            stamp: stamp.clone(),
            sender: self.me,
            extent: copy.extent,
            version,
            label: copy.label,
            is_frozen: true,
        };
        self.peers.put_whole(to, &request, Bytes::from(data)).await.map_err(unreachable_peer).and_then(done)
    }

    async fn replicate_to(&self, to: DiskId, request: &ReplicatedWrite, data: Bytes) -> Answer<()> {
        match self.peers.replicate(to, request, data).await.map_err(unreachable_peer)? {
            Outcome::Done => Ok(()),
            Outcome::Refused(Refusal::Stale { .. }) => {
                self.send_whole(to, &request.stamp, request.extent).await
            }
            Outcome::Refused(refusal) => Err(refusal),
        }
    }

    pub async fn client_write(&self, request: ClientWrite, data: Bytes) -> Answer<()> {
        self.recovery.note_guest_io(Instant::now());
        let _gate = self.gates.pass(&request.stamp.group).await;
        let placement = self.as_primary(&request.stamp).await?;
        let group = placement
            .group(request.stamp.group)
            .ok_or(Refusal::UnknownGroup { group: request.stamp.group })?;
        let _extent = self.extent_locks.lock(&request.extent).await;
        let version = next_version(self.extents.version(request.extent));
        let (extent, offset, written, generation) =
            (request.extent, request.offset, data.clone(), request.generation);
        self.on_guest_path(move |extents| extents.write_in(extent, offset, &written, version, generation))
            .await
            .map_err(failed)?;
        let replicated = ReplicatedWrite {
            stamp: self.stamp(request.stamp.group, request.stamp.epoch),
            sender: self.me,
            extent: request.extent,
            offset: request.offset,
            version,
            generation,
        };
        let is_reachable =
            |disk: &DiskId| placement.disks.get(disk).is_some_and(|placed| placed.is_reachable);
        let others = group.members.iter().filter(|member| {
            member.disk != self.me && (member.role == MemberRole::Active || is_reachable(&member.disk))
        });
        let copies = others.map(|member| {
            let (replicated, data) = (&replicated, data.clone());
            async move { (member.role, self.replicate_to(member.disk, replicated, data).await) }
        });
        for (role, copied) in join_all(copies).await {
            match (role, copied) {
                (MemberRole::Active, Err(refusal)) => return Err(refusal),
                (MemberRole::Recovering, Err(refusal)) => {
                    tracing::debug!(%refusal, "a recovering copy missed a write; recovery will bring it up to date");
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub async fn client_discard(&self, request: ClientDiscard) -> Answer<()> {
        self.recovery.note_guest_io(Instant::now());
        let _gate = self.gates.pass(&request.stamp.group).await;
        let placement = self.as_primary(&request.stamp).await?;
        let group = placement
            .group(request.stamp.group)
            .ok_or(Refusal::UnknownGroup { group: request.stamp.group })?;
        let (extent, generation) = (request.extent, request.generation);
        let _extent = self.extent_locks.lock(&extent).await;
        let version = next_version(self.extents.version(extent));
        self.on_disk(move |extents| extents.discard_in(extent, version, generation)).await?;
        let deletion = DeleteExtents {
            stamp: self.stamp(request.stamp.group, request.stamp.epoch),
            sender: self.me,
            extents: vec![extent],
            tombstone: Some(Tombstone { version, generation }),
            frozen: Vec::new(),
        };
        let is_reachable =
            |disk: &DiskId| placement.disks.get(disk).is_some_and(|placed| placed.is_reachable);
        let others = group.members.iter().filter(|member| {
            member.disk != self.me && (member.role == MemberRole::Active || is_reachable(&member.disk))
        });
        let deletions = others.map(|member| {
            let deletion = &deletion;
            async move {
                let deleted =
                    self.peers.delete(member.disk, deletion).await.map_err(unreachable_peer).and_then(done);
                (member.role, deleted)
            }
        });
        for (role, deleted) in join_all(deletions).await {
            if let (MemberRole::Active, Err(refusal)) = (role, deleted) {
                return Err(refusal);
            }
        }
        Ok(())
    }

    pub async fn client_read(&self, request: ClientRead) -> Answer<(Bytes, bool)> {
        self.recovery.note_guest_io(Instant::now());
        let placement = self.as_primary(&request.stamp).await?;
        let (extent, offset, length, as_of) = (request.extent, request.offset, request.length, request.as_of);
        let is_absent = !self.extents.holds_as_of(extent, as_of);
        let read = move |extents: &ExtentStore| match as_of {
            Some(snapshot) => extents.read_as_of(extent, snapshot, offset, length),
            None => extents.read(extent, offset, length),
        };
        match self.on_guest_path(read).await {
            Ok(data) => Ok((Bytes::from(data), is_absent)),
            Err(ExtentError::Corrupt { .. }) => {
                tracing::warn!(?extent, "a damaged extent is repaired from another copy before it is read");
                self.repair(&placement, request.stamp.group, extent).await?;
                Ok((Bytes::from(self.on_disk(read).await?), is_absent))
            }
            Err(error) => Err(failed(error)),
        }
    }

    async fn repair(
        &self,
        placement: &StoragePlacementSpecification,
        group: u32,
        extent: ExtentAddress,
    ) -> Answer<()> {
        let members = placement.group(group).ok_or(Refusal::UnknownGroup { group })?;
        let request = FetchExtent { stamp: self.stamp(group, members.epoch), sender: self.me, extent };
        for source in members.active_members().filter(|disk| *disk != self.me) {
            if let Ok(Some(fetched)) = self.peers.fetch_whole(source, &request).await {
                let FetchedExtent { version, data } = fetched;
                return self.on_disk(move |extents| extents.put_whole(extent, version, &data)).await;
            }
        }
        Err(failed("no other copy of the extent could be read"))
    }

    pub async fn replicate(&self, request: ReplicatedWrite, data: Bytes) -> Answer<()> {
        self.checked(|view| check_replication(view, &request.stamp, request.sender)).await?;
        let _extent = self.extent_locks.lock(&request.extent).await;
        match on_replicated_write(self.extents.version(request.extent), request.version) {
            Replicated::Apply => {
                let (extent, offset, version, generation) =
                    (request.extent, request.offset, request.version, request.generation);
                self.on_guest_path(move |extents| {
                    extents.write_in(extent, offset, &data, version, generation)
                })
                .await
                .map_err(failed)
            }
            Replicated::AlreadyApplied => Ok(()),
            Replicated::NeedsWholeExtent { have } => Err(Refusal::Stale { have }),
        }
    }

    pub async fn put_whole(&self, request: WholeExtent, data: Bytes) -> Answer<()> {
        self.checked(|view| check_replication(view, &request.stamp, request.sender)).await?;
        let _extent = self.extent_locks.lock(&request.extent).await;
        let (extent, version, label) = (request.extent, request.version, request.label);
        if request.is_frozen {
            let copy = FrozenCopy { extent, label };
            return self.on_disk(move |extents| extents.put_frozen(copy, version, &data)).await;
        }
        let is_current = self.extents.version(extent).is_some_and(|have| {
            have > version || (have == version && self.extents.label(extent) == Some(label))
        });
        if is_current {
            return Ok(());
        }
        self.on_disk(move |extents| extents.put_whole_in(extent, version, label, &data)).await
    }

    pub async fn fetch_whole(&self, request: FetchExtent) -> Answer<Option<FetchedExtent>> {
        self.checked(|view| check_member_request(view, &request.stamp, request.sender)).await?;
        let extent = request.extent;
        let whole = self.on_disk(move |extents| extents.whole(extent)).await?;
        Ok(whole.map(|(version, data)| FetchedExtent { version, data: Bytes::from(data) }))
    }

    pub async fn inventory(&self, request: GroupInventory) -> Answer<Vec<InventoryEntry>> {
        let (placement, _) =
            self.checked(|view| check_replication(view, &request.stamp, request.sender)).await?;
        Ok(self
            .group_versions(placement.groups.len(), request.stamp.group)
            .into_iter()
            .map(|(extent, state)| InventoryEntry {
                extent,
                version: state.version,
                label: state.label,
                frozen: state.frozen.into_iter().collect(),
            })
            .collect())
    }

    fn group_versions(&self, groups: usize, group: u32) -> ExtentVersions {
        let groups = u32::try_from(groups).unwrap_or(u32::MAX);
        self.extents.states(|extent| extent.group(groups) == group)
    }

    pub async fn delete(&self, request: DeleteExtents) -> Answer<()> {
        self.checked(|view| check_replication(view, &request.stamp, request.sender)).await?;
        for extent in request.extents {
            let _extent = self.extent_locks.lock(&extent).await;
            match request.tombstone {
                Some(Tombstone { version, generation }) => {
                    self.on_disk(move |extents| extents.discard_in(extent, version, generation)).await?;
                }
                None => self.on_disk(move |extents| extents.delete(extent)).await?,
            }
        }
        for copy in request.frozen {
            let _extent = self.extent_locks.lock(&copy.extent).await;
            self.on_disk(move |extents| extents.forget_frozen(copy)).await?;
        }
        Ok(())
    }

    pub async fn adopt(&self, request: Adopt) -> Answer<()> {
        for _ in 0..ADOPTION_ATTEMPTS {
            let placement = self.placement.refresh().await.map_err(failed)?;
            let epoch = placement.group(request.group).map_or(0, |group| group.epoch);
            if epoch >= request.epoch {
                return Ok(());
            }
            tokio::time::sleep(ADOPTION_PAUSE).await;
        }
        Err(Refusal::UnseenEpoch { epoch: request.epoch })
    }

    pub async fn forget_volume(&self, volume: Uuid) -> Answer<()> {
        for copy in self.extents.frozen_copies(|extent| extent.volume == volume) {
            let _extent = self.extent_locks.lock(&copy.extent).await;
            self.on_disk(move |extents| extents.forget_frozen(copy)).await?;
        }
        for (extent, _) in self.extents.inventory(|extent| extent.volume == volume) {
            let _extent = self.extent_locks.lock(&extent).await;
            self.on_disk(move |extents| extents.delete(extent)).await?;
        }
        Ok(())
    }

    #[must_use]
    pub fn extent_states(&self) -> ExtentVersions {
        self.extents.states(|_| true)
    }

    pub async fn forget_unneeded_frozen(
        &self,
        states: &ExtentVersions,
        snapshots: &BTreeMap<Uuid, BTreeSet<u64>>,
    ) {
        let unneeded = unneeded_frozen(states, snapshots);
        let count = unneeded.len();
        for copy in unneeded {
            let _extent = self.extent_locks.lock(&copy.extent).await;
            if let Err(refusal) = self.on_disk(move |extents| extents.forget_frozen(copy)).await {
                tracing::warn!(%refusal, ?copy, "a frozen extent no snapshot needs could not be forgotten");
            }
        }
        if count > 0 {
            tracing::info!(count, "forgot frozen extents that no snapshot reads any more");
        }
    }

    pub async fn probe_peers(&self) -> bool {
        let Some((placement, _)) = self.placement.current() else {
            return false;
        };
        let peers = placement.disks.keys().copied().filter(|disk| *disk != self.me);
        let probes = peers.map(|peer| async move {
            let answered = self.peers.ping(peer, &Ping { sender: self.me }).await;
            (peer, matches!(answered, Ok(Outcome::Done)))
        });
        let answers = join_all(probes).await;
        let unreachable: BTreeSet<DiskId> = {
            let mut missed = self.missed_pings.lock().unwrap_or_else(PoisonError::into_inner);
            missed.retain(|peer, _| answers.iter().any(|(probed, _)| probed == peer));
            for (peer, answered) in &answers {
                let count = missed.entry(*peer).or_default();
                *count = if *answered { 0 } else { count.saturating_add(1) };
            }
            missed
                .iter()
                .filter(|(_, count)| **count >= MISSED_PINGS_TO_REPORT)
                .map(|(peer, _)| *peer)
                .collect()
        };
        let mut reported = self.unreachable_peers.lock().unwrap_or_else(PoisonError::into_inner);
        let is_changed = *reported != unreachable;
        *reported = unreachable;
        is_changed
    }

    #[must_use]
    pub fn unreachable_peers(&self) -> BTreeSet<DiskId> {
        self.unreachable_peers.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub async fn look_after_groups(&self) {
        let Some((placement, _)) = self.placement.current() else {
            return;
        };
        let mut caught_up = Vec::new();
        let mut failures = Vec::new();
        for (number, group) in (0_u32..).zip(&placement.groups) {
            if group.primary() != Some(self.me) {
                continue;
            }
            if !self.is_sealed(number, group.epoch)
                && self.seal(&placement, number, group.epoch).await.is_err()
            {
                continue;
            }
            let reachable = group
                .recovering_members()
                .filter(|member| placement.disks.get(member).is_some_and(|disk| disk.is_reachable))
                .collect::<Vec<_>>();
            for member in reachable {
                let promotion = Promotion { group: number, disk: member, epoch: group.epoch };
                match self.catch_up(&placement, promotion).await {
                    Ok(true) => caught_up.push(promotion),
                    Ok(false) => {}
                    Err(refusal) => failures.push((promotion, refusal)),
                }
            }
        }
        if let Err(refusal) = self.promote(&placement, &caught_up).await {
            failures.extend(caught_up.iter().map(|promotion| (*promotion, refusal.clone())));
        }
        self.report_recovery_failures(&failures);
    }

    fn report_recovery_failures(&self, failures: &[(Promotion, Refusal)]) {
        let Some((first, refusal)) = failures.first() else {
            return;
        };
        let mut last = self.last_recovery_warning.lock().unwrap_or_else(PoisonError::into_inner);
        if last.is_some_and(|at| at.elapsed() < RECOVERY_WARNING_INTERVAL) {
            return;
        }
        *last = Some(Instant::now());
        tracing::warn!(
            copies = failures.len(),
            group = first.group,
            member = %first.disk,
            %refusal,
            "copies could not be recovered this pass"
        );
    }

    async fn member_versions(&self, stamp: &Stamp, member: DiskId) -> Answer<ExtentVersions> {
        let request = GroupInventory { stamp: stamp.clone(), sender: self.me };
        let entries = self.peers.inventory(member, &request).await.map_err(unreachable_peer)?;
        Ok(entries
            .into_iter()
            .map(|entry| {
                let state = ExtentState {
                    version: entry.version,
                    label: entry.label,
                    frozen: entry.frozen.into_iter().collect(),
                };
                (entry.extent, state)
            })
            .collect())
    }

    async fn is_caught_up(
        &self,
        placement: &StoragePlacementSpecification,
        promotion: Promotion,
    ) -> Answer<bool> {
        let stamp = self.stamp(promotion.group, promotion.epoch);
        let mine = self.group_versions(placement.groups.len(), promotion.group);
        Ok(differences(&mine, &self.member_versions(&stamp, promotion.disk).await?).is_empty())
    }

    async fn catch_up(
        &self,
        placement: &StoragePlacementSpecification,
        promotion: Promotion,
    ) -> Answer<bool> {
        let stamp = self.stamp(promotion.group, promotion.epoch);
        let mine = self.group_versions(placement.groups.len(), promotion.group);
        let missing = differences(&mine, &self.member_versions(&stamp, promotion.disk).await?);
        if missing.is_empty() {
            return Ok(true);
        }
        for extent in missing.to_copy {
            self.recovery.wait_for(EXTENT_BYTES).await;
            let _extent = self.extent_locks.lock(&extent).await;
            self.send_whole(promotion.disk, &stamp, extent).await?;
        }
        for copy in missing.frozen_to_copy {
            self.recovery.wait_for(EXTENT_BYTES).await;
            let _extent = self.extent_locks.lock(&copy.extent).await;
            self.send_frozen(promotion.disk, &stamp, copy).await?;
        }
        if !missing.to_delete.is_empty() || !missing.frozen_to_delete.is_empty() {
            let request = DeleteExtents {
                stamp,
                sender: self.me,
                extents: missing.to_delete,
                tombstone: None,
                frozen: missing.frozen_to_delete,
            };
            self.peers.delete(promotion.disk, &request).await.map_err(unreachable_peer).and_then(done)?;
        }
        Ok(false)
    }

    async fn promote(
        &self,
        placement: &StoragePlacementSpecification,
        caught_up: &[Promotion],
    ) -> Answer<()> {
        let groups: BTreeSet<u32> = caught_up.iter().map(|promotion| promotion.group).collect();
        let mut closed = Vec::new();
        for group in &groups {
            closed.push(self.gates.close(group).await);
        }
        let mut ready = Vec::new();
        for promotion in caught_up {
            if self.is_caught_up(placement, *promotion).await? {
                ready.push(*promotion);
            }
        }
        if ready.is_empty() {
            return Ok(());
        }
        let promoted = self.placement.source().promote(&ready).await.map_err(failed)?;
        self.placement.refresh().await.map_err(failed)?;
        drop(closed);
        tracing::info!(copies = promoted.len(), "recovered copies are active again");
        Ok(())
    }

    pub async fn scrub(&self, extent: ExtentAddress) -> Answer<()> {
        if self.on_disk(move |extents| extents.verify(extent)).await.is_ok() {
            return Ok(());
        }
        let Some((placement, _)) = self.placement.current() else {
            return Err(Refusal::PlacementExpired);
        };
        let number = extent.group(u32::try_from(placement.groups.len()).unwrap_or(u32::MAX));
        tracing::warn!(?extent, "scrubbing found a damaged extent; repairing it from another copy");
        let _extent = self.extent_locks.lock(&extent).await;
        self.repair(&placement, number, extent).await
    }

    #[must_use]
    pub fn extents(&self) -> Vec<ExtentAddress> {
        self.extents.inventory(|_| true).into_iter().map(|(extent, _)| extent).collect()
    }
}

#[cfg(test)]
mod io_record_tests {
    use super::*;

    #[test]
    fn slow_bulk_work_does_not_make_a_disk_look_slow_but_its_errors_count() {
        let mut record = IoRecord::default();
        for _ in 0..100 {
            record.record(Some(Duration::from_millis(5)), false);
            record.record(None, false);
        }
        record.record(None, true);
        assert_eq!(record.summary(), DiskIo { slow_milliseconds: 5, errors: 1 });
    }
}
