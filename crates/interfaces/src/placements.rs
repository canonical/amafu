use std::collections::BTreeMap;

use amafu_domain::kinds::storage_placement::{
    PlacementShardSpecification, StoragePlacement, StoragePlacementShard, StoragePlacementSpecification,
    shard_name,
};
use amafu_domain::{Change, Object, ObjectId, ObjectName, ObjectReference, Resource};

use crate::objects::{ObjectStoreError, apply, get, remove};
use crate::store::{Consistency, Store};

const CONSISTENT_READ_ATTEMPTS: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct StoredPlacement {
    pub index: Object<StoragePlacement>,
    pub shards: Vec<Object<StoragePlacementShard>>,
    pub specification: StoragePlacementSpecification,
}

impl StoredPlacement {
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.index.metadata.generation
    }
}

fn index_reference(backend: &ObjectName) -> ObjectReference {
    ObjectReference::of::<StoragePlacement>(None, backend.clone())
}

fn shard_reference(backend: &ObjectName, index: u32) -> Result<ObjectReference, ObjectStoreError> {
    let name = ObjectName::new(shard_name(backend, index))
        .map_err(|error| ObjectStoreError::Malformed(error.to_string()))?;
    Ok(ObjectReference::of::<StoragePlacementShard>(None, name))
}

fn shard_id(index_id: ObjectId, shard: u32) -> ObjectId {
    let mut bytes = *index_id.as_uuid().as_bytes();
    for (byte, salt) in bytes[12..].iter_mut().zip(shard.to_be_bytes()) {
        *byte ^= salt;
    }
    bytes[11] ^= 0xa5;
    ObjectId::from_uuid(uuid::Uuid::from_bytes(bytes))
}

async fn read_shards(
    store: &dyn Store,
    backend: &ObjectName,
    count: u32,
) -> Result<Option<Vec<Object<StoragePlacementShard>>>, ObjectStoreError> {
    let mut shards = Vec::new();
    for index in 0..count {
        match get::<StoragePlacementShard>(
            store,
            &shard_reference(backend, index)?,
            Consistency::Linearizable,
        )
        .await?
        {
            Some(shard) => shards.push(shard),
            None => return Ok(None),
        }
    }
    Ok(Some(shards))
}

pub async fn read_placement(
    store: &dyn Store,
    backend: &ObjectName,
) -> Result<Option<StoredPlacement>, ObjectStoreError> {
    for _ in 0..CONSISTENT_READ_ATTEMPTS {
        let Some(index) =
            get::<StoragePlacement>(store, &index_reference(backend), Consistency::Linearizable).await?
        else {
            return Ok(None);
        };
        if index.specification.shards == 0 {
            let specification = index.specification.clone();
            return Ok(Some(StoredPlacement { index, shards: Vec::new(), specification }));
        }
        let Some(shards) = read_shards(store, backend, index.specification.shards).await? else {
            continue;
        };
        let again =
            get::<StoragePlacement>(store, &index_reference(backend), Consistency::Linearizable).await?;
        if again.as_ref().map(|again| again.metadata.generation) != Some(index.metadata.generation) {
            continue;
        }
        let parts: Vec<PlacementShardSpecification> =
            shards.iter().map(|shard| shard.specification.clone()).collect();
        let specification = index.specification.assembled(&parts);
        return Ok(Some(StoredPlacement { index, shards, specification }));
    }
    Err(ObjectStoreError::Contended)
}

fn disks_of_both(
    previous: &StoragePlacementSpecification,
    wanted: &StoragePlacementSpecification,
) -> StoragePlacementSpecification {
    let mut disks = previous.disks.clone();
    disks.extend(wanted.disks.clone());
    StoragePlacementSpecification { disks, ..previous.clone() }
}

async fn put_index(
    store: &dyn Store,
    backend: &ObjectName,
    generation: u64,
    specification: StoragePlacementSpecification,
) -> Result<Object<StoragePlacement>, ObjectStoreError> {
    let change = Change::UpdateSpecification { expected_generation: Some(generation), specification };
    apply::<StoragePlacement>(store, &index_reference(backend), change).await
}

