use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddrV4;
use std::sync::Arc;
use std::time::Duration;

use amafu_blockstore::EXTENT_BYTES;
use amafu_blockstore::capacity::{DiskUsage, backend_status};
use amafu_blockstore::membership::{self, GroupView};
use amafu_blockstore::placement::{Candidate, failure_domains, place};
use amafu_blockstore::protocol::DISK_SERVICE_PORT;
use amafu_domain::durability::Durability;
use amafu_domain::features::Feature;
use amafu_domain::kinds::block_device::{BlockDevice, DeviceState, DiskId};
use amafu_domain::kinds::cluster_version::{ClusterVersion, cluster_version_name};
use amafu_domain::kinds::node::Node;
use amafu_domain::kinds::storage_backend::{DistributedStatus, StorageBackend, StorageProviderSpecification};
use amafu_domain::kinds::storage_placement::{
    MemberRole, PlacedDisk, StoragePlacement, StoragePlacementShard, StoragePlacementSpecification,
};
use amafu_domain::{Change, Object, ObjectId, ObjectName, ObjectReference};
use amafu_interfaces::objects::{apply, get, list};
use amafu_interfaces::placements::{create_placement, read_placement, remove_placement, write_placement};
use amafu_interfaces::{ActionError, Clock, Consistency, Store};
use amafu_reconciler::{Controller, KeyMapping, WatchedKind};
use time::OffsetDateTime;

pub const REACHABLE_WITHIN: Duration = Duration::from_secs(15);
pub const FAILURE_GRACE: Duration = Duration::from_secs(600);
const SLOW_DISK_FLOOR_MILLISECONDS: u64 = 200;
const SLOW_DISK_FACTOR: u64 = 5;
const RECOVERY_BUDGET: usize = 32;
const GIBIBYTE: u64 = 1 << 30;

