use std::collections::BTreeSet;

use amafu_domain::durability::Durability;
use amafu_domain::features::Feature;
use amafu_domain::kinds::block_device::{BlockDevice, BlockDeviceSpecification, DeviceClass, DeviceState};
use amafu_domain::kinds::node::Node;
use amafu_domain::kinds::storage_backend::{
    MOST_UNSHARDED_PLACEMENT_GROUPS, StorageBackend, StorageBackendSpecification,
    StorageProviderSpecification,
};
use amafu_domain::kinds::storage_placement::{StoragePlacement, StoragePlacementShard};
use amafu_domain::kinds::volume::{
    SnapshotPhase, Volume, VolumeSnapshot, VolumeSnapshotSpecification, VolumeSpecification,
};
use amafu_domain::{ObjectName, ObjectReference, Resource};
use amafu_interfaces::objects::{get, list};
use amafu_interfaces::{Consistency, Store};
use serde_json::Value;

use crate::store_admission::Refusal;

pub async fn refuse_cluster_managed(
    store: &dyn Store,
    reference: &ObjectReference,
    specification: &Value,
) -> Result<(), Refusal> {
    let kind = reference.kind.as_str();
    let owned = || Refusal::Owned(format!("{kind} objects are managed by the cluster, not by people"));
    if kind == StoragePlacement::KIND || kind == StoragePlacementShard::KIND {
        return Err(owned());
    }
    if kind != BlockDevice::KIND {
        return Ok(());
    }
    let Some(current) = get::<BlockDevice>(store, reference, Consistency::Linearizable).await? else {
        return Err(owned());
    };
    let Ok(wanted) = serde_json::from_value::<BlockDeviceSpecification>(specification.clone()) else {
        return Err(owned());
    };
    let asks_for_erase =
        wanted.erase && wanted == BlockDeviceSpecification { erase: true, ..current.specification };
    if !asks_for_erase {
        return Err(Refusal::Owned(String::from(
            "block devices are managed by the cluster; people may only ask for one to be erased",
        )));
    }
    if current.status.state != DeviceState::Available {
        return Err(Refusal::Unready(format!(
            "{} cannot be erased while it is {:?}; remove it from its backend first",
            reference.name, current.status.state
        )));
    }
    Ok(())
}

pub async fn check_volume_source(
    store: &dyn Store,
    reference: &ObjectReference,
    specification: &Value,
) -> Result<(), Refusal> {
    if reference.kind != Volume::KIND {
        return Ok(());
    }
    let Ok(volume) = serde_json::from_value::<VolumeSpecification>(specification.clone()) else {
        return Ok(());
    };
    let Some(image) = &volume.source_image else {
        return Ok(());
    };
    let backend = ObjectReference::of::<StorageBackend>(None, volume.backend.clone());
    let is_distributed =
        get::<StorageBackend>(store, &backend, Consistency::Linearizable).await?.is_some_and(|backend| {
            matches!(backend.specification.provider, StorageProviderSpecification::Distributed { .. })
        });
    if is_distributed {
        return Err(Refusal::Unready(format!(
            "{} is a distributed backend, and its volumes start empty: image {image} cannot be copied into them yet; \
             put root disks on another backend",
            volume.backend
        )));
    }
    Ok(())
}

pub fn check_placement_groups(
    reference: &ObjectReference,
    specification: &Value,
    is_sharding_enabled: bool,
) -> Result<(), Refusal> {
    if reference.kind != StorageBackend::KIND || is_sharding_enabled {
        return Ok(());
    }
    let Ok(backend) = serde_json::from_value::<StorageBackendSpecification>(specification.clone()) else {
        return Ok(());
    };
    match backend.provider {
        StorageProviderSpecification::Distributed { placement_groups, .. }
            if placement_groups > MOST_UNSHARDED_PLACEMENT_GROUPS =>
        {
            Err(Refusal::Unready(format!(
                "more than {MOST_UNSHARDED_PLACEMENT_GROUPS} placement groups need feature level {}; finalize an upgrade to it first",
                Feature::ShardedPlacement.introduced_in()
            )))
        }
        _ => Ok(()),
    }
}

