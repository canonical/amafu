use std::sync::Arc;
use std::time::Duration;

use amafu_domain::kinds::vm::{Vm, VmPhase};
use amafu_domain::kinds::volume::{
    SnapshotPhase, Volume, VolumeBase, VolumeSnapshot, VolumeSnapshotStatus, VolumeStatus,
};
use amafu_domain::{Change, Object, ObjectReference};
use amafu_interfaces::objects::{apply, get, list, remove, update_status};
use amafu_interfaces::{ActionError, Consistency, Store};
use amafu_reconciler::{Controller, KeyMapping, WatchedKind};

use crate::references::project_reference;

#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotObservation {
    pub snapshot: Option<Object<VolumeSnapshot>>,
    pub volume: Option<Object<Volume>>,
    pub user: Option<Object<Vm>>,
    pub clones: Vec<Object<Volume>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SnapshotAction {
    Take { volume: Box<Object<Volume>>, generation: u64 },
    Advance { volume: ObjectReference, generation: u64 },
    Report { observed_generation: u64, status: VolumeSnapshotStatus },
    Remove,
}

fn report(snapshot: &Object<VolumeSnapshot>, status: VolumeSnapshotStatus) -> Vec<SnapshotAction> {
    if snapshot.status == status && snapshot.is_status_current() {
        return Vec::new();
    }
    vec![SnapshotAction::Report { observed_generation: snapshot.metadata.generation, status }]
}

fn waiting(snapshot: &Object<VolumeSnapshot>, phase: SnapshotPhase, message: String) -> Vec<SnapshotAction> {
    report(snapshot, VolumeSnapshotStatus { phase, message: Some(message), ..snapshot.status.clone() })
}

fn is_written_by_a_running_device(observation: &SnapshotObservation, volume: &Object<Volume>) -> bool {
    volume.status.attached_to.is_some()
        && observation
            .user
            .as_ref()
            .is_some_and(|vm| matches!(vm.status.phase, VmPhase::Running | VmPhase::Starting))
}

#[must_use]
pub fn plan_snapshot(observation: &SnapshotObservation) -> Vec<SnapshotAction> {
    let Some(snapshot) = &observation.snapshot else {
        return Vec::new();
    };
    if snapshot.metadata.is_deleting {
        if let Some(clone) = observation.clones.first() {
            return waiting(
                snapshot,
                snapshot.status.phase,
                format!("volume {} was cloned from it; delete that volume first", clone.metadata.name),
            );
        }
        return vec![SnapshotAction::Remove];
    }
    let Some(volume) = &observation.volume else {
        return waiting(
            snapshot,
            SnapshotPhase::Failed,
            format!("volume {} does not exist", snapshot.specification.volume),
        );
    };
    let Some(provisioned) = &volume.status.provisioned else {
        return waiting(
            snapshot,
            SnapshotPhase::Pending,
            format!("volume {} is not provisioned yet", volume.metadata.name),
        );
    };
    let Some(base) = &snapshot.status.base else {
        return vec![SnapshotAction::Take {
            volume: Box::new(volume.clone()),
            generation: provisioned.generation + 1,
        }];
    };
    if provisioned.generation < base.generation {
        return vec![SnapshotAction::Advance { volume: volume.reference(), generation: base.generation }];
    }
    if snapshot.status.phase != SnapshotPhase::Pending {
        return Vec::new();
    }
    if is_written_by_a_running_device(observation, volume) && provisioned.device_generation < base.generation
    {
        return waiting(
            snapshot,
            SnapshotPhase::Pending,
            String::from("waiting for the volume's writes in flight to finish"),
        );
    }
    report(
        snapshot,
        VolumeSnapshotStatus { phase: SnapshotPhase::Ready, message: None, ..snapshot.status.clone() },
    )
}

pub struct VolumeSnapshotController {
    store: Arc<dyn Store>,
}