#[derive(Debug, Clone, PartialEq)]
pub struct PlacementObservation {
    pub backend: Option<Object<StorageBackend>>,
    pub devices: Vec<Object<BlockDevice>>,
    pub nodes: Vec<Object<Node>>,
    pub placement: Option<Object<StoragePlacement>>,
    pub should_shard: bool,
    pub now: OffsetDateTime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlacementAction {
    Create { specification: StoragePlacementSpecification, should_shard: bool },
    Update { generation: u64, specification: StoragePlacementSpecification, should_shard: bool },
    ReportCapacity { observed_generation: u64, status: DistributedStatus },
    Remove,
}

#[derive(Debug, Clone)]
struct DiskState {
    placed: PlacedDisk,
    is_reachable: bool,
    is_wanted: bool,
    is_failing: bool,
    candidate: Candidate,
}

fn move_off_failing_disks(states: &mut BTreeMap<DiskId, DiskState>, pieces: usize) {
    let healthy: Vec<Candidate> = states
        .values()
        .filter(|state| state.is_wanted && !state.is_failing)
        .map(|state| state.candidate.clone())
        .collect();
    if failure_domains(&healthy) < pieces {
        return;
    }
    for state in states.values_mut().filter(|state| state.is_failing) {
        state.is_wanted = false;
    }
}

fn age(now: OffsetDateTime, then: Option<OffsetDateTime>) -> Duration {
    then.map_or(Duration::MAX, |then| Duration::try_from(now - then).unwrap_or(Duration::ZERO))
}

fn distributed_settings(backend: &Object<StorageBackend>) -> Option<(&[ObjectName], Durability)> {
    match &backend.specification.provider {
        StorageProviderSpecification::Distributed { devices, durability, .. } => Some((devices, *durability)),
        _ => None,
    }
}

fn is_much_slower(disk: DiskId, latencies: &BTreeMap<DiskId, u64>) -> bool {
    let Some(own) = latencies.get(&disk).copied() else {
        return false;
    };
    let mut others: Vec<u64> =
        latencies.iter().filter(|(other, _)| **other != disk).map(|(_, latency)| *latency).collect();
    if others.len() < 2 {
        return false;
    }
    others.sort_unstable();
    let median = others[others.len() / 2];
    own >= SLOW_DISK_FLOOR_MILLISECONDS && own > median.saturating_mul(SLOW_DISK_FACTOR)
}

fn is_cut_off(disk: DiskId, fresh_reports: &BTreeMap<DiskId, &BTreeSet<DiskId>>) -> bool {
    let witnesses: Vec<&&BTreeSet<DiskId>> =
        fresh_reports.iter().filter(|(reporter, _)| **reporter != disk).map(|(_, report)| report).collect();
    let reporting = witnesses.iter().filter(|report| report.contains(&disk)).count();
    !witnesses.is_empty() && reporting * 2 > witnesses.len()
}

fn disk_states(
    observation: &PlacementObservation,
    backend: &Object<StorageBackend>,
    listed: &[ObjectName],
) -> BTreeMap<DiskId, DiskState> {
    let fresh_reports: BTreeMap<DiskId, &BTreeSet<DiskId>> = observation
        .devices
        .iter()
        .filter(|device| age(observation.now, device.status.last_heartbeat) < REACHABLE_WITHIN)
        .filter_map(|device| Some((device.status.claimed_disk()?, &device.status.unreachable_peers)))
        .collect();
    let fresh_latencies: BTreeMap<DiskId, u64> = observation
        .devices
        .iter()
        .filter(|device| age(observation.now, device.status.last_heartbeat) < REACHABLE_WITHIN)
        .filter_map(|device| Some((device.status.claimed_disk()?, device.status.io?.slow_milliseconds)))
        .collect();
    let mut states = BTreeMap::new();
    for device in &observation.devices {
        let DeviceState::Claimed { backend: owner, disk } = &device.status.state else {
            continue;
        };
        if *owner != backend.metadata.name {
            continue;
        }
        let node = observation
            .nodes
            .iter()
            .find(|node| node.metadata.name.as_str() == device.specification.node.as_str());
        let failure_domain = node
            .and_then(|node| node.specification.zone.as_ref().map(ToString::to_string))
            .unwrap_or_else(|| device.specification.node.to_string());
        let address = node
            .and_then(|node| node.status.storage_address.or(node.status.underlay_address))
            .map(|address| SocketAddrV4::new(address, DISK_SERVICE_PORT));
        let heartbeat_age = age(observation.now, device.status.last_heartbeat);
        let is_reachable = heartbeat_age < REACHABLE_WITHIN
            && !is_cut_off(*disk, &fresh_reports)
            && !is_much_slower(*disk, &fresh_latencies);
        let weight = u32::try_from((device.specification.size_bytes / GIBIBYTE).max(1)).unwrap_or(u32::MAX);
        let placed = PlacedDisk {
            device: device.metadata.name.clone(),
            node: device.specification.node.clone(),
            failure_domain: failure_domain.clone(),
            weight: u64::from(weight),
            address,
            is_reachable,
        };
        let is_wanted = listed.contains(&device.metadata.name) && heartbeat_age < FAILURE_GRACE;
        states.insert(
            *disk,
            DiskState {
                placed,
                is_reachable,
                is_wanted,
                is_failing: device.status.is_failing(),
                candidate: Candidate { disk: *disk, failure_domain, weight },
            },
        );
    }
    states
}

fn initial_placement(
    groups: u32,
    durability: Durability,
    states: &BTreeMap<DiskId, DiskState>,
) -> Option<StoragePlacementSpecification> {
    let candidates: Vec<Candidate> = states
        .values()
        .filter(|state| state.is_wanted && state.is_reachable)
        .map(|state| state.candidate.clone())
        .collect();
    if failure_domains(&candidates) < durability.failure_domains_needed() {
        return None;
    }
    Some(StoragePlacementSpecification {
        durability,
        disks: states.iter().map(|(disk, state)| (*disk, state.placed.clone())).collect(),
        groups: (0..groups)
            .map(|group| membership::initial(&place(group, &candidates, durability.pieces())))
            .collect(),
        revoked_nodes: BTreeMap::new(),
        shards: 0,
    })
}

fn next_placement(
    current: &StoragePlacementSpecification,
    durability: Durability,
    states: &BTreeMap<DiskId, DiskState>,
) -> StoragePlacementSpecification {
    let candidates: Vec<Candidate> =
        states.values().filter(|state| state.is_wanted).map(|state| state.candidate.clone()).collect();
    let reachable: BTreeSet<DiskId> =
        states.iter().filter(|(_, state)| state.is_reachable).map(|(disk, _)| *disk).collect();
    let pieces = durability.pieces();
    let mut next = current.clone();
    next.durability = durability;
    let mut recovering =
        current.groups.iter().filter(|group| group.recovering_members().next().is_some()).count();
    let mut order: Vec<usize> = (0..current.groups.len()).collect();
    order.sort_by_key(|index| current.groups[*index].active_members().count());
    for index in order {
        let group_number = u32::try_from(index).unwrap_or(u32::MAX);
        let wanted = place(group_number, &candidates, pieces);
        let was_recovering = current.groups[index].recovering_members().next().is_some();
        let view = GroupView {
            wanted: &wanted,
            pieces,
            reachable: &reachable,
            may_add_members: was_recovering || recovering < RECOVERY_BUDGET,
        };
        let group = membership::next(&current.groups[index], &view);
        if !was_recovering && group.members.iter().any(|member| member.role == MemberRole::Recovering) {
            recovering += 1;
        }
        next.groups[index] = group;
    }
    let members: BTreeSet<DiskId> =
        next.groups.iter().flat_map(|group| group.members.iter().map(|member| member.disk)).collect();
    next.disks = states
        .iter()
        .filter(|(disk, state)| state.is_wanted || members.contains(disk))
        .map(|(disk, state)| (*disk, state.placed.clone()))
        .collect();
    for disk in &members {
        if let Some(previous) = current.disks.get(disk)
            && !next.disks.contains_key(disk)
        {
            next.disks.insert(*disk, PlacedDisk { is_reachable: false, ..previous.clone() });
        }
    }
    next
}

fn usage(observation: &PlacementObservation, placement: &StoragePlacementSpecification) -> Vec<DiskUsage> {
    observation
        .devices
        .iter()
        .filter_map(|device| {
            let disk = device.status.claimed_disk()?;
            placement.disks.contains_key(&disk).then(|| DiskUsage {
                disk,
                capacity_bytes: device.status.extent_slots * EXTENT_BYTES,
                used_bytes: device.status.used_extent_slots * EXTENT_BYTES,
            })
        })
        .collect()
}

#[must_use]
pub fn plan_placement(observation: &PlacementObservation) -> Vec<PlacementAction> {
    let Some(backend) = observation.backend.as_ref().filter(|backend| !backend.metadata.is_deleting) else {
        return if observation.backend.is_none() && observation.placement.is_some() {
            vec![PlacementAction::Remove]
        } else {
            Vec::new()
        };
    };
    let Some((listed, durability)) = distributed_settings(backend) else {
        return Vec::new();
    };
    let mut states = disk_states(observation, backend, listed);
    move_off_failing_disks(&mut states, durability.pieces());
    let groups = match &backend.specification.provider {
        StorageProviderSpecification::Distributed { placement_groups, .. } => *placement_groups,
        _ => 0,
    };
    let mut actions = Vec::new();
    let wanted = match &observation.placement {
        None => match initial_placement(groups, durability, &states) {
            Some(specification) => {
                actions.push(PlacementAction::Create {
                    specification: specification.clone(),
                    should_shard: observation.should_shard,
                });
                specification
            }
            None => return actions,
        },
        Some(current) => {
            let specification = next_placement(&current.specification, durability, &states);
            let is_sharded = current.specification.shards > 0;
            if specification != current.specification || is_sharded != observation.should_shard {
                actions.push(PlacementAction::Update {
                    generation: current.metadata.generation,
                    specification: specification.clone(),
                    should_shard: observation.should_shard,
                });
            }
            specification
        }
    };
    let capacity = backend_status(&wanted, &usage(observation, &wanted));
    if backend.status.distributed.as_ref() != Some(&capacity) {
        actions.push(PlacementAction::ReportCapacity {
            observed_generation: backend.metadata.generation,
            status: capacity,
        });
    }
    actions
}

pub struct StoragePlacementController {
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
}

impl StoragePlacementController {
    #[must_use]
    pub fn new(store: Arc<dyn Store>, clock: Arc<dyn Clock>) -> Self {
        Self { store, clock }
    }

