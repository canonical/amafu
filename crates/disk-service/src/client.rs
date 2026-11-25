use std::net::SocketAddrV4;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use amafu_blockstore::extent::{ExtentSpan, spans};
use amafu_blockstore::protocol::{ClientRead, ClientWrite, ForgetVolume, Outcome, paths};
use amafu_blockstore::rules::{Refusal, Stamp};
use amafu_domain::NodeName;
use amafu_domain::kinds::block_device::DiskId;
use amafu_domain::kinds::storage_placement::StoragePlacementSpecification;
use bytes::Bytes;
use futures::future::try_join_all;
use reqwest::StatusCode;
use uuid::Uuid;

use crate::transport::{Reply, StorageTransport};

const GIVE_UP_AFTER: Duration = Duration::from_secs(120);
const FIRST_PAUSE: Duration = Duration::from_millis(50);
const LONGEST_PAUSE: Duration = Duration::from_secs(1);

#[derive(Debug, thiserror::Error)]
pub enum ClientFailure {
    #[error("the storage refused: {0}")]
    Refused(Refusal),
    #[error("the storage cannot be reached: {0}")]
    Unavailable(String),
}

#[derive(serde::Serialize)]
struct PlacementRequest<'a> {
    backend: &'a str,
}

type Placement = Arc<StoragePlacementSpecification>;

struct Target {
    stamp: Stamp,
    disk: DiskId,
    node: NodeName,
    address: SocketAddrV4,
}

enum Attempt<T> {
    Finished(T),
    Retry { refresh: bool, reason: String },
}

pub struct ExtentClient {
    backend: String,
    me: NodeName,
    transport: Arc<StorageTransport>,
    seeds: Vec<(NodeName, SocketAddrV4)>,
    placement: RwLock<Option<Placement>>,
}

impl ExtentClient {
    #[must_use]
    pub fn new(
        backend: String,
        me: NodeName,
        transport: Arc<StorageTransport>,
        seeds: Vec<(NodeName, SocketAddrV4)>,
    ) -> Self {
        Self { backend, me, transport, seeds, placement: RwLock::new(None) }
    }

    pub async fn refresh(&self) -> Result<Placement, ClientFailure> {
        let mut last = String::from("no storage node is known");
        let request = PlacementRequest { backend: &self.backend };
        for (node, address) in self.known_nodes() {
            match self.transport.send(&node, address, paths::PLACEMENT, None, &request, Bytes::new()).await {
                Ok(reply) if reply.status == StatusCode::OK => {
                    let placement: StoragePlacementSpecification = serde_json::from_slice(&reply.body)
                        .map_err(|error| ClientFailure::Unavailable(error.to_string()))?;
                    let placement = Arc::new(placement);
                    *self.placement.write().unwrap_or_else(PoisonError::into_inner) =
                        Some(Arc::clone(&placement));
                    return Ok(placement);
                }
                Ok(reply) => last = format!("{node} answered {}", reply.status),
                Err(error) => last = error.to_string(),
            }
        }
        Err(ClientFailure::Unavailable(last))
    }

    fn known_nodes(&self) -> Vec<(NodeName, SocketAddrV4)> {
        let mut nodes = self.seeds.clone();
        if let Some(placement) = self.current() {
            for placed in placement.disks.values() {
                if let Some(address) = placed.address
                    && !nodes.iter().any(|(node, _)| *node == placed.node)
                {
                    nodes.push((placed.node.clone(), address));
                }
            }
        }
        nodes
    }