impl VolumeSnapshotController {
    #[must_use]
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self { store }
    }

    async fn take(
        &self,
        key: &ObjectReference,
        volume: &Object<Volume>,
        generation: u64,
    ) -> Result<(), ActionError> {
        let store = self.store.as_ref();
        let provisioned = volume
            .status
            .provisioned
            .clone()
            .ok_or_else(|| ActionError::retryable("the volume is not provisioned"))?;
        let status = VolumeSnapshotStatus {
            phase: SnapshotPhase::Pending,
            base: Some(VolumeBase { identifier: provisioned.identifier.clone(), generation }),
            chain: provisioned.bases.clone(),
            size_bytes: provisioned.size_bytes,
            wrapped_key: provisioned.wrapped_key.clone(),
            message: None,
        };
        let snapshot = get::<VolumeSnapshot>(store, key, Consistency::Linearizable)
            .await?
            .ok_or_else(|| ActionError::retryable("the snapshot is gone"))?;
        if snapshot.status.base.is_some() {
            return Ok(());
        }
        apply::<VolumeSnapshot>(
            store,
            key,
            Change::UpdateStatus { observed_generation: snapshot.metadata.generation, status },
        )
        .await?;
        tracing::info!(snapshot = %key.name, generation, "took a snapshot");
        Ok(())
    }

    async fn advance(&self, volume: &ObjectReference, generation: u64) -> Result<(), ActionError> {
        update_status::<Volume>(self.store.as_ref(), volume, |current| {
            let provisioned = current.status.provisioned.as_ref()?;
            (provisioned.generation < generation).then(|| {
                let mut provisioned = provisioned.clone();
                provisioned.generation = generation;
                VolumeStatus { provisioned: Some(provisioned), ..current.status.clone() }
            })
        })
        .await?;
        Ok(())
    }
}

impl Controller for VolumeSnapshotController {
    type Key = ObjectReference;
    type Observation = SnapshotObservation;
    type Action = SnapshotAction;

    const NAME: &'static str = "volume-snapshot";
    const WATCHES: &'static [WatchedKind<ObjectReference>] = &[
        WatchedKind {
            kind: "VolumeSnapshot",
            mapping: KeyMapping::ObjectKey(|reference| Some(reference.clone())),
        },
        WatchedKind { kind: "Volume", mapping: KeyMapping::EveryKey },
        WatchedKind { kind: "Vm", mapping: KeyMapping::EveryKey },
    ];

    async fn discover_keys(&self) -> Result<Vec<ObjectReference>, ActionError> {
        let snapshots = list::<VolumeSnapshot>(self.store.as_ref(), None, Consistency::Linearizable).await?;
        Ok(snapshots.iter().map(Object::reference).collect())
    }

    async fn observe(&self, key: &ObjectReference) -> Result<SnapshotObservation, ActionError> {
        let store = self.store.as_ref();
        let Some(snapshot) = get::<VolumeSnapshot>(store, key, Consistency::Linearizable).await? else {
            return Ok(SnapshotObservation { snapshot: None, volume: None, user: None, clones: Vec::new() });
        };
        let volume = get::<Volume>(
            store,
            &project_reference::<Volume>(&snapshot, &snapshot.specification.volume),
            Consistency::Linearizable,
        )
        .await?;
        let user = match volume.as_ref().and_then(|volume| volume.status.attached_to.clone()) {
            Some(vm) => {
                get::<Vm>(store, &project_reference::<Vm>(&snapshot, &vm), Consistency::Linearizable).await?
            }
            None => None,
        };
        let clones = list::<Volume>(store, snapshot.metadata.project.as_ref(), Consistency::Linearizable)
            .await?
            .into_iter()
            .filter(|volume| volume.specification.source_snapshot.as_ref() == Some(&snapshot.metadata.name))
            .collect();
        Ok(SnapshotObservation { snapshot: Some(snapshot), volume, user, clones })
    }

    fn plan(&self, observation: &SnapshotObservation) -> Vec<SnapshotAction> {
        plan_snapshot(observation)
    }

    async fn apply(&self, key: &ObjectReference, action: SnapshotAction) -> Result<(), ActionError> {
        let store = self.store.as_ref();
        match action {
            SnapshotAction::Take { volume, generation } => self.take(key, &volume, generation).await?,
            SnapshotAction::Advance { volume, generation } => self.advance(&volume, generation).await?,
            SnapshotAction::Report { observed_generation, status } => {
                apply::<VolumeSnapshot>(store, key, Change::UpdateStatus { observed_generation, status })
                    .await?;
            }
            SnapshotAction::Remove => remove::<VolumeSnapshot>(store, key).await?,
        }
        Ok(())
    }

    fn revisit_after(&self, observation: &SnapshotObservation) -> Option<Duration> {
        observation
            .snapshot
            .as_ref()
            .filter(|snapshot| snapshot.status.phase == SnapshotPhase::Pending)
            .map(|_| Duration::from_secs(2))
    }
}