    async fn is_sharding_enabled(&self) -> Result<bool, ActionError> {
        let reference = ObjectReference::of::<ClusterVersion>(None, cluster_version_name());
        let version =
            get::<ClusterVersion>(self.store.as_ref(), &reference, Consistency::Linearizable).await?;
        Ok(version.is_some_and(|version| Feature::ShardedPlacement.is_enabled(&version.specification)))
    }
}

impl Controller for StoragePlacementController {
    type Key = ObjectReference;
    type Observation = PlacementObservation;
    type Action = PlacementAction;

    const NAME: &'static str = "storage-placement";
    const WATCHES: &'static [WatchedKind<ObjectReference>] = &[
        WatchedKind {
            kind: "StorageBackend",
            mapping: KeyMapping::ObjectKey(|reference| Some(reference.clone())),
        },
        WatchedKind { kind: "BlockDevice", mapping: KeyMapping::EveryKey },
        WatchedKind { kind: "Node", mapping: KeyMapping::EveryKey },
        WatchedKind { kind: "ClusterVersion", mapping: KeyMapping::EveryKey },
    ];

    async fn discover_keys(&self) -> Result<Vec<ObjectReference>, ActionError> {
        let store = self.store.as_ref();
        let mut keys: BTreeSet<ObjectReference> =
            list::<StorageBackend>(store, None, Consistency::Linearizable)
                .await?
                .iter()
                .filter(|backend| distributed_settings(backend).is_some())
                .map(Object::reference)
                .collect();
        for placement in list::<StoragePlacement>(store, None, Consistency::Linearizable).await? {
            keys.insert(ObjectReference::of::<StorageBackend>(None, placement.metadata.name.clone()));
        }
        for shard in list::<StoragePlacementShard>(store, None, Consistency::Linearizable).await? {
            keys.insert(ObjectReference::of::<StorageBackend>(None, shard.specification.backend.clone()));
        }
        Ok(keys.into_iter().collect())
    }