async fn put_shards(
    store: &dyn Store,
    backend: &ObjectName,
    index_id: ObjectId,
    existing: &[Object<StoragePlacementShard>],
    wanted: Vec<PlacementShardSpecification>,
) -> Result<(), ObjectStoreError> {
    let existing: BTreeMap<u32, &Object<StoragePlacementShard>> =
        existing.iter().map(|shard| (shard.specification.first_group, shard)).collect();
    for (index, specification) in (0_u32..).zip(wanted) {
        let reference = shard_reference(backend, index)?;
        let change = match existing.get(&specification.first_group) {
            Some(current) if current.specification == specification => continue,
            Some(current) => Change::UpdateSpecification {
                expected_generation: Some(current.metadata.generation),
                specification,
            },
            None => match get::<StoragePlacementShard>(store, &reference, Consistency::Linearizable).await? {
                Some(stale) => Change::UpdateSpecification {
                    expected_generation: Some(stale.metadata.generation),
                    specification,
                },
                None => Change::Create {
                    id: shard_id(index_id, index),
                    name: reference.name.clone(),
                    project: None,
                    labels: BTreeMap::new(),
                    specification,
                },
            },
        };
        apply::<StoragePlacementShard>(store, &reference, change).await?;
    }
    Ok(())
}

async fn delete_and_remove<R: Resource>(
    store: &dyn Store,
    reference: &ObjectReference,
) -> Result<(), ObjectStoreError> {
    match get::<R>(store, reference, Consistency::Linearizable).await? {
        None => return Ok(()),
        Some(object) if !object.metadata.is_deleting => {
            apply::<R>(store, reference, Change::Delete).await?;
        }
        Some(_) => {}
    }
    remove::<R>(store, reference).await
}

async fn remove_shards_from(
    store: &dyn Store,
    backend: &ObjectName,
    first: u32,
) -> Result<(), ObjectStoreError> {
    let mut index = first;
    loop {
        let reference = shard_reference(backend, index)?;
        if get::<StoragePlacementShard>(store, &reference, Consistency::Linearizable).await?.is_none() {
            return Ok(());
        }
        delete_and_remove::<StoragePlacementShard>(store, &reference).await?;
        index += 1;
    }
}

pub async fn create_placement(
    store: &dyn Store,
    backend: &ObjectName,
    id: ObjectId,
    specification: StoragePlacementSpecification,
    should_shard: bool,
) -> Result<(), ObjectStoreError> {
    let specification = if should_shard {
        let (index, shards) = specification.split_into_shards(backend);
        put_shards(store, backend, id, &[], shards).await?;
        index
    } else {
        StoragePlacementSpecification { shards: 0, ..specification }
    };
    let change =
        Change::Create { id, name: backend.clone(), project: None, labels: BTreeMap::new(), specification };
    apply::<StoragePlacement>(store, &index_reference(backend), change).await?;
    Ok(())
}

pub async fn remove_placement(store: &dyn Store, backend: &ObjectName) -> Result<(), ObjectStoreError> {
    delete_and_remove::<StoragePlacement>(store, &index_reference(backend)).await?;
    remove_shards_from(store, backend, 0).await
}

pub async fn write_placement(
    store: &dyn Store,
    backend: &ObjectName,
    previous: &StoredPlacement,
    wanted: StoragePlacementSpecification,
    should_shard: bool,
) -> Result<(), ObjectStoreError> {
    let wanted = StoragePlacementSpecification { shards: 0, ..wanted };
    let is_sharded = previous.index.specification.shards > 0;
    let is_unchanged =
        wanted == StoragePlacementSpecification { shards: 0, ..previous.specification.clone() };
    if is_unchanged && is_sharded == should_shard {
        return Ok(());
    }
    let index_id = previous.index.metadata.id;
    let mut generation = previous.generation();
    if !should_shard && !is_sharded {
        put_index(store, backend, generation, wanted).await?;
        return Ok(());
    }
    let mut current_index = previous.index.specification.clone();
    let adds_disks = wanted.disks.keys().any(|disk| !previous.specification.disks.contains_key(disk));
    if adds_disks && is_sharded {
        current_index = disks_of_both(&previous.index.specification, &wanted);
        generation = put_index(store, backend, generation, current_index.clone()).await?.metadata.generation;
    }
    let final_index = if should_shard {
        let (index, shards) = wanted.split_into_shards(backend);
        put_shards(store, backend, index_id, &previous.shards, shards).await?;
        index
    } else {
        wanted
    };
    let shard_count = final_index.shards;
    if final_index != current_index {
        put_index(store, backend, generation, final_index).await?;
    }
    remove_shards_from(store, backend, shard_count).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shard_of_a_placement_has_its_own_identifier() {
        let index = ObjectId::from_uuid(uuid::Uuid::from_u128(7));
        let identifiers: std::collections::BTreeSet<ObjectId> =
            (0..32).map(|shard| shard_id(index, shard)).collect();
        assert_eq!(identifiers.len(), 32);
        assert!(!identifiers.contains(&index));
    }
}
