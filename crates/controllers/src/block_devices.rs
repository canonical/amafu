use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use amafu_domain::features::Feature;
use amafu_domain::kinds::block_device::{
    BlockDevice, BlockDeviceSpecification, BlockDeviceStatus, DeviceState, DiskHealth, DiskId,
    block_device_name,
};
use amafu_domain::kinds::cluster_version::{ClusterVersion, cluster_version_name};
use amafu_domain::kinds::storage_backend::{StorageBackend, StorageProviderSpecification};
use amafu_domain::kinds::storage_placement::StoragePlacement;
use amafu_domain::{Change, NodeName, Object, ObjectId, ObjectName, ObjectReference};
use amafu_interfaces::objects::{apply, get, list, remove};
use amafu_interfaces::{ActionError, Clock, Consistency, DiskAvailability, LocalDisks, ProbedDisk, Store};
use amafu_reconciler::{Controller, KeyMapping, WatchedKind};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    pub backend: ObjectName,
    pub backend_id: ObjectId,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlockDeviceObservation {
    pub node: NodeName,
    pub probed: Vec<ProbedDisk>,
    pub devices: Vec<Object<BlockDevice>>,
    pub wanted_by: BTreeMap<ObjectName, Owner>,
    pub backends: BTreeMap<ObjectName, ObjectId>,
    pub placed: BTreeSet<DiskId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockDeviceAction {
    Register { name: ObjectName, specification: BlockDeviceSpecification },
    Update { name: ObjectName, generation: u64, specification: BlockDeviceSpecification },
    Report { name: ObjectName, observed_generation: u64, status: BlockDeviceStatus },
    Claim { name: ObjectName, path: String, owner: Owner },
    Release { name: ObjectName, path: String },
    Erase { name: ObjectName, path: String, generation: u64, specification: BlockDeviceSpecification },
    Remove { name: ObjectName },
}

fn specification_of(node: &NodeName, disk: &ProbedDisk) -> BlockDeviceSpecification {
    BlockDeviceSpecification {
        node: node.clone(),
        path: disk.stable_path.clone(),
        size_bytes: disk.size_bytes,
        model: disk.model.clone(),
        serial: disk.serial.clone(),
        is_rotational: disk.is_rotational,
        erase: false,
    }
}

enum Wanted {
    State(DeviceState),
    Claim(Owner),
    Release,
}

fn wanted(observation: &BlockDeviceObservation, name: &ObjectName, disk: &ProbedDisk) -> Wanted {
    match &disk.availability {
        DiskAvailability::Claimed { backend, backend_id, disk } => {
            let backend_exists = observation.backends.get(backend) == Some(backend_id);
            let still_listed = observation.wanted_by.get(name).is_some_and(|owner| owner.backend == *backend);
            if backend_exists && (still_listed || observation.placed.contains(disk)) {
                Wanted::State(DeviceState::Claimed { backend: backend.clone(), disk: *disk })
            } else {
                Wanted::Release
            }
        }
        DiskAvailability::Available => match observation.wanted_by.get(name) {
            Some(owner) => Wanted::Claim(owner.clone()),
            None => Wanted::State(DeviceState::Available),
        },
        DiskAvailability::Unavailable { reason } => {
            Wanted::State(DeviceState::Unavailable { reason: reason.clone() })
        }
    }
}

fn report_if_changed(
    device: &Object<BlockDevice>,
    state: DeviceState,
    health: Option<DiskHealth>,
    actions: &mut Vec<BlockDeviceAction>,
) {
    if device.status.state != state || device.status.health != health {
        actions.push(BlockDeviceAction::Report {
            name: device.metadata.name.clone(),
            observed_generation: device.metadata.generation,
            status: BlockDeviceStatus { state, health, ..device.status.clone() },
        });
    }
}

#[must_use]
pub fn plan_block_devices(observation: &BlockDeviceObservation) -> Vec<BlockDeviceAction> {
    let mut actions = Vec::new();
    let mut seen = BTreeSet::new();
    for disk in &observation.probed {
        let name = block_device_name(&observation.node, &disk.stable_path);
        seen.insert(name.clone());
        let probed = specification_of(&observation.node, disk);
        let Some(device) = observation.devices.iter().find(|device| device.metadata.name == name) else {
            actions.push(BlockDeviceAction::Register { name, specification: probed });
            continue;
        };
        let specification = BlockDeviceSpecification { erase: device.specification.erase, ..probed };
        if device.specification.erase && device.status.state == DeviceState::Available {
            actions.push(BlockDeviceAction::Erase {
                name,
                path: disk.stable_path.clone(),
                generation: device.metadata.generation,
                specification: BlockDeviceSpecification { erase: false, ..specification },
            });
            continue;
        }
        if device.specification != specification {
            actions.push(BlockDeviceAction::Update {
                name: name.clone(),
                generation: device.metadata.generation,
                specification,
            });
        }
        match wanted(observation, &name, disk) {
            Wanted::State(state) => report_if_changed(device, state, disk.health, &mut actions),
            Wanted::Claim(owner) => {
                actions.push(BlockDeviceAction::Claim { name, path: disk.stable_path.clone(), owner });
            }
            Wanted::Release => {
                actions.push(BlockDeviceAction::Release { name, path: disk.stable_path.clone() });
            }
        }
    }
    for device in observation.devices.iter().filter(|device| !seen.contains(&device.metadata.name)) {
        if device.status.claimed_disk().is_some() {
            let state = DeviceState::Failed { reason: String::from("the device is no longer attached") };
            report_if_changed(device, state, device.status.health, &mut actions);
        } else if !matches!(device.status.state, DeviceState::Failed { .. }) {
            actions.push(BlockDeviceAction::Remove { name: device.metadata.name.clone() });
        }
    }
    actions
}

pub struct BlockDeviceController {
    node: NodeName,
    store: Arc<dyn Store>,
    disks: Arc<dyn LocalDisks>,
    clock: Arc<dyn Clock>,
}

impl BlockDeviceController {
    #[must_use]
    pub fn new(
        node: NodeName,
        store: Arc<dyn Store>,
        disks: Arc<dyn LocalDisks>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self { node, store, disks, clock }
    }

    fn reference(name: &ObjectName) -> ObjectReference {
        ObjectReference::of::<BlockDevice>(None, name.clone())
    }

    async fn is_enabled(&self) -> Result<bool, ActionError> {
        let reference = ObjectReference::of::<ClusterVersion>(None, cluster_version_name());
        let version =
            get::<ClusterVersion>(self.store.as_ref(), &reference, Consistency::Linearizable).await?;
        Ok(version.is_some_and(|version| Feature::DistributedStorage.is_enabled(&version.specification)))
    }

    async fn report(
        &self,
        name: &ObjectName,
        change: impl FnOnce(&mut BlockDeviceStatus),
    ) -> Result<(), ActionError> {
        let reference = Self::reference(name);
        let Some(device) =
            get::<BlockDevice>(self.store.as_ref(), &reference, Consistency::Linearizable).await?
        else {
            return Ok(());
        };
        let mut status = device.status.clone();
        change(&mut status);
        let observed_generation = device.metadata.generation;
        apply::<BlockDevice>(
            self.store.as_ref(),
            &reference,
            Change::UpdateStatus { observed_generation, status },
        )
        .await?;
        Ok(())
    }
}

impl Controller for BlockDeviceController {
    type Key = ();
    type Observation = BlockDeviceObservation;
    type Action = BlockDeviceAction;

    const NAME: &'static str = "block-devices";
    const WATCHES: &'static [WatchedKind<()>] = &[
        WatchedKind { kind: "BlockDevice", mapping: KeyMapping::EveryKey },
        WatchedKind { kind: "StorageBackend", mapping: KeyMapping::EveryKey },
        WatchedKind { kind: "StoragePlacement", mapping: KeyMapping::EveryKey },
    ];

    async fn discover_keys(&self) -> Result<Vec<()>, ActionError> {
        Ok(if self.is_enabled().await? { vec![()] } else { Vec::new() })
    }

    async fn observe(&self, _key: &()) -> Result<BlockDeviceObservation, ActionError> {
        let store = self.store.as_ref();
        let devices = list::<BlockDevice>(store, None, Consistency::Linearizable)
            .await?
            .into_iter()
            .filter(|device| device.specification.node == self.node)
            .collect();
        let backends: Vec<Object<StorageBackend>> =
            list::<StorageBackend>(store, None, Consistency::Linearizable)
                .await?
                .into_iter()
                .filter(|backend| !backend.metadata.is_deleting)
                .filter(|backend| {
                    matches!(backend.specification.provider, StorageProviderSpecification::Distributed { .. })
                })
                .collect();
        let mut wanted_by = BTreeMap::new();
        for backend in &backends {
            for device in backend.specification.provider.distributed_devices() {
                let owner = Owner { backend: backend.metadata.name.clone(), backend_id: backend.metadata.id };
                wanted_by.insert(device.clone(), owner);
            }
        }
        let placed = list::<StoragePlacement>(store, None, Consistency::Linearizable)
            .await?
            .iter()
            .flat_map(|placement| placement.specification.disks.keys().copied().collect::<Vec<_>>())
            .collect();
        Ok(BlockDeviceObservation {
            node: self.node.clone(),
            probed: self.disks.probe().await?,
            devices,
            wanted_by,
            backends: backends
                .iter()
                .map(|backend| (backend.metadata.name.clone(), backend.metadata.id))
                .collect(),
            placed,
        })
    }

    fn plan(&self, observation: &BlockDeviceObservation) -> Vec<BlockDeviceAction> {
        plan_block_devices(observation)
    }

    async fn apply(&self, _key: &(), action: BlockDeviceAction) -> Result<(), ActionError> {
        let store = self.store.as_ref();
        match action {
            BlockDeviceAction::Register { name, specification } => {
                let change = Change::Create {
                    id: ObjectId::from_uuid(uuid::Uuid::new_v4()),
                    name: name.clone(),
                    project: None,
                    labels: BTreeMap::new(),
                    specification,
                };
                apply::<BlockDevice>(store, &Self::reference(&name), change).await?;
            }
            BlockDeviceAction::Update { name, generation, specification } => {
                let change =
                    Change::UpdateSpecification { expected_generation: Some(generation), specification };
                apply::<BlockDevice>(store, &Self::reference(&name), change).await?;
            }
            BlockDeviceAction::Report { name, observed_generation, status } => {
                let change = Change::UpdateStatus { observed_generation, status };
                apply::<BlockDevice>(store, &Self::reference(&name), change).await?;
            }
            BlockDeviceAction::Claim { name, path, owner } => {
                let disk = self.disks.claim(&path, &owner.backend, owner.backend_id).await?;
                tracing::info!(device = %name, backend = %owner.backend, %disk, "claimed a disk for distributed storage");
                self.report(&name, |status| {
                    status.state = DeviceState::Claimed { backend: owner.backend, disk }
                })
                .await?;
            }
            BlockDeviceAction::Release { name, path } => {
                self.disks.release(&path).await?;
                tracing::info!(device = %name, "released a disk from distributed storage");
                self.report(&name, |status| *status = BlockDeviceStatus::default()).await?;
            }
            BlockDeviceAction::Remove { name } => {
                remove::<BlockDevice>(store, &Self::reference(&name)).await?;
            }
            BlockDeviceAction::Erase { name, path, generation, specification } => {
                tracing::info!(device = %name, "erasing a disk");
                self.disks.erase(&path).await?;
                let change =
                    Change::UpdateSpecification { expected_generation: Some(generation), specification };
                apply::<BlockDevice>(store, &Self::reference(&name), change).await?;
                let erased_at = self.clock.now();
                self.report(&name, |status| status.erased_at = Some(erased_at)).await?;
                tracing::info!(device = %name, "the disk is erased");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::metadata;

    fn node() -> NodeName {
        NodeName::new("node-1").unwrap()
    }

    fn probed(path: &str, availability: DiskAvailability) -> ProbedDisk {
        ProbedDisk {
            stable_path: format!("/dev/disk/by-id/{path}"),
            size_bytes: 20 << 30,
            model: String::from("QEMU HARDDISK"),
            serial: String::new(),
            is_rotational: false,
            availability,
            health: None,
        }
    }

    fn registered(disk: &ProbedDisk, state: DeviceState) -> Object<BlockDevice> {
        let name = block_device_name(&node(), &disk.stable_path);
        Object {
            metadata: metadata(name.as_str(), None),
            specification: specification_of(&node(), disk),
            status: BlockDeviceStatus { state, ..BlockDeviceStatus::default() },
        }
    }

    fn observation(probed: Vec<ProbedDisk>, devices: Vec<Object<BlockDevice>>) -> BlockDeviceObservation {
        BlockDeviceObservation {
            node: node(),
            probed,
            devices,
            wanted_by: BTreeMap::new(),
            backends: BTreeMap::new(),
            placed: BTreeSet::new(),
        }
    }

    fn pool() -> Owner {
        Owner {
            backend: ObjectName::new("pool").unwrap(),
            backend_id: ObjectId::from_uuid(uuid::Uuid::from_u128(7)),
        }
    }

    #[test]
    fn a_new_disk_is_registered_with_what_the_node_knows_about_it() {
        let disk = probed("scsi-a", DiskAvailability::Available);
        let actions = plan_block_devices(&observation(vec![disk.clone()], Vec::new()));
        assert!(
            matches!(&actions[..], [BlockDeviceAction::Register { specification, .. }] if specification.size_bytes == 20 << 30)
        );
    }

    #[test]
    fn a_disk_a_backend_lists_is_claimed_and_one_with_data_explains_why_not() {
        let blank = probed("scsi-a", DiskAvailability::Available);
        let used = probed(
            "scsi-b",
            DiskAvailability::Unavailable { reason: String::from("it holds a XFS filesystem") },
        );
        let mut observed = observation(
            vec![blank.clone(), used.clone()],
            vec![registered(&blank, DeviceState::Available), registered(&used, DeviceState::Available)],
        );
        observed.wanted_by.insert(block_device_name(&node(), &blank.stable_path), pool());
        observed.wanted_by.insert(block_device_name(&node(), &used.stable_path), pool());
        let actions = plan_block_devices(&observed);
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, BlockDeviceAction::Claim { owner, .. } if *owner == pool()))
        );
        assert!(actions.iter().any(|action| matches!(
            action,
            BlockDeviceAction::Report { status, .. } if matches!(&status.state, DeviceState::Unavailable { reason } if reason.contains("XFS"))
        )));
        assert_eq!(actions.len(), 2);
    }

    #[test]
    fn a_disk_stays_claimed_while_its_data_is_placed_and_is_released_once_it_is_not() {
        let owner = pool();
        let disk_id = DiskId(uuid::Uuid::from_u128(3));
        let claimed = probed(
            "scsi-a",
            DiskAvailability::Claimed {
                backend: owner.backend.clone(),
                backend_id: owner.backend_id,
                disk: disk_id,
            },
        );
        let state = DeviceState::Claimed { backend: owner.backend.clone(), disk: disk_id };
        let mut observed = observation(vec![claimed.clone()], vec![registered(&claimed, state)]);
        observed.backends.insert(owner.backend.clone(), owner.backend_id);
        observed.placed.insert(disk_id);
        assert_eq!(plan_block_devices(&observed), Vec::new());
        observed.placed.clear();
        assert!(matches!(&plan_block_devices(&observed)[..], [BlockDeviceAction::Release { .. }]));
    }

    #[test]
    fn a_claimed_disk_that_disappears_is_failed_and_an_unclaimed_one_is_forgotten() {
        let owner = pool();
        let gone = probed("scsi-a", DiskAvailability::Available);
        let spare = probed("scsi-b", DiskAvailability::Available);
        let claimed = DeviceState::Claimed { backend: owner.backend, disk: DiskId(uuid::Uuid::from_u128(4)) };
        let actions = plan_block_devices(&observation(
            Vec::new(),
            vec![registered(&gone, claimed), registered(&spare, DeviceState::Available)],
        ));
        assert!(actions.iter().any(|action| matches!(
            action,
            BlockDeviceAction::Report { status, .. } if matches!(status.state, DeviceState::Failed { .. })
        )));
        assert!(actions.iter().any(|action| matches!(action, BlockDeviceAction::Remove { .. })));
    }
}