pub async fn check_volume_encryption(
    store: &dyn Store,
    reference: &ObjectReference,
    specification: &Value,
) -> Result<(), Refusal> {
    if reference.kind != Volume::KIND {
        return Ok(());
    }
    let Ok(volume) = serde_json::from_value::<VolumeSpecification>(specification.clone()) else {
        return Ok(());
    };
    if !volume.encrypted {
        return Ok(());
    }
    let backend = ObjectReference::of::<StorageBackend>(None, volume.backend.clone());
    let can_encrypt =
        get::<StorageBackend>(store, &backend, Consistency::Linearizable).await?.is_some_and(|backend| {
            matches!(backend.specification.provider, StorageProviderSpecification::Distributed { .. })
        });
    if can_encrypt {
        return Ok(());
    }
    Err(Refusal::Unready(format!(
        "volumes on {} cannot be encrypted; only volumes on distributed backends can",
        volume.backend
    )))
}

pub async fn check_snapshot(
    store: &dyn Store,
    reference: &ObjectReference,
    specification: &Value,
    is_enabled: bool,
) -> Result<(), Refusal> {
    if reference.kind != VolumeSnapshot::KIND {
        return Ok(());
    }
    if !is_enabled {
        return Err(Refusal::Unready(format!(
            "snapshots need feature level {}; finalize an upgrade to it first",
            Feature::VolumeSnapshots.introduced_in()
        )));
    }
    let Ok(snapshot) = serde_json::from_value::<VolumeSnapshotSpecification>(specification.clone()) else {
        return Ok(());
    };
    let volume = ObjectReference::of::<Volume>(reference.project.clone(), snapshot.volume.clone());
    let Some(volume) = get::<Volume>(store, &volume, Consistency::Linearizable).await? else {
        return Err(Refusal::Unready(format!("there is no volume named {}", snapshot.volume)));
    };
    if !is_distributed(store, &volume.specification.backend).await? {
        return Err(Refusal::Unready(format!(
            "volumes on {} cannot be snapshotted; only volumes on distributed backends can",
            volume.specification.backend
        )));
    }
    Ok(())
}

async fn is_distributed(store: &dyn Store, backend: &ObjectName) -> Result<bool, Refusal> {
    let reference = ObjectReference::of::<StorageBackend>(None, backend.clone());
    Ok(get::<StorageBackend>(store, &reference, Consistency::Linearizable).await?.is_some_and(|backend| {
        matches!(backend.specification.provider, StorageProviderSpecification::Distributed { .. })
    }))
}

pub async fn check_clone(
    store: &dyn Store,
    reference: &ObjectReference,
    specification: &Value,
) -> Result<(), Refusal> {
    if reference.kind != Volume::KIND {
        return Ok(());
    }
    let Ok(clone) = serde_json::from_value::<VolumeSpecification>(specification.clone()) else {
        return Ok(());
    };
    let Some(name) = &clone.source_snapshot else {
        return Ok(());
    };
    if get::<Volume>(store, reference, Consistency::Linearizable).await?.is_some() {
        return Ok(());
    }
    let snapshot = ObjectReference::of::<VolumeSnapshot>(reference.project.clone(), name.clone());
    let Some(snapshot) = get::<VolumeSnapshot>(store, &snapshot, Consistency::Linearizable).await? else {
        return Err(Refusal::Unready(format!("there is no snapshot named {name}")));
    };
    if snapshot.status.phase != SnapshotPhase::Ready {
        return Err(Refusal::Unready(format!("snapshot {name} is not ready yet")));
    }
    let source =
        ObjectReference::of::<Volume>(reference.project.clone(), snapshot.specification.volume.clone());
    let source_backend = get::<Volume>(store, &source, Consistency::Linearizable)
        .await?
        .map(|volume| volume.specification.backend);
    if source_backend.as_ref() != Some(&clone.backend) {
        return Err(Refusal::Unready(format!(
            "a clone of {name} must live on the same backend as its source volume"
        )));
    }
    if clone.size_bytes() < snapshot.status.size_bytes {
        return Err(Refusal::Unready(format!("a clone of {name} must be at least as large as the snapshot")));
    }
    if clone.encrypted && snapshot.status.wrapped_key.is_none() {
        return Err(Refusal::Unready(String::from(
            "a clone is encrypted exactly when its source is; this source is not encrypted",
        )));
    }
    Ok(())
}