    async fn observe(&self, key: &ObjectReference) -> Result<PlacementObservation, ActionError> {
        let store = self.store.as_ref();
        Ok(PlacementObservation {
            backend: get::<StorageBackend>(store, key, Consistency::Linearizable).await?,
            devices: list::<BlockDevice>(store, None, Consistency::Linearizable).await?,
            nodes: list::<Node>(store, None, Consistency::Linearizable).await?,
            placement: read_placement(store, &key.name).await?.map(|stored| Object {
                specification: StoragePlacementSpecification {
                    shards: stored.index.specification.shards,
                    ..stored.specification
                },
                ..stored.index
            }),
            should_shard: self.is_sharding_enabled().await?,
            now: self.clock.now(),
        })
    }

    fn plan(&self, observation: &PlacementObservation) -> Vec<PlacementAction> {
        plan_placement(observation)
    }

    async fn apply(&self, key: &ObjectReference, action: PlacementAction) -> Result<(), ActionError> {
        let store = self.store.as_ref();
        match action {
            PlacementAction::Create { specification, should_shard } => {
                let id = ObjectId::from_uuid(uuid::Uuid::new_v4());
                create_placement(store, &key.name, id, specification, should_shard).await?;
                tracing::info!(backend = %key.name, "the distributed backend has its first placement");
            }
            PlacementAction::Update { generation, specification, should_shard } => {
                let stored = read_placement(store, &key.name)
                    .await?
                    .filter(|stored| stored.generation() == generation)
                    .ok_or_else(|| ActionError::retryable("the placement changed while it was planned"))?;
                write_placement(store, &key.name, &stored, specification, should_shard).await?;
            }
            PlacementAction::ReportCapacity { observed_generation, status } => {
                if let Some(backend) = get::<StorageBackend>(store, key, Consistency::Linearizable).await? {
                    let status = amafu_domain::kinds::storage_backend::StorageBackendStatus {
                        distributed: Some(status),
                        ..backend.status
                    };
                    apply::<StorageBackend>(store, key, Change::UpdateStatus { observed_generation, status })
                        .await?;
                }
            }
            PlacementAction::Remove => remove_placement(store, &key.name).await?,
        }
        Ok(())
    }

    fn revisit_after(&self, _observation: &PlacementObservation) -> Option<Duration> {
        Some(Duration::from_secs(2))
    }
}

#[cfg(test)]
mod tests {
    use amafu_domain::NodeName;
    use amafu_domain::kinds::block_device::{BlockDeviceSpecification, BlockDeviceStatus, DiskHealth};
    use amafu_domain::kinds::node::{NodeSpecification, NodeStatus};
    use amafu_domain::kinds::storage_backend::{
        MOST_PLACEMENT_GROUPS, MOST_UNSHARDED_PLACEMENT_GROUPS, StorageBackendSpecification,
        StorageBackendStatus,
    };
    use amafu_domain::kinds::storage_placement::GroupHealth;

