use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use amafu_blockstore::membership;
use amafu_blockstore::protocol::{
    Adopt, DeleteExtents, FetchExtent, GroupInventory, InventoryEntry, Outcome, Ping, ReplicatedWrite,
    WholeExtent,
};
use amafu_domain::kinds::block_device::DiskId;
use amafu_domain::kinds::storage_placement::StoragePlacementSpecification;
use bytes::Bytes;

#[async_trait::async_trait]
pub trait PlacementSource: Send + Sync {
    async fn read(&self) -> Result<StoragePlacementSpecification, String>;

    async fn promote(&self, promotions: &[Promotion]) -> Result<Vec<Promotion>, String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Promotion {
    pub group: u32,
    pub disk: DiskId,
    pub epoch: u64,
}

pub fn apply_promotions(
    placement: &mut StoragePlacementSpecification,
    promotions: &[Promotion],
) -> Vec<Promotion> {
    let mut applied = Vec::new();
    for promotion in promotions {
        let Some(group) =
            usize::try_from(promotion.group).ok().and_then(|index| placement.groups.get_mut(index))
        else {
            continue;
        };
        if group.epoch != promotion.epoch {
            continue;
        }
        if let Some(promoted) = membership::promote(group, promotion.disk) {
            *group = promoted;
            applied.push(*promotion);
        }
    }
    applied
}

#[derive(Debug, thiserror::Error)]
#[error("the peer disk cannot be reached: {0}")]
pub struct PeerError(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedExtent {
    pub version: u64,
    pub data: Bytes,
}

#[async_trait::async_trait]
pub trait Peers: Send + Sync {
    async fn replicate(
        &self,
        to: DiskId,
        request: &ReplicatedWrite,
        data: Bytes,
    ) -> Result<Outcome, PeerError>;

    async fn put_whole(&self, to: DiskId, request: &WholeExtent, data: Bytes) -> Result<Outcome, PeerError>;

    async fn fetch_whole(
        &self,
        from: DiskId,
        request: &FetchExtent,
    ) -> Result<Option<FetchedExtent>, PeerError>;

    async fn inventory(&self, of: DiskId, request: &GroupInventory)
    -> Result<Vec<InventoryEntry>, PeerError>;

    async fn delete(&self, on: DiskId, request: &DeleteExtents) -> Result<Outcome, PeerError>;

    async fn adopt(&self, on: DiskId, request: &Adopt) -> Result<Outcome, PeerError>;

    async fn ping(&self, on: DiskId, request: &Ping) -> Result<Outcome, PeerError>;
}

struct Snapshot {
    placement: Arc<StoragePlacementSpecification>,
    refreshed_at: Instant,
}

pub struct PlacementCache {
    source: Arc<dyn PlacementSource>,
    latest: RwLock<Option<Snapshot>>,
}

impl PlacementCache {
    #[must_use]
    pub fn new(source: Arc<dyn PlacementSource>) -> Self {
        Self { source, latest: RwLock::new(None) }
    }

    #[must_use]
    pub fn source(&self) -> &Arc<dyn PlacementSource> {
        &self.source
    }

    pub async fn refresh(&self) -> Result<Arc<StoragePlacementSpecification>, String> {
        let asked_at = Instant::now();
        let placement = Arc::new(self.source.read().await?);
        let mut latest = self.latest.write().unwrap_or_else(PoisonError::into_inner);
        *latest = Some(Snapshot { placement: Arc::clone(&placement), refreshed_at: asked_at });
        Ok(placement)
    }

    #[must_use]
    pub fn current(&self) -> Option<(Arc<StoragePlacementSpecification>, Duration)> {
        let latest = self.latest.read().unwrap_or_else(PoisonError::into_inner);
        latest.as_ref().map(|snapshot| (Arc::clone(&snapshot.placement), snapshot.refreshed_at.elapsed()))
    }

    pub async fn keep_fresh(self: Arc<Self>, every: Duration) {
        loop {
            if let Err(error) = self.refresh().await {
                tracing::debug!(%error, "the storage placement cannot be refreshed");
            }
            tokio::time::sleep(every).await;
        }
    }
}
