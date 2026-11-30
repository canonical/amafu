use std::net::SocketAddrV4;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use amafu_blockstore::EXTENT_BYTES;
use amafu_blockstore::extent::{ExtentSpan, spans};
use amafu_blockstore::protocol::{ClientDiscard, ClientRead, ClientWrite, ForgetVolume, Outcome, paths};
use amafu_blockstore::rules::{Refusal, Stamp};
use amafu_domain::NodeName;
use amafu_domain::kinds::block_device::DiskId;
use amafu_domain::kinds::storage_placement::StoragePlacementSpecification;
use bytes::Bytes;
use futures::future::{select_ok, try_join_all};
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

struct Backoff {
    deadline: tokio::time::Instant,
    pause: Duration,
}

impl Backoff {
    fn new() -> Self {
        Self { deadline: tokio::time::Instant::now() + GIVE_UP_AFTER, pause: FIRST_PAUSE }
    }

    async fn wait(&mut self, reason: String) -> Result<(), ClientFailure> {
        if tokio::time::Instant::now() >= self.deadline {
            return Err(ClientFailure::Unavailable(reason));
        }
        tokio::time::sleep(self.pause).await;
        self.pause = (self.pause * 2).min(LONGEST_PAUSE);
        Ok(())
    }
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
        let request = PlacementRequest { backend: &self.backend };
        let asks: Vec<_> = self
            .known_nodes()
            .into_iter()
            .map(|(node, address)| {
                let request = &request;
                Box::pin(async move {
                    let reply = self
                        .transport
                        .send(&node, address, paths::PLACEMENT, None, request, Bytes::new())
                        .await
                        .map_err(|error| error.to_string())?;
                    if reply.status != StatusCode::OK {
                        return Err(format!("{node} answered {}", reply.status));
                    }
                    serde_json::from_slice::<StoragePlacementSpecification>(&reply.body)
                        .map_err(|error| error.to_string())
                })
            })
            .collect();
        if asks.is_empty() {
            return Err(ClientFailure::Unavailable(String::from("no storage node is known")));
        }
        let (placement, _) = select_ok(asks).await.map_err(ClientFailure::Unavailable)?;
        let placement = Arc::new(placement);
        *self.placement.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&placement));
        Ok(placement)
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

    async fn target_for(&self, span: &ExtentSpan) -> Result<Target, String> {
        let placement = self.placement().await.map_err(|failure| failure.to_string())?;
        match self.target(&placement, span) {
            Ok(target) => Ok(target),
            Err(reason) => {
                let _ = self.refresh().await;
                Err(reason)
            }
        }
    }

    async fn retry_after(
        &self,
        refresh: bool,
        reason: String,
        backoff: &mut Backoff,
    ) -> Result<(), ClientFailure> {
        if refresh {
            let _ = self.refresh().await;
        }
        backoff.wait(reason).await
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
        let mut backoff = Backoff::new();
        loop {
            let (refresh, reason) = match self.target_for(span).await {
                Ok(target) => {
                    let request = ClientRead {
                        stamp: target.stamp.clone(),
                        extent: span.extent,
                        offset: span.offset,
                        length: span.length,
                        as_of: None,
                    };
                    match self.send(&target, paths::CLIENT_READ, &request, Bytes::new()).await {
                        Ok(reply) if reply.status == StatusCode::OK => return Ok(reply.body),
                        Ok(reply) => judge(&reply)?,
                        Err(reason) => (true, reason),
                    }
                }
                Err(reason) => (false, reason),
            };
            self.retry_after(refresh, reason, &mut backoff).await?;
        }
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
        let mut backoff = Backoff::new();
        loop {
            let (refresh, reason) = match self.target_for(span).await {
                Ok(target) => {
                    let request = ClientWrite {
                        stamp: target.stamp.clone(),
                        extent: span.extent,
                        offset: span.offset,
                        generation: 0,
                    };
                    match self.send(&target, paths::CLIENT_WRITE, &request, part.clone()).await {
                        Ok(reply) => match serde_json::from_slice::<Outcome>(&reply.body) {
                            Ok(Outcome::Done) => return Ok(()),
                            Ok(Outcome::Refused(refusal)) => retry_or_fail(refusal)?,
                            Err(_) => (false, format!("the primary answered {}", reply.status)),
                        },
                        Err(reason) => (true, reason),
                    }
                }
                Err(reason) => (false, reason),
            };
            self.retry_after(refresh, reason, &mut backoff).await?;
        }
    }

    pub async fn discard(
        &self,
        volume: Uuid,
        offset: u64,
        length: u64,
        must_zero: bool,
    ) -> Result<(), ClientFailure> {
        try_join_all(spans(volume, offset, length).map(|span| async move {
            if span.offset == 0 && span.length == EXTENT_BYTES {
                self.discard_extent(&span).await
            } else if must_zero {
                self.write_zeros(&span).await
            } else {
                Ok(())
            }
        }))
        .await
        .map(drop)
    }

    async fn write_zeros(&self, span: &ExtentSpan) -> Result<(), ClientFailure> {
        let zeros = Bytes::from(vec![0_u8; usize::try_from(span.length).unwrap_or_default()]);
        self.write_span(span, zeros).await
    }

    async fn discard_extent(&self, span: &ExtentSpan) -> Result<(), ClientFailure> {
        let mut backoff = Backoff::new();
        loop {
            let (refresh, reason) = match self.target_for(span).await {
                Ok(target) => {
                    let request =
                        ClientDiscard { stamp: target.stamp.clone(), extent: span.extent, generation: 0 };
                    match self.send(&target, paths::CLIENT_DISCARD, &request, Bytes::new()).await {
                        Ok(reply) if reply.status == StatusCode::NOT_FOUND => {
                            return self.write_zeros(span).await;
                        }
                        Ok(reply) => match serde_json::from_slice::<Outcome>(&reply.body) {
                            Ok(Outcome::Done) => return Ok(()),
                            Ok(Outcome::Refused(refusal)) => retry_or_fail(refusal)?,
                            Err(_) => (false, format!("the primary answered {}", reply.status)),
                        },
                        Err(reason) => (true, reason),
                    }
                }
                Err(reason) => (false, reason),
            };
            self.retry_after(refresh, reason, &mut backoff).await?;
        }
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

fn retry_or_fail(refusal: Refusal) -> Result<(bool, String), ClientFailure> {
    if !refusal.is_retryable() {
        return Err(ClientFailure::Refused(refusal));
    }
    let refresh = matches!(
        refusal,
        Refusal::NewerEpoch { .. } | Refusal::NotPrimary { .. } | Refusal::NotMember { .. }
    );
    Ok((refresh, refusal.to_string()))
}

fn judge(reply: &Reply) -> Result<(bool, String), ClientFailure> {
    match serde_json::from_slice::<Outcome>(&reply.body) {
        Ok(Outcome::Refused(refusal)) => retry_or_fail(refusal),
        Ok(Outcome::Done) | Err(_) => Ok((false, format!("the primary answered {}", reply.status))),
    }
}