    use super::*;
    use crate::testing::metadata;

    const GROUPS: u32 = 16;

    fn now() -> OffsetDateTime {
        OffsetDateTime::UNIX_EPOCH + Duration::from_secs(10_000)
    }

    fn backend(devices: &[&str]) -> Object<StorageBackend> {
        Object {
            metadata: metadata("pool", None),
            specification: StorageBackendSpecification {
                provider: StorageProviderSpecification::Distributed {
                    devices: devices.iter().map(|name| ObjectName::new(*name).unwrap()).collect(),
                    durability: Durability::default(),
                    placement_groups: GROUPS,
                    device_class: None,
                },
            },
            status: StorageBackendStatus::default(),
        }
    }

    fn device(number: u128, heartbeat_age: Duration) -> Object<BlockDevice> {
        Object {
            metadata: metadata(&format!("disk-{number}"), None),
            specification: BlockDeviceSpecification {
                node: NodeName::new(format!("node-{number}")).unwrap(),
                path: format!("/dev/disk/by-id/scsi-{number}"),
                size_bytes: 20 << 30,
                model: String::new(),
                serial: String::new(),
                is_rotational: false,
                erase: false,
            },
            status: BlockDeviceStatus {
                state: DeviceState::Claimed {
                    backend: ObjectName::new("pool").unwrap(),
                    disk: DiskId(uuid::Uuid::from_u128(number)),
                },
                last_heartbeat: Some(now() - heartbeat_age),
                extent_slots: 5000,
                used_extent_slots: 0,
                unreachable_peers: BTreeSet::new(),
                io: None,
                health: None,
                erased_at: None,
            },
        }
    }

    fn node(number: u128) -> Object<Node> {
        Object {
            metadata: metadata(&format!("node-{number}"), None),
            specification: NodeSpecification::default(),
            status: NodeStatus {
                storage_address: Some(std::net::Ipv4Addr::new(10, 20, 0, 10 + u8::try_from(number).unwrap())),
                ..NodeStatus::default()
            },
        }
    }

    fn observation(
        devices: Vec<Object<BlockDevice>>,
        placement: Option<Object<StoragePlacement>>,
    ) -> PlacementObservation {
        PlacementObservation {
            backend: Some(backend(&["disk-1", "disk-2", "disk-3"])),
            devices,
            nodes: (1..=3).map(node).collect(),
            placement,
            should_shard: false,
            now: now(),
        }
    }

    fn created(observation: &PlacementObservation) -> Object<StoragePlacement> {
        let Some(PlacementAction::Create { specification, .. }) =
            plan_placement(observation).into_iter().next()
        else {
            panic!("the placement must be created");
        };
        Object {
            metadata: metadata("pool", None),
            specification,
            status: amafu_domain::kinds::storage_placement::StoragePlacementStatus::default(),
        }
    }

    fn fresh() -> Duration {
        Duration::from_secs(1)
    }

    fn failing(mut device: Object<BlockDevice>) -> Object<BlockDevice> {
        device.status.health = Some(DiskHealth { passed: false, ..DiskHealth::default() });
        device
    }

    #[test]
    fn copies_leave_a_failing_disk_only_when_another_failure_domain_can_take_them() {
        let three = || vec![device(1, fresh()), device(2, fresh()), device(3, fresh())];
        let placement = created(&observation(three(), None));
        let failing_disk = DiskId(uuid::Uuid::from_u128(3));
        let mut without_spare = three();
        without_spare[2] = failing(device(3, fresh()));
        let observed = observation(without_spare, Some(placement.clone()));
        assert!(
            !plan_placement(&observed).iter().any(|action| matches!(action, PlacementAction::Update { .. }))
        );
        let mut with_spare = three();
        with_spare[2] = failing(device(3, fresh()));
        with_spare.push(device(4, fresh()));
        let observed = PlacementObservation {
            backend: Some(backend(&["disk-1", "disk-2", "disk-3", "disk-4"])),
            nodes: (1..=4).map(node).collect(),
            ..observation(with_spare, Some(placement))
        };
        let Some(PlacementAction::Update { specification, .. }) = plan_placement(&observed)
            .into_iter()
            .find(|action| matches!(action, PlacementAction::Update { .. }))
        else {
            panic!("the copies on the failing disk must start moving");
        };
        let replacement = DiskId(uuid::Uuid::from_u128(4));
        let moving = specification
            .groups
            .iter()
            .filter(|group| {
                group.role_of(failing_disk) == Some(MemberRole::Active)
                    && group.role_of(replacement) == Some(MemberRole::Recovering)
            })
            .count();
        assert!(moving > 0);
    }