    fn current(&self) -> Option<Placement> {
        self.placement.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    async fn placement(&self) -> Result<Placement, ClientFailure> {
        match self.current() {
            Some(placement) => Ok(placement),
            None => self.refresh().await,
        }
    }

    fn target(&self, placement: &StoragePlacementSpecification, span: &ExtentSpan) -> Result<Target, String> {
        let group_number = span.extent.group(u32::try_from(placement.groups.len()).unwrap_or(u32::MAX));
        let group = placement.group(group_number).ok_or("the placement has no such group")?;
        let disk = group.primary().ok_or("the placement group has no active copy")?;
        let placed = placement.disks.get(&disk).ok_or("the primary disk is not placed")?;
        let address = placed.address.ok_or("the primary disk has no storage address")?;
        let stamp = Stamp { group: group_number, epoch: group.epoch, client: self.me.clone() };
        Ok(Target { stamp, disk, node: placed.node.clone(), address })
    }

    async fn with_retries<T>(
        &self,
        span: &ExtentSpan,
        attempt: impl AsyncFn(&Target) -> Result<Attempt<T>, ClientFailure>,
    ) -> Result<T, ClientFailure> {
        let deadline = tokio::time::Instant::now() + GIVE_UP_AFTER;
        let mut pause = FIRST_PAUSE;
        loop {
            let placement = self.placement().await;
            let reason = match placement.map(|placement| self.target(&placement, span)) {
                Ok(Ok(target)) => match attempt(&target).await? {
                    Attempt::Finished(value) => return Ok(value),
                    Attempt::Retry { refresh, reason } => {
                        if refresh {
                            let _ = self.refresh().await;
                        }
                        reason
                    }
                },
                Ok(Err(reason)) => {
                    let _ = self.refresh().await;
                    reason
                }
                Err(failure) => failure.to_string(),
            };
            if tokio::time::Instant::now() >= deadline {
                return Err(ClientFailure::Unavailable(reason));
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(LONGEST_PAUSE);
        }
    }

    pub async fn read(&self, volume: Uuid, offset: u64, length: u64) -> Result<Vec<u8>, ClientFailure> {
        let parts = try_join_all(spans(volume, offset, length).map(|span| async move {
            let data = self.read_span(&span).await?;
            Ok::<_, ClientFailure>((span, data))
        }))
        .await?;
        let mut data = vec![0_u8; usize::try_from(length).unwrap_or_default()];
        for (span, part) in parts {
            let start = usize::try_from(span.buffer_offset).unwrap_or_default();
            data[start..start + part.len()].copy_from_slice(&part);
        }
        Ok(data)
    }

    async fn read_span(&self, span: &ExtentSpan) -> Result<Bytes, ClientFailure> {
        self.with_retries(span, async |target: &Target| {
            let request = ClientRead {
                stamp: target.stamp.clone(),
                extent: span.extent,
                offset: span.offset,
                length: span.length,
            };
            let reply = self.send(target, paths::CLIENT_READ, &request, Bytes::new()).await;
            Ok(match reply {
                Ok(reply) if reply.status == StatusCode::OK => Attempt::Finished(reply.body),
                Ok(reply) => judge(&reply)?,
                Err(reason) => Attempt::Retry { refresh: true, reason },
            })
        })
        .await
    }

    pub async fn write(&self, volume: Uuid, offset: u64, data: &[u8]) -> Result<(), ClientFailure> {
        try_join_all(spans(volume, offset, data.len() as u64).map(|span| {
            let start = usize::try_from(span.buffer_offset).unwrap_or_default();
            let length = usize::try_from(span.length).unwrap_or_default();
            let part = Bytes::copy_from_slice(&data[start..start + length]);
            async move { self.write_span(&span, part).await }
        }))
        .await
        .map(drop)
    }

    async fn write_span(&self, span: &ExtentSpan, part: Bytes) -> Result<(), ClientFailure> {
        self.with_retries(span, async |target: &Target| {
            let request =
                ClientWrite { stamp: target.stamp.clone(), extent: span.extent, offset: span.offset };
            Ok(match self.send(target, paths::CLIENT_WRITE, &request, part.clone()).await {
                Ok(reply) => match serde_json::from_slice::<Outcome>(&reply.body) {
                    Ok(Outcome::Done) => Attempt::Finished(()),
                    Ok(Outcome::Refused(refusal)) => retry_or_fail(refusal)?,
                    Err(_) => Attempt::Retry {
                        refresh: false,
                        reason: format!("the primary answered {}", reply.status),
                    },
                },
                Err(reason) => Attempt::Retry { refresh: true, reason },
            })
        })
        .await
    }

    async fn send(
        &self,
        target: &Target,
        path: &str,
        request: &impl serde::Serialize,
        body: Bytes,
    ) -> Result<Reply, String> {
        self.transport
            .send(&target.node, target.address, path, Some(target.disk), request, body)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn forget_volume(&self, volume: Uuid) -> Result<(), ClientFailure> {
        let placement = self.refresh().await?;
        for (disk, placed) in &placement.disks {
            let Some(address) = placed.address.filter(|_| placed.is_reachable) else {
                continue;
            };
            let reply = self
                .transport
                .send(
                    &placed.node,
                    address,
                    paths::FORGET_VOLUME,
                    Some(*disk),
                    &ForgetVolume { volume },
                    Bytes::new(),
                )
                .await
                .map_err(|error| ClientFailure::Unavailable(error.to_string()))?;
            match serde_json::from_slice::<Outcome>(&reply.body) {
                Ok(Outcome::Done) => {}
                Ok(Outcome::Refused(refusal)) => return Err(ClientFailure::Refused(refusal)),
                Err(_) => {
                    return Err(ClientFailure::Unavailable(format!(
                        "{} answered {}",
                        placed.node, reply.status
                    )));
                }
            }
        }
        Ok(())
    }
}

fn retry_or_fail<T>(refusal: Refusal) -> Result<Attempt<T>, ClientFailure> {
    if !refusal.is_retryable() {
        return Err(ClientFailure::Refused(refusal));
    }
    let refresh = matches!(
        refusal,
        Refusal::NewerEpoch { .. } | Refusal::NotPrimary { .. } | Refusal::NotMember { .. }
    );
    Ok(Attempt::Retry { refresh, reason: refusal.to_string() })
}

fn judge<T>(reply: &Reply) -> Result<Attempt<T>, ClientFailure> {
    match serde_json::from_slice::<Outcome>(&reply.body) {
        Ok(Outcome::Refused(refusal)) => retry_or_fail(refusal),
        Ok(Outcome::Done) | Err(_) => {
            Ok(Attempt::Retry { refresh: false, reason: format!("the primary answered {}", reply.status) })
        }
    }
}
