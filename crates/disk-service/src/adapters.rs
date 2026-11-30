use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use amafu_api::node_identity::{NodeAuthenticator, PeerCertificate};
use amafu_domain::ObjectName;
use amafu_domain::kinds::node::NodeRole;
use amafu_domain::kinds::storage_placement::StoragePlacementSpecification;
use amafu_interfaces::Store;
use amafu_interfaces::placements::{read_placement, write_placement};

use crate::placement::{PlacementSource, Promotion, apply_promotions};
use crate::server::{Caller, PeerAuthenticator};

const CALLER_CACHE: Duration = Duration::from_secs(60);

pub struct StorePlacementSource {
    store: Arc<dyn Store>,
    backend: ObjectName,
}

impl StorePlacementSource {
    #[must_use]
    pub fn new(store: Arc<dyn Store>, backend: &ObjectName) -> Self {
        Self { store, backend: backend.clone() }
    }
}

#[async_trait::async_trait]
impl PlacementSource for StorePlacementSource {
    async fn read(&self) -> Result<StoragePlacementSpecification, String> {
        read_placement(self.store.as_ref(), &self.backend)
            .await
            .map_err(|error| error.to_string())?
            .map(|stored| stored.specification)
            .ok_or_else(|| String::from("the backend has no placement yet"))
    }

    async fn promote(&self, promotions: &[Promotion]) -> Result<Vec<Promotion>, String> {
        let stored = read_placement(self.store.as_ref(), &self.backend)
            .await
            .map_err(|error| error.to_string())?
            .ok_or("the backend has no placement")?;
        let mut specification = stored.specification.clone();
        let applied = apply_promotions(&mut specification, promotions);
        if applied.is_empty() {
            return Ok(applied);
        }
        let is_sharded = stored.index.specification.shards > 0;
        write_placement(self.store.as_ref(), &self.backend, &stored, specification, is_sharded)
            .await
            .map_err(|error| error.to_string())?;
        Ok(applied)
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
