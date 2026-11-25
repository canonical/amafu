use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use amafu_api::node_identity::{NodeAuthenticator, PeerCertificate};
use amafu_blockstore::membership;
use amafu_domain::kinds::block_device::DiskId;
use amafu_domain::kinds::node::NodeRole;
use amafu_domain::kinds::storage_placement::{StoragePlacement, StoragePlacementSpecification};
use amafu_domain::{Change, ObjectName, ObjectReference};
use amafu_interfaces::objects::{apply, get};
use amafu_interfaces::{Consistency, Store};

use crate::placement::PlacementSource;
use crate::server::{Caller, PeerAuthenticator};

const CALLER_CACHE: Duration = Duration::from_secs(60);

pub struct StorePlacementSource {
    store: Arc<dyn Store>,
    reference: ObjectReference,
}

impl StorePlacementSource {
    #[must_use]
    pub fn new(store: Arc<dyn Store>, backend: &ObjectName) -> Self {
        Self { store, reference: ObjectReference::of::<StoragePlacement>(None, backend.clone()) }
    }
}

#[async_trait::async_trait]
impl PlacementSource for StorePlacementSource {
    async fn read(&self) -> Result<StoragePlacementSpecification, String> {
        get::<StoragePlacement>(self.store.as_ref(), &self.reference, Consistency::Linearizable)
            .await
            .map_err(|error| error.to_string())?
            .map(|placement| placement.specification)
            .ok_or_else(|| String::from("the backend has no placement yet"))
    }

    async fn promote(&self, group: u32, disk: DiskId, epoch: u64) -> Result<(), String> {
        let placement =
            get::<StoragePlacement>(self.store.as_ref(), &self.reference, Consistency::Linearizable)
                .await
                .map_err(|error| error.to_string())?
                .ok_or("the backend has no placement")?;
        let index = usize::try_from(group).map_err(|error| error.to_string())?;
        let current = placement.specification.groups.get(index).ok_or("no such placement group")?;
        if current.epoch != epoch {
            return Err(format!("placement group {group} moved on to epoch {}", current.epoch));
        }
        let promoted =
            membership::promote(current, disk).ok_or("the disk is not recovering in that group")?;
        let mut specification = placement.specification.clone();
        specification.groups[index] = promoted;
        let change = Change::UpdateSpecification {
            expected_generation: Some(placement.metadata.generation),
            specification,
        };
        apply::<StoragePlacement>(self.store.as_ref(), &self.reference, change)
            .await
            .map(drop)
            .map_err(|error| error.to_string())
    }
}

pub struct CertificateAuthenticator {
    authenticator: NodeAuthenticator,
    known: Mutex<BTreeMap<Vec<u8>, (Caller, Instant)>>,
}

impl CertificateAuthenticator {
    #[must_use]
    pub fn new(authenticator: NodeAuthenticator) -> Self {
        Self { authenticator, known: Mutex::default() }
    }
}

#[async_trait::async_trait]
impl PeerAuthenticator for CertificateAuthenticator {
    async fn caller(&self, peer: &PeerCertificate) -> Result<Caller, String> {
        let certificate = peer.0.clone().ok_or("no client certificate was presented")?;
        if let Some((caller, at)) =
            self.known.lock().unwrap_or_else(PoisonError::into_inner).get(&certificate)
            && at.elapsed() < CALLER_CACHE
        {
            return Ok(caller.clone());
        }
        let credentials = self
            .authenticator
            .authenticate(peer, time::OffsetDateTime::now_utc())
            .await
            .map_err(|refusal| refusal.to_string())?;
        let caller = Caller { node: credentials.name, is_core: credentials.roles.contains(&NodeRole::Core) };
        self.known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(certificate, (caller.clone(), Instant::now()));
        Ok(caller)
    }
}
