use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use amafu_api::node_identity::PeerCertificate;
use amafu_blockstore::protocol::{
    Adopt, ClientRead, ClientWrite, DeleteExtents, FetchExtent, ForgetVolume, GroupInventory, Outcome,
    REQUEST_HEADER, ReplicatedWrite, VERSION_HEADER, WholeExtent, paths,
};
use amafu_blockstore::rules::Refusal;
use amafu_domain::NodeName;
use amafu_domain::kinds::block_device::DiskId;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use bytes::Bytes;
use serde::de::DeserializeOwned;

use crate::disk::{Answer, DiskService};
use crate::placement::PlacementCache;
use crate::transport::DISK_HEADER;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub node: NodeName,
    pub is_core: bool,
}

#[async_trait::async_trait]
pub trait PeerAuthenticator: Send + Sync {
    async fn caller(&self, peer: &PeerCertificate) -> Result<Caller, String>;
}

#[derive(Default)]
pub struct DiskRegistry {
    disks: RwLock<BTreeMap<DiskId, Arc<DiskService>>>,
    placements: RwLock<BTreeMap<String, Arc<PlacementCache>>>,
}

impl DiskRegistry {
    pub fn add_disk(&self, service: Arc<DiskService>) {
        self.disks.write().unwrap_or_else(PoisonError::into_inner).insert(service.disk(), service);
    }

    pub fn remove_disk(&self, disk: DiskId) {
        self.disks.write().unwrap_or_else(PoisonError::into_inner).remove(&disk);
    }

    #[must_use]
    pub fn disk(&self, disk: DiskId) -> Option<Arc<DiskService>> {
        self.disks.read().unwrap_or_else(PoisonError::into_inner).get(&disk).cloned()
    }

    #[must_use]
    pub fn disks(&self) -> Vec<Arc<DiskService>> {
        self.disks.read().unwrap_or_else(PoisonError::into_inner).values().cloned().collect()
    }

    pub fn add_placement(&self, backend: &str, placement: Arc<PlacementCache>) {
        self.placements.write().unwrap_or_else(PoisonError::into_inner).insert(backend.to_owned(), placement);
    }

    #[must_use]
    pub fn placement(&self, backend: &str) -> Option<Arc<PlacementCache>> {
        self.placements.read().unwrap_or_else(PoisonError::into_inner).get(backend).cloned()
    }
}

#[derive(Clone)]
struct ServerState {
    registry: Arc<DiskRegistry>,
    authenticator: Arc<dyn PeerAuthenticator>,
}

pub fn disk_service_router(registry: Arc<DiskRegistry>, authenticator: Arc<dyn PeerAuthenticator>) -> Router {
    Router::new()
        .route(paths::CLIENT_WRITE, post(client_write))
        .route(paths::CLIENT_READ, post(client_read))
        .route(paths::REPLICATE, post(replicate))
        .route(paths::WHOLE_EXTENT, post(put_whole))
        .route(paths::FETCH, post(fetch_whole))
        .route(paths::INVENTORY, post(inventory))
        .route(paths::DELETE, post(delete))
        .route(paths::ADOPT, post(adopt))
        .route(paths::FORGET_VOLUME, post(forget_volume))
        .route(paths::PLACEMENT, post(placement))
        .with_state(ServerState { registry, authenticator })
}

fn refused(refusal: Refusal) -> Response {
    (StatusCode::CONFLICT, Json(Outcome::Refused(refusal))).into_response()
}

fn outcome(answer: Answer<()>) -> Response {
    match answer {
        Ok(()) => Json(Outcome::Done).into_response(),
        Err(refusal) => Json(Outcome::Refused(refusal)).into_response(),
    }
}

fn forbidden(reason: impl Into<String>) -> Response {
    (StatusCode::FORBIDDEN, reason.into()).into_response()
}

fn request<T: DeserializeOwned>(headers: &HeaderMap) -> Result<T, Response> {
    headers
        .get(REQUEST_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| serde_json::from_str(text).ok())
        .ok_or_else(|| {
            (StatusCode::BAD_REQUEST, "the request header is missing or malformed").into_response()
        })
}

struct Call<T> {
    caller: Caller,
    disk: Arc<DiskService>,
    request: T,
}

async fn call<T: DeserializeOwned>(
    state: &ServerState,
    peer: &PeerCertificate,
    headers: &HeaderMap,
) -> Result<Call<T>, Response> {
    let caller = state.authenticator.caller(peer).await.map_err(forbidden)?;
    let disk = headers
        .get(DISK_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.parse::<uuid::Uuid>().ok())
        .map(DiskId)
        .and_then(|disk| state.registry.disk(disk))
        .ok_or_else(|| (StatusCode::NOT_FOUND, "this node holds no such disk").into_response())?;
    Ok(Call { caller, disk, request: request(headers)? })
}

fn from_its_node(call: &Call<impl Sized>, sender: DiskId) -> Result<(), Response> {
    if call.disk.node_of(sender).as_ref() == Some(&call.caller.node) {
        Ok(())
    } else {
        Err(forbidden(format!("{} does not hold disk {sender}", call.caller.node)))
    }
}