    #[test]
    fn a_placement_moves_into_shards_once_sharding_is_enabled_and_stays_there() {
        let devices = || vec![device(1, fresh()), device(2, fresh()), device(3, fresh())];
        let placement = created(&observation(devices(), None));
        let enabled =
            PlacementObservation { should_shard: true, ..observation(devices(), Some(placement.clone())) };
        assert!(matches!(
            plan_placement(&enabled).as_slice(),
            [PlacementAction::Update { should_shard: true, .. }, ..]
        ));
        let mut sharded = placement;
        sharded.specification.shards = 2;
        let settled = PlacementObservation { should_shard: true, ..observation(devices(), Some(sharded)) };
        assert!(
            !plan_placement(&settled).iter().any(|action| matches!(action, PlacementAction::Update { .. }))
        );
    }

    #[test]
    fn a_heartbeat_from_a_node_whose_clock_runs_ahead_counts_as_fresh() {
        let placement =
            created(&observation(vec![device(1, fresh()), device(2, fresh()), device(3, fresh())], None));
        let mut ahead = device(3, fresh());
        ahead.status.last_heartbeat = Some(now() + Duration::from_millis(40));
        let observed = observation(vec![device(1, fresh()), device(2, fresh()), ahead], Some(placement));
        assert!(
            !plan_placement(&observed).iter().any(|action| matches!(action, PlacementAction::Update { .. }))
        );
    }

    fn reporting(number: u128, unreachable: &[u128]) -> Object<BlockDevice> {
        let mut device = device(number, fresh());
        device.status.unreachable_peers =
            unreachable.iter().map(|peer| DiskId(uuid::Uuid::from_u128(*peer))).collect();
        device
    }

    #[test]
    fn a_disk_the_others_cannot_reach_is_demoted_though_its_heartbeat_is_fresh() {
        let placement =
            created(&observation(vec![device(1, fresh()), device(2, fresh()), device(3, fresh())], None));
        let cut_off =
            observation(vec![reporting(1, &[3]), reporting(2, &[3]), reporting(3, &[1, 2])], Some(placement));
        let Some(PlacementAction::Update { specification, .. }) = plan_placement(&cut_off)
            .into_iter()
            .find(|action| matches!(action, PlacementAction::Update { .. }))
        else {
            panic!("the placement must change");
        };
        let reachable =
            |number: u128| specification.disks[&DiskId(uuid::Uuid::from_u128(number))].is_reachable;
        assert!(reachable(1) && reachable(2) && !reachable(3));
        let disk_3 = DiskId(uuid::Uuid::from_u128(3));
        assert!(
            specification.groups.iter().all(|group| group.role_of(disk_3) == Some(MemberRole::Recovering))
        );
    }

    fn answering_in(number: u128, slow_milliseconds: u64) -> Object<BlockDevice> {
        let mut device = device(number, fresh());
        device.status.io = Some(amafu_domain::kinds::block_device::DiskIo { slow_milliseconds, errors: 0 });
        device
    }

    #[test]
    fn a_disk_much_slower_than_its_peers_is_demoted_but_uniform_slowness_is_not() {
        let placement =
            created(&observation(vec![device(1, fresh()), device(2, fresh()), device(3, fresh())], None));
        let one_slow = observation(
            vec![answering_in(1, 8), answering_in(2, 12), answering_in(3, 900)],
            Some(placement.clone()),
        );
        let Some(PlacementAction::Update { specification, .. }) = plan_placement(&one_slow)
            .into_iter()
            .find(|action| matches!(action, PlacementAction::Update { .. }))
        else {
            panic!("the slow disk must be demoted");
        };
        assert!(!specification.disks[&DiskId(uuid::Uuid::from_u128(3))].is_reachable);
        let all_slow = observation(
            vec![answering_in(1, 700), answering_in(2, 800), answering_in(3, 900)],
            Some(placement),
        );
        assert!(
            !plan_placement(&all_slow).iter().any(|action| matches!(action, PlacementAction::Update { .. }))
        );
    }

