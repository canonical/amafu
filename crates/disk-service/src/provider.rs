use std::sync::Arc;
use std::time::Duration;

use amafu_blockstore::rules::PLACEMENT_LEASE;
use amafu_domain::kinds::storage_placement::{GroupHealth, Revocation, StoragePlacementSpecification};
use amafu_domain::kinds::volume::ProvisionedVolume;
use amafu_domain::{NodeName, ObjectName};
use amafu_interfaces::placements::{StoredPlacement, read_placement, write_placement};
use amafu_interfaces::{ActionError, AttachTarget, FencedNode, StorageProvider, Store, VolumeRequest};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::client::ExtentClient;
use crate::encryption::{VolumeKey, ensure_keyring, key_encryption_key};
use crate::transport::StorageTransport;

const REVOCATION_MARGIN: Duration = Duration::from_secs(2);

pub struct DistributedProvider {
    backend: ObjectName,
    node: NodeName,
    store: Arc<dyn Store>,
    transport: Arc<StorageTransport>,
}

fn failure(reason: impl std::fmt::Display) -> ActionError {
    ActionError::retryable(reason.to_string())
}

impl DistributedProvider {
    #[must_use]
    pub fn new(
        backend: ObjectName,
        node: NodeName,
        store: Arc<dyn Store>,
        transport: Arc<StorageTransport>,
    ) -> Self {
        Self { backend, node, store, transport }
    }

    async fn placement(&self) -> Result<StoredPlacement, ActionError> {
        read_placement(self.store.as_ref(), &self.backend).await?.ok_or_else(|| {
            failure(format!("{} is waiting for claimed disks in enough failure domains", self.backend))
        })
    }

    async fn change_revocations(
        &self,
        change: impl Fn(&mut StoragePlacementSpecification),
    ) -> Result<(), ActionError> {
        let placement = self.placement().await?;
        let mut specification = placement.specification.clone();
        change(&mut specification);
        if specification == placement.specification {
            return Ok(());
        }
        let is_sharded = placement.index.specification.shards > 0;
        write_placement(self.store.as_ref(), &self.backend, &placement, specification, is_sharded).await?;
        Ok(())
    }

    fn client(&self, placement: &StoragePlacementSpecification) -> ExtentClient {
        let seeds = placement
            .disks
            .values()
            .filter_map(|placed| placed.address.map(|address| (placed.node.clone(), address)))
            .collect();
        ExtentClient::new(self.backend.to_string(), self.node.clone(), Arc::clone(&self.transport), seeds)
    }
}

#[async_trait::async_trait]
impl StorageProvider for DistributedProvider {
    async fn check(&self) -> Result<(), ActionError> {
        let placement = self.placement().await?;
        let unavailable =
            placement.specification.health_counts().get(&GroupHealth::Unavailable).copied().unwrap_or(0);
        if unavailable > 0 {
            return Err(failure(format!("{unavailable} placement groups have no reachable copy")));
        }
        Ok(())
    }

    async fn create_volume(&self, request: &VolumeRequest) -> Result<ProvisionedVolume, ActionError> {
        self.check().await?;
        if request.source_image.is_some() {
            return Err(ActionError::invalid(
                "distributed volumes start empty; images cannot be copied into them yet",
            ));
        }
        let identifier = request.volume_id.to_string();
        let wrapped_key = match (&request.inherited_key, request.encrypted) {
            (Some(inherited), _) => {
                let key_encryption_key = key_encryption_key(self.store.as_ref()).await?;
                let key = key_encryption_key
                    .unwrap(&inherited.identifier, &inherited.wrapped_key)
                    .map_err(ActionError::fatal)?;
                Some(key_encryption_key.wrap(&identifier, &key).map_err(ActionError::retryable)?)
            }
            (None, true) => {
                let key_encryption_key = ensure_keyring(self.store.as_ref()).await?;
                let key = VolumeKey::generate().map_err(ActionError::retryable)?;
                Some(key_encryption_key.wrap(&identifier, &key).map_err(ActionError::retryable)?)
            }
            (None, false) => None,
        };
        Ok(ProvisionedVolume {
            identifier,
            size_bytes: request.size_bytes,
            node: None,
            wrapped_key,
            generation: 0,
            device_generation: 0,
            bases: request.bases.clone(),
        })
    }

    async fn delete_volume(&self, volume: &ProvisionedVolume) -> Result<(), ActionError> {
        let volume_id: Uuid = volume.identifier.parse().map_err(failure)?;
        let placement = self.placement().await?;
        self.client(&placement.specification).forget_volume(volume_id).await.map_err(failure)
    }

    async fn grow_volume(
        &self,
        volume: &ProvisionedVolume,
        size_bytes: u64,
    ) -> Result<ProvisionedVolume, ActionError> {
        Ok(ProvisionedVolume { size_bytes: size_bytes.max(volume.size_bytes), ..volume.clone() })
    }

    async fn export_to_node(
        &self,
        volume: &ProvisionedVolume,
        _node: &NodeName,
    ) -> Result<AttachTarget, ActionError> {
        Ok(AttachTarget::Distributed {
            backend: self.backend.to_string(),
            volume: volume.identifier.clone(),
            size_bytes: volume.size_bytes,
            qos: None,
            wrapped_key: volume.wrapped_key.clone(),
            generation: volume.generation,
            bases: volume.bases.clone(),
        })
    }

    async fn revoke_node(&self, node: &FencedNode) -> Result<(), ActionError> {
        let at = OffsetDateTime::now_utc();
        self.change_revocations(|placement| {
            placement.revoked_nodes.entry(node.name.clone()).or_insert(Revocation { at });
        })
        .await
    }

    async fn has_revoked_node(&self, node: &FencedNode) -> Result<bool, ActionError> {
        let placement = self.placement().await?;
        let Some(revocation) = placement.specification.revoked_nodes.get(&node.name) else {
            return Ok(false);
        };
        let settled = revocation.at + PLACEMENT_LEASE + REVOCATION_MARGIN;
        Ok(OffsetDateTime::now_utc() >= settled)
    }

    async fn readmit_node(&self, node: &FencedNode) -> Result<(), ActionError> {
        self.change_revocations(|placement| {
            placement.revoked_nodes.remove(&node.name);
        })
        .await
    }
}