pub async fn snapshot_holders(
    store: &dyn Store,
    reference: &ObjectReference,
) -> Result<Vec<String>, Refusal> {
    let holders = match reference.kind.as_str() {
        kind if kind == Volume::KIND => {
            list::<VolumeSnapshot>(store, reference.project.as_ref(), Consistency::Linearizable)
                .await?
                .into_iter()
                .filter(|snapshot| snapshot.specification.volume == reference.name)
                .map(|snapshot| format!("snapshot {}", snapshot.metadata.name))
                .collect()
        }
        kind if kind == VolumeSnapshot::KIND => {
            list::<Volume>(store, reference.project.as_ref(), Consistency::Linearizable)
                .await?
                .into_iter()
                .filter(|volume| volume.specification.source_snapshot.as_ref() == Some(&reference.name))
                .map(|volume| format!("clone {}", volume.metadata.name))
                .collect()
        }
        _ => Vec::new(),
    };
    Ok(holders)
}

pub async fn check_volume_growth(
    store: &dyn Store,
    reference: &ObjectReference,
    specification: &Value,
) -> Result<(), Refusal> {
    if reference.kind != Volume::KIND {
        return Ok(());
    }
    let Ok(wanted) = serde_json::from_value::<VolumeSpecification>(specification.clone()) else {
        return Ok(());
    };
    let Some(current) = get::<Volume>(store, reference, Consistency::Linearizable).await? else {
        return Ok(());
    };
    if wanted.size_gibibytes <= current.specification.size_gibibytes {
        return Ok(());
    }
    let backend = ObjectReference::of::<StorageBackend>(None, current.specification.backend.clone());
    let can_grow =
        get::<StorageBackend>(store, &backend, Consistency::Linearizable).await?.is_some_and(|backend| {
            matches!(backend.specification.provider, StorageProviderSpecification::Distributed { .. })
        });
    if can_grow {
        return Ok(());
    }
    Err(Refusal::Unready(format!(
        "volumes on {} cannot grow; only volumes on distributed backends can",
        current.specification.backend
    )))
}

fn distributed_settings(specification: &Value) -> Option<(Vec<ObjectName>, Durability, Option<DeviceClass>)> {
    let backend: StorageBackendSpecification = serde_json::from_value(specification.clone()).ok()?;
    match backend.provider {
        StorageProviderSpecification::Distributed { devices, durability, device_class, .. } => {
            Some((devices, durability, device_class))
        }
        _ => None,
    }
}

pub async fn check_distributed_backend(
    store: &dyn Store,
    reference: &ObjectReference,
    specification: &Value,
    is_enabled: bool,
) -> Result<(), Refusal> {
    if reference.kind != StorageBackend::KIND {
        return Ok(());
    }
    let Some((devices, durability, device_class)) = distributed_settings(specification) else {
        return Ok(());
    };
    if !is_enabled {
        return Err(Refusal::Unready(format!(
            "distributed storage needs feature level {}; finalize an upgrade to it first",
            Feature::DistributedStorage.introduced_in()
        )));
    }
    if matches!(durability, Durability::ErasureCoded { .. }) {
        return Err(Refusal::Unready(String::from(
            "erasure coding is not available yet; use copies=2 to copies=5",
        )));
    }
    let known = list::<BlockDevice>(store, None, Consistency::Linearizable).await?;
    let nodes = list::<Node>(store, None, Consistency::Linearizable).await?;
    let mut domains = BTreeSet::new();
    for name in &devices {
        let device = known
            .iter()
            .find(|device| device.metadata.name == *name)
            .ok_or_else(|| Refusal::Unready(format!("there is no block device named {name}")))?;
        let is_usable = match &device.status.state {
            DeviceState::Available => true,
            DeviceState::Claimed { backend, .. } => *backend == reference.name,
            DeviceState::Unavailable { .. } | DeviceState::Failed { .. } => false,
        };
        if !is_usable {
            return Err(Refusal::Unready(format!("{name} cannot be used: {:?}", device.status.state)));
        }
        if let Some(wanted) = device_class
            && device.specification.class() != wanted
        {
            return Err(Refusal::Unready(format!(
                "{name} is a {} disk, and this backend takes only {wanted} disks",
                device.specification.class()
            )));
        }
        let node =
            nodes.iter().find(|node| node.metadata.name.as_str() == device.specification.node.as_str());
        let domain = node
            .and_then(|node| node.specification.zone.as_ref().map(ToString::to_string))
            .unwrap_or_else(|| device.specification.node.to_string());
        domains.insert(domain);
    }
    let needed = durability.failure_domains_needed();
    if domains.len() < needed {
        return Err(Refusal::Unready(format!(
            "{durability} needs disks in {needed} failure domains (zones, or nodes without zones), and these are in {}",
            domains.len()
        )));
    }
    Ok(())
}
