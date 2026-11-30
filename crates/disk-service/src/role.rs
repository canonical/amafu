use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use amafu_domain::kinds::block_device::{BlockDevice, DeviceState, DiskId};
use amafu_domain::kinds::volume::VolumeSnapshot;
use amafu_domain::{Change, NodeName, Object, ObjectName, ObjectReference};
use amafu_interfaces::objects::{apply, get, list};
use amafu_interfaces::{ActionError, Consistency, Store};
use tokio::task::JoinHandle;

use crate::adapters::StorePlacementSource;
use crate::disk::DiskService;
use crate::extents::ExtentStore;
use crate::http_peers::HttpPeers;
use crate::placement::{PlacementCache, PlacementSource};
use crate::server::DiskRegistry;
use crate::transport::StorageTransport;

const DISCOVERY_INTERVAL: Duration = Duration::from_secs(5);
const PLACEMENT_REFRESH: Duration = Duration::from_secs(1);
const DUTIES_INTERVAL: Duration = Duration::from_secs(2);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(3);
const PROBE_INTERVAL: Duration = Duration::from_secs(1);
const SCRUB_PAUSE: Duration = Duration::from_millis(200);
const FROZEN_COPY_CHECK: Duration = Duration::from_secs(600);

struct ClaimedDisk {
    device: ObjectName,
    path: PathBuf,
    backend: ObjectName,
    disk: DiskId,
}

fn claimed(device: &Object<BlockDevice>) -> Option<ClaimedDisk> {
    let DeviceState::Claimed { backend, disk } = &device.status.state else {
        return None;
    };
    Some(ClaimedDisk {
        device: device.metadata.name.clone(),
        path: PathBuf::from(&device.specification.path),
        backend: backend.clone(),
        disk: *disk,
    })
}

pub struct DiskServiceRole {
    node: NodeName,
    store: Arc<dyn Store>,
    registry: Arc<DiskRegistry>,
    transport: Arc<StorageTransport>,
    running: Mutex<BTreeMap<DiskId, JoinHandle<()>>>,
}

impl DiskServiceRole {
    #[must_use]
    pub fn new(
        node: NodeName,
        store: Arc<dyn Store>,
        registry: Arc<DiskRegistry>,
        transport: Arc<StorageTransport>,
    ) -> Self {
        Self { node, store, registry, transport, running: Mutex::default() }
    }

    pub async fn run(self: Arc<Self>) -> String {
        loop {
            if let Err(error) = self.follow_claimed_disks().await {
                tracing::warn!(%error, "the claimed disks cannot be served yet");
            }
            tokio::time::sleep(DISCOVERY_INTERVAL).await;
        }
    }

    async fn follow_claimed_disks(&self) -> Result<(), ActionError> {
        let devices = list::<BlockDevice>(self.store.as_ref(), None, Consistency::Linearizable).await?;
        let mine: Vec<ClaimedDisk> = devices
            .iter()
            .filter(|device| device.specification.node == self.node)
            .filter_map(claimed)
            .collect();
        let running: Vec<DiskId> =
            self.running.lock().unwrap_or_else(PoisonError::into_inner).keys().copied().collect();
        for disk in running.iter().filter(|disk| !mine.iter().any(|claimed| claimed.disk == **disk)) {
            self.stop(*disk);
        }
        for claimed in mine.into_iter().filter(|claimed| !running.contains(&claimed.disk)) {
            let device = claimed.device.clone();
            if let Err(error) = self.start(claimed).await {
                tracing::warn!(%error, %device, "a claimed disk cannot be served");
            }
        }
        Ok(())
    }

    fn placement_for(&self, backend: &ObjectName) -> Arc<PlacementCache> {
        if let Some(cache) = self.registry.placement(backend.as_str()) {
            return cache;
        }
        let source =
            Arc::new(StorePlacementSource::new(Arc::clone(&self.store), backend)) as Arc<dyn PlacementSource>;
        let cache = Arc::new(PlacementCache::new(source));
        self.registry.add_placement(backend.as_str(), Arc::clone(&cache));
        tokio::spawn(Arc::clone(&cache).keep_fresh(PLACEMENT_REFRESH));
        cache
    }