#[cfg(test)]
mod tests {
    use amafu_domain::kinds::vm::{VmSpecification, VmStatus};
    use amafu_domain::kinds::volume::{
        ProvisionedVolume, VolumePhase, VolumeSnapshotSpecification, VolumeSpecification,
    };
    use amafu_domain::{NodeName, ObjectName};

    use super::*;
    use crate::testing::metadata;

    fn name(text: &str) -> ObjectName {
        ObjectName::new(text).unwrap()
    }

    fn volume(generation: u64, device_generation: u64, attached: bool) -> Object<Volume> {
        Object {
            metadata: metadata("data", Some("project-a")),
            specification: VolumeSpecification {
                size_gibibytes: 1,
                backend: name("pool"),
                source_image: None,
                qos: None,
                encrypted: false,
                source_snapshot: None,
            },
            status: VolumeStatus {
                phase: VolumePhase::Attached,
                provisioned: Some(ProvisionedVolume {
                    identifier: String::from("00000000-0000-0000-0000-000000000007"),
                    size_bytes: 1 << 30,
                    wrapped_key: None,
                    node: None,
                    generation,
                    device_generation,
                    bases: Vec::new(),
                }),
                attached_to: attached.then(|| name("web")),
                message: None,
            },
        }
    }

    fn snapshot(base: Option<u64>) -> Object<VolumeSnapshot> {
        Object {
            metadata: metadata("nightly", Some("project-a")),
            specification: VolumeSnapshotSpecification { volume: name("data") },
            status: VolumeSnapshotStatus {
                phase: SnapshotPhase::Pending,
                base: base.map(|generation| VolumeBase {
                    identifier: String::from("00000000-0000-0000-0000-000000000007"),
                    generation,
                }),
                ..VolumeSnapshotStatus::default()
            },
        }
    }

    fn running_vm() -> Object<Vm> {
        Object {
            metadata: metadata("web", Some("project-a")),
            specification: VmSpecification::small(),
            status: VmStatus {
                phase: VmPhase::Running,
                node: Some(NodeName::new("node-1").unwrap()),
                ..VmStatus::default()
            },
        }
    }

    fn observed(
        snapshot: Object<VolumeSnapshot>,
        volume: Object<Volume>,
        user: Option<Object<Vm>>,
    ) -> SnapshotObservation {
        SnapshotObservation { snapshot: Some(snapshot), volume: Some(volume), user, clones: Vec::new() }
    }

    #[test]
    fn a_new_snapshot_takes_the_next_generation_of_its_volume() {
        let actions = plan_snapshot(&observed(snapshot(None), volume(2, 2, false), None));
        assert!(matches!(actions.as_slice(), [SnapshotAction::Take { generation: 3, .. }]));
    }

    #[test]
    fn a_recorded_snapshot_advances_its_volume_before_anything_else() {
        let actions = plan_snapshot(&observed(snapshot(Some(3)), volume(2, 2, false), None));
        assert!(matches!(actions.as_slice(), [SnapshotAction::Advance { generation: 3, .. }]));
    }

    #[test]
    fn a_snapshot_of_a_volume_in_use_waits_until_its_device_has_moved_on() {
        let waiting = plan_snapshot(&observed(snapshot(Some(3)), volume(3, 2, true), Some(running_vm())));
        assert!(matches!(
            waiting.as_slice(),
            [SnapshotAction::Report { status, .. }] if status.phase == SnapshotPhase::Pending
        ));
        let moved = plan_snapshot(&observed(snapshot(Some(3)), volume(3, 3, true), Some(running_vm())));
        assert!(
            matches!(moved.as_slice(), [SnapshotAction::Report { status, .. }] if status.phase == SnapshotPhase::Ready)
        );
        let idle = plan_snapshot(&observed(snapshot(Some(3)), volume(3, 0, false), None));
        assert!(
            matches!(idle.as_slice(), [SnapshotAction::Report { status, .. }] if status.phase == SnapshotPhase::Ready)
        );
    }

    #[test]
    fn a_snapshot_with_clones_is_kept_until_they_are_gone() {
        let mut deleting = snapshot(Some(3));
        deleting.metadata.is_deleting = true;
        let mut with_clone = observed(deleting.clone(), volume(3, 3, false), None);
        with_clone.clones = vec![volume(0, 0, false)];
        assert!(matches!(plan_snapshot(&with_clone).as_slice(), [SnapshotAction::Report { .. }]));
        let without = observed(deleting, volume(3, 3, false), None);
        assert_eq!(plan_snapshot(&without), vec![SnapshotAction::Remove]);
    }
}