    #[test]
    fn one_disk_alone_cannot_demote_the_others() {
        let placement =
            created(&observation(vec![device(1, fresh()), device(2, fresh()), device(3, fresh())], None));
        let lonely =
            observation(vec![reporting(1, &[]), reporting(2, &[]), reporting(3, &[1, 2])], Some(placement));
        assert!(
            !plan_placement(&lonely).iter().any(|action| matches!(action, PlacementAction::Update { .. }))
        );
    }

    #[test]
    fn the_placement_waits_for_three_failure_domains() {
        let two = observation(vec![device(1, fresh()), device(2, fresh())], None);
        assert_eq!(plan_placement(&two), Vec::new());
        let three = observation(vec![device(1, fresh()), device(2, fresh()), device(3, fresh())], None);
        let placement = created(&three);
        assert_eq!(placement.specification.groups.len(), 16);
        assert!(placement.specification.groups.iter().all(|group| group.health(3) == GroupHealth::Healthy));
        assert_eq!(
            placement.specification.disks.values().next().unwrap().address.unwrap().port(),
            DISK_SERVICE_PORT
        );
    }

    #[test]
    fn a_silent_disk_is_demoted_but_stays_wanted_through_the_grace_period() {
        let placement =
            created(&observation(vec![device(1, fresh()), device(2, fresh()), device(3, fresh())], None));
        let silent = observation(
            vec![device(1, fresh()), device(2, fresh()), device(3, Duration::from_secs(60))],
            Some(placement),
        );
        let Some(PlacementAction::Update { specification, .. }) = plan_placement(&silent).into_iter().next()
        else {
            panic!("the placement must change");
        };
        let disk_3 = DiskId(uuid::Uuid::from_u128(3));
        assert!(
            specification.groups.iter().all(|group| group.role_of(disk_3) == Some(MemberRole::Recovering))
        );
        assert!(specification.disks.contains_key(&disk_3));
        assert!(!specification.disks[&disk_3].is_reachable);
    }

    #[test]
    fn the_backend_reports_its_capacity_and_group_health() {
        let observed = observation(vec![device(1, fresh()), device(2, fresh()), device(3, fresh())], None);
        let report = plan_placement(&observed).into_iter().find_map(|action| match action {
            PlacementAction::ReportCapacity { status, .. } => Some(status),
            _ => None,
        });
        let status = report.unwrap();
        assert_eq!(status.raw_bytes, 3 * 5000 * EXTENT_BYTES);
        assert_eq!(status.usable_bytes, 5000 * EXTENT_BYTES);
        assert_eq!(status.healthy_groups, 16);
    }

    #[test]
    fn a_deleted_backend_takes_its_placement_with_it() {
        let placement =
            created(&observation(vec![device(1, fresh()), device(2, fresh()), device(3, fresh())], None));
        let gone = PlacementObservation { backend: None, ..observation(Vec::new(), Some(placement)) };
        assert_eq!(plan_placement(&gone), vec![PlacementAction::Remove]);
    }

    #[test]
    fn the_largest_placement_a_backend_may_ask_for_fits_in_store_objects() {
        let with_groups = |groups| {
            let mut largest =
                observation(vec![device(1, fresh()), device(2, fresh()), device(3, fresh())], None);
            if let Some(StorageProviderSpecification::Distributed { placement_groups, .. }) =
                largest.backend.as_mut().map(|backend| &mut backend.specification.provider)
            {
                *placement_groups = groups;
            }
            created(&largest)
        };
        let unsharded = with_groups(MOST_UNSHARDED_PLACEMENT_GROUPS);
        assert_eq!(unsharded.specification.groups.len(), MOST_UNSHARDED_PLACEMENT_GROUPS as usize);
        assert!(serde_json::to_vec(&unsharded).unwrap().len() < amafu_interfaces::MAX_OBJECT_BYTES);
        let largest = with_groups(MOST_PLACEMENT_GROUPS);
        let (index, shards) = largest.specification.split_into_shards(&largest.metadata.name);
        assert!(serde_json::to_vec(&index).unwrap().len() < amafu_interfaces::MAX_OBJECT_BYTES);
        for shard in shards {
            assert!(serde_json::to_vec(&shard).unwrap().len() < amafu_interfaces::MAX_OBJECT_BYTES);
        }
    }
}