    async fn start(&self, claimed: ClaimedDisk) -> Result<(), ActionError> {
        let path = claimed.path.clone();
        let labelled = claimed.path.clone();
        match tokio::task::spawn_blocking(move || crate::label::ensure_backup(&labelled)).await {
            Ok(Ok(true)) => tracing::info!(device = %claimed.device, "the disk label now has a backup copy"),
            Ok(Ok(false)) => {}
            Ok(Err(error)) => {
                tracing::warn!(%error, device = %claimed.device, "the disk label has no backup copy");
            }
            Err(error) => {
                tracing::warn!(%error, device = %claimed.device, "the disk label has no backup copy");
            }
        }
        let extents = tokio::task::spawn_blocking(move || ExtentStore::open(&path))
            .await
            .map_err(ActionError::retryable)?
            .map_err(ActionError::retryable)?;
        let placement = self.placement_for(&claimed.backend);
        let peers = Arc::new(HttpPeers::new(Arc::clone(&self.transport), Arc::clone(&placement)));
        let service =
            Arc::new(DiskService::new(claimed.disk, self.node.clone(), Arc::new(extents), placement, peers));
        self.registry.add_disk(Arc::clone(&service));
        tracing::info!(device = %claimed.device, disk = %claimed.disk, backend = %claimed.backend, "serving a disk for distributed storage");
        let duties = tokio::spawn(perform_duties(service, Arc::clone(&self.store), claimed.device));
        self.running.lock().unwrap_or_else(PoisonError::into_inner).insert(claimed.disk, duties);
        Ok(())
    }

    fn stop(&self, disk: DiskId) {
        if let Some(duties) = self.running.lock().unwrap_or_else(PoisonError::into_inner).remove(&disk) {
            duties.abort();
        }
        self.registry.remove_disk(disk);
        tracing::info!(%disk, "stopped serving a disk that is no longer claimed");
    }
}

async fn heartbeat(service: &DiskService, store: &dyn Store, device: &ObjectName) -> Result<(), ActionError> {
    let reference = ObjectReference::of::<BlockDevice>(None, device.clone());
    let Some(object) = get::<BlockDevice>(store, &reference, Consistency::Linearizable).await? else {
        return Ok(());
    };
    let (slots, used) = service.usage();
    let mut status = object.status.clone();
    status.last_heartbeat = Some(time::OffsetDateTime::now_utc());
    status.extent_slots = slots;
    status.used_extent_slots = used;
    status.unreachable_peers = service.unreachable_peers();
    status.io = Some(service.io_health());
    let change = Change::UpdateStatus { observed_generation: object.metadata.generation, status };
    apply::<BlockDevice>(store, &reference, change).await?;
    Ok(())
}

async fn perform_duties(service: Arc<DiskService>, store: Arc<dyn Store>, device: ObjectName) {
    tokio::join!(
        keep_beating(&service, store.as_ref(), &device),
        keep_probing(&service, store.as_ref(), &device),
        look_after(&service),
        keep_frozen_copies_tidy(&service, store.as_ref())
    );
}

async fn snapshot_generations(store: &dyn Store) -> Result<BTreeMap<uuid::Uuid, BTreeSet<u64>>, ActionError> {
    let mut generations: BTreeMap<uuid::Uuid, BTreeSet<u64>> = BTreeMap::new();
    for snapshot in list::<VolumeSnapshot>(store, None, Consistency::Linearizable).await? {
        let Some(base) = snapshot.status.base else {
            continue;
        };
        if let Ok(volume) = base.identifier.parse() {
            generations.entry(volume).or_default().insert(base.generation);
        }
    }
    Ok(generations)
}

async fn keep_frozen_copies_tidy(service: &DiskService, store: &dyn Store) {
    let mut checks = tokio::time::interval(FROZEN_COPY_CHECK);
    loop {
        checks.tick().await;
        let states = service.extent_states();
        match snapshot_generations(store).await {
            Ok(generations) => service.forget_unneeded_frozen(&states, &generations).await,
            Err(error) => tracing::debug!(%error, "the snapshots cannot be listed to tidy frozen extents"),
        }
    }
}

async fn keep_probing(service: &DiskService, store: &dyn Store, device: &ObjectName) {
    let mut probes = tokio::time::interval(PROBE_INTERVAL);
    loop {
        probes.tick().await;
        if service.probe_peers().await
            && let Err(error) = heartbeat(service, store, device).await
        {
            tracing::debug!(%error, %device, "a change in reachable peers was not recorded yet");
        }
    }
}

async fn keep_beating(service: &DiskService, store: &dyn Store, device: &ObjectName) {
    let mut heartbeats = tokio::time::interval(HEARTBEAT_INTERVAL);
    loop {
        heartbeats.tick().await;
        if let Err(error) = heartbeat(service, store, device).await {
            tracing::debug!(%error, %device, "the disk heartbeat was not recorded");
        }
    }
}

async fn look_after(service: &DiskService) {
    let mut duties = tokio::time::interval(DUTIES_INTERVAL);
    let mut scrubbing = tokio::time::interval(SCRUB_PAUSE);
    let mut to_scrub = Vec::new();
    loop {
        tokio::select! {
            _ = duties.tick() => service.look_after_groups().await,
            _ = scrubbing.tick() => {
                if to_scrub.is_empty() {
                    to_scrub = service.extents();
                }
                if let Some(extent) = to_scrub.pop()
                    && let Err(refusal) = service.scrub(extent).await
                {
                    tracing::warn!(%refusal, ?extent, "a damaged extent could not be repaired yet");
                }
            }
        }
    }
}