async fn client_write(
    State(state): State<ServerState>,
    Extension(peer): Extension<PeerCertificate>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let call = match call::<ClientWrite>(&state, &peer, &headers).await {
        Ok(call) => call,
        Err(response) => return response,
    };
    if call.request.stamp.client != call.caller.node {
        return forbidden("a node writes only in its own name");
    }
    outcome(call.disk.client_write(call.request, body).await)
}

async fn client_read(
    State(state): State<ServerState>,
    Extension(peer): Extension<PeerCertificate>,
    headers: HeaderMap,
) -> Response {
    let call = match call::<ClientRead>(&state, &peer, &headers).await {
        Ok(call) => call,
        Err(response) => return response,
    };
    if call.request.stamp.client != call.caller.node {
        return forbidden("a node reads only in its own name");
    }
    match call.disk.client_read(call.request).await {
        Ok(data) => data.into_response(),
        Err(refusal) => refused(refusal),
    }
}

async fn replicate(
    State(state): State<ServerState>,
    Extension(peer): Extension<PeerCertificate>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let call = match call::<ReplicatedWrite>(&state, &peer, &headers).await {
        Ok(call) => call,
        Err(response) => return response,
    };
    if let Err(response) = from_its_node(&call, call.request.sender) {
        return response;
    }
    outcome(call.disk.replicate(call.request, body).await)
}

async fn put_whole(
    State(state): State<ServerState>,
    Extension(peer): Extension<PeerCertificate>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let call = match call::<WholeExtent>(&state, &peer, &headers).await {
        Ok(call) => call,
        Err(response) => return response,
    };
    if let Err(response) = from_its_node(&call, call.request.sender) {
        return response;
    }
    outcome(call.disk.put_whole(call.request, body).await)
}

async fn fetch_whole(
    State(state): State<ServerState>,
    Extension(peer): Extension<PeerCertificate>,
    headers: HeaderMap,
) -> Response {
    let call = match call::<FetchExtent>(&state, &peer, &headers).await {
        Ok(call) => call,
        Err(response) => return response,
    };
    if let Err(response) = from_its_node(&call, call.request.sender) {
        return response;
    }
    match call.disk.fetch_whole(call.request).await {
        Ok(Some(fetched)) => ([(VERSION_HEADER, fetched.version.to_string())], fetched.data).into_response(),
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(refusal) => refused(refusal),
    }
}

async fn inventory(
    State(state): State<ServerState>,
    Extension(peer): Extension<PeerCertificate>,
    headers: HeaderMap,
) -> Response {
    let call = match call::<GroupInventory>(&state, &peer, &headers).await {
        Ok(call) => call,
        Err(response) => return response,
    };
    if let Err(response) = from_its_node(&call, call.request.sender) {
        return response;
    }
    match call.disk.inventory(call.request).await {
        Ok(entries) => Json(entries).into_response(),
        Err(refusal) => refused(refusal),
    }
}

async fn delete(
    State(state): State<ServerState>,
    Extension(peer): Extension<PeerCertificate>,
    headers: HeaderMap,
) -> Response {
    let call = match call::<DeleteExtents>(&state, &peer, &headers).await {
        Ok(call) => call,
        Err(response) => return response,
    };
    if let Err(response) = from_its_node(&call, call.request.sender) {
        return response;
    }
    outcome(call.disk.delete(call.request).await)
}

async fn adopt(
    State(state): State<ServerState>,
    Extension(peer): Extension<PeerCertificate>,
    headers: HeaderMap,
) -> Response {
    match call::<Adopt>(&state, &peer, &headers).await {
        Ok(call) => outcome(call.disk.adopt(call.request).await),
        Err(response) => response,
    }
}

async fn forget_volume(
    State(state): State<ServerState>,
    Extension(peer): Extension<PeerCertificate>,
    headers: HeaderMap,
) -> Response {
    let call = match call::<ForgetVolume>(&state, &peer, &headers).await {
        Ok(call) => call,
        Err(response) => return response,
    };
    if !call.caller.is_core {
        return forbidden("only core members delete volumes");
    }
    outcome(call.disk.forget_volume(call.request.volume).await)
}

#[derive(serde::Deserialize)]
struct PlacementRequest {
    backend: String,
}

async fn placement(
    State(state): State<ServerState>,
    Extension(peer): Extension<PeerCertificate>,
    headers: HeaderMap,
) -> Response {
    if let Err(reason) = state.authenticator.caller(&peer).await {
        return forbidden(reason);
    }
    let backend = match request::<PlacementRequest>(&headers) {
        Ok(request) => request.backend,
        Err(response) => return response,
    };
    let Some(cache) = state.registry.placement(&backend) else {
        return (StatusCode::NOT_FOUND, "this node serves no such backend").into_response();
    };
    match cache.refresh().await {
        Ok(placement) => Json(placement.as_ref()).into_response(),
        Err(reason) => (StatusCode::SERVICE_UNAVAILABLE, reason).into_response(),
    }
}
