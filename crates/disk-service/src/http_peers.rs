use std::net::SocketAddrV4;
use std::sync::Arc;

use amafu_blockstore::protocol::{
    Adopt, DeleteExtents, FetchExtent, GroupInventory, InventoryEntry, Outcome, Ping, ReplicatedWrite,
    VERSION_HEADER, WholeExtent, paths,
};
use amafu_domain::NodeName;
use amafu_domain::kinds::block_device::DiskId;
use bytes::Bytes;
use reqwest::StatusCode;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::placement::{FetchedExtent, PeerError, Peers, PlacementCache};
use crate::transport::{Reply, StorageTransport};

pub struct HttpPeers {
    transport: Arc<StorageTransport>,
    placement: Arc<PlacementCache>,
}

impl HttpPeers {
    #[must_use]
    pub fn new(transport: Arc<StorageTransport>, placement: Arc<PlacementCache>) -> Self {
        Self { transport, placement }
    }

    fn locate(&self, disk: DiskId) -> Result<(NodeName, SocketAddrV4), PeerError> {
        let (placement, _) =
            self.placement.current().ok_or_else(|| PeerError(String::from("no placement yet")))?;
        let placed = placement.disks.get(&disk).ok_or_else(|| PeerError(format!("{disk} is not placed")))?;
        let address = placed.address.ok_or_else(|| PeerError(format!("{disk} has no storage address")))?;
        Ok((placed.node.clone(), address))
    }

    async fn send(
        &self,
        disk: DiskId,
        path: &str,
        request: &impl Serialize,
        body: Bytes,
    ) -> Result<Reply, PeerError> {
        let (node, address) = self.locate(disk)?;
        self.transport.send(&node, address, path, Some(disk), request, body).await
    }

    async fn outcome(
        &self,
        disk: DiskId,
        path: &str,
        request: &impl Serialize,
        body: Bytes,
    ) -> Result<Outcome, PeerError> {
        decode(&self.send(disk, path, request, body).await?)
    }
}

fn decode<T: DeserializeOwned>(reply: &Reply) -> Result<T, PeerError> {
    serde_json::from_slice(&reply.body).map_err(|_| {
        PeerError(format!("the peer answered {}: {}", reply.status, String::from_utf8_lossy(&reply.body)))
    })
}

fn refusal_of(reply: &Reply) -> PeerError {
    match decode::<Outcome>(reply) {
        Ok(Outcome::Refused(refusal)) => PeerError(refusal.to_string()),
        Ok(Outcome::Done) | Err(_) => PeerError(format!("the peer answered {}", reply.status)),
    }
}

#[async_trait::async_trait]
impl Peers for HttpPeers {
    async fn replicate(
        &self,
        to: DiskId,
        request: &ReplicatedWrite,
        data: Bytes,
    ) -> Result<Outcome, PeerError> {
        self.outcome(to, paths::REPLICATE, request, data).await
    }

    async fn put_whole(&self, to: DiskId, request: &WholeExtent, data: Bytes) -> Result<Outcome, PeerError> {
        self.outcome(to, paths::WHOLE_EXTENT, request, data).await
    }

    async fn fetch_whole(
        &self,
        from: DiskId,
        request: &FetchExtent,
    ) -> Result<Option<FetchedExtent>, PeerError> {
        let reply = self.send(from, paths::FETCH, request, Bytes::new()).await?;
        match reply.status {
            StatusCode::OK => {
                let version = reply
                    .headers
                    .get(VERSION_HEADER)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|text| text.parse().ok())
                    .ok_or_else(|| PeerError(String::from("the extent came without its version")))?;
                Ok(Some(FetchedExtent { version, data: reply.body }))
            }
            StatusCode::NO_CONTENT => Ok(None),
            _ => Err(refusal_of(&reply)),
        }
    }

    async fn inventory(
        &self,
        of: DiskId,
        request: &GroupInventory,
    ) -> Result<Vec<InventoryEntry>, PeerError> {
        let reply = self.send(of, paths::INVENTORY, request, Bytes::new()).await?;
        if reply.status == StatusCode::OK { decode(&reply) } else { Err(refusal_of(&reply)) }
    }

    async fn delete(&self, on: DiskId, request: &DeleteExtents) -> Result<Outcome, PeerError> {
        self.outcome(on, paths::DELETE, request, Bytes::new()).await
    }

    async fn adopt(&self, on: DiskId, request: &Adopt) -> Result<Outcome, PeerError> {
        self.outcome(on, paths::ADOPT, request, Bytes::new()).await
    }

    async fn ping(&self, on: DiskId, request: &Ping) -> Result<Outcome, PeerError> {
        self.outcome(on, paths::PING, request, Bytes::new()).await
    }
}
