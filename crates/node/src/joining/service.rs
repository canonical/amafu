use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use amafu_authority::CertificateAuthority;
use amafu_domain::kinds::cluster_authority::{ClusterAuthority, cluster_authority_name};
use amafu_domain::kinds::node::{Node, NodeRole};
use amafu_domain::kinds::node_invitation::{MAXIMUM_ATTEMPTS, NodeInvitation, NodeInvitationSpecification};
use amafu_domain::{Change, NodeName, Object, ObjectName, ObjectReference, ZoneName};
use amafu_installation::configuration::{
    API_PORT, ClusterSettings, Member, MemberCredentials, node_configuration,
};
use amafu_interfaces::objects::{apply, get, list, update_status};
use amafu_interfaces::{Clock, Consistency, Store};
use amafu_joining::wire::{
    EXCHANGE_PATH, ExchangeRequest, ExchangeResponse, FINISH_PATH, FinishRequest, FinishResponse,
    InvitationDetails,
};
use amafu_joining::{SharedKey, Side, cluster_exchange};
use amafu_network::UnderlayConfiguration;
use amafu_node_configuration::NodeConfiguration;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use http::StatusCode;
use serde::{Deserialize, Serialize};

const SESSION_LIFETIME: Duration = Duration::from_secs(1800);
const NAME_PREFIX: &str = "node-";
const MAXIMUM_NODES: u32 = 100_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinRequest {
    pub name: NodeName,
    pub underlay: UnderlayConfiguration,
}

struct Session {
    key: SharedKey,
    invitation: ObjectName,
    roles: std::collections::BTreeSet<NodeRole>,
    zone: Option<ZoneName>,
    started: Instant,
}

pub struct JoinService {
    store: Arc<dyn Store>,
    clock: Arc<dyn Clock>,
    cluster: ClusterSettings,
    sessions: Mutex<HashMap<String, Session>>,
}

fn refused(status: StatusCode, message: &str) -> Response {
    (status, Json(serde_json::json!({"error": message}))).into_response()
}

struct Refusal(StatusCode, String);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        refused(self.0, &self.1)
    }
}

fn unavailable(error: &impl std::fmt::Display) -> Refusal {
    Refusal(StatusCode::SERVICE_UNAVAILABLE, error.to_string())
}

fn role_name(role: NodeRole) -> &'static str {
    match role {
        NodeRole::Core => "core",
        NodeRole::Compute => "compute",
        NodeRole::Dashboard => "dashboard",
    }
}

fn invitation_reference(name: &ObjectName) -> ObjectReference {
    ObjectReference::of::<NodeInvitation>(None, name.clone())
}

impl JoinService {
    #[must_use]
    pub fn new(store: Arc<dyn Store>, clock: Arc<dyn Clock>, configuration: &NodeConfiguration) -> Self {
        let core_members = configuration
            .state
            .voters
            .iter()
            .map(|voter| format!("https://{}:{API_PORT}", voter.ip()))
            .collect();
        let cluster = ClusterSettings {
            voters: configuration.state.voters.clone(),
            core_members,
            resolvers: configuration.compute.resolvers.clone(),
            image_keys: configuration.upgrade.image_keys.clone(),
            confirm_after_seconds: configuration.upgrade.confirm_after_seconds,
        };
        Self { store, clock, cluster, sessions: Mutex::new(HashMap::new()) }
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, Session>> {
        self.sessions.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn invitation(&self, name: &ObjectName) -> Result<Option<Object<NodeInvitation>>, Refusal> {
        get::<NodeInvitation>(self.store.as_ref(), &invitation_reference(name), Consistency::Linearizable)
            .await
            .map(|found| found.filter(|invitation| !invitation.metadata.is_deleting))
            .map_err(|error| unavailable(&error))
    }

    async fn retire(&self, name: &ObjectName) {
        let _ =
            apply::<NodeInvitation>(self.store.as_ref(), &invitation_reference(name), Change::Delete).await;
    }

    async fn count_attempt(&self, name: &ObjectName) -> Result<u32, Refusal> {
        let updated =
            update_status::<NodeInvitation>(self.store.as_ref(), &invitation_reference(name), |current| {
                let mut status = current.status.clone();
                status.attempts += 1;
                Some(status)
            })
            .await
            .map_err(|error| unavailable(&error))?;
        Ok(updated.status.attempts)
    }

    async fn cluster_name(&self) -> String {
        let reference = ObjectReference::of::<ClusterAuthority>(None, cluster_authority_name());
        get::<ClusterAuthority>(self.store.as_ref(), &reference, Consistency::Stale)
            .await
            .ok()
            .flatten()
            .map(|authority| authority.specification.cluster_name)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| String::from("this cluster"))
    }

    async fn proposed_name(&self) -> String {
        let taken: Vec<String> = list::<Node>(self.store.as_ref(), None, Consistency::Stale)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|node| node.metadata.name.to_string())
            .collect();
        (1..=MAXIMUM_NODES)
            .map(|number| format!("{NAME_PREFIX}{number}"))
            .find(|name| !taken.contains(name))
            .unwrap_or_default()
    }

    async fn exchange(&self, request: ExchangeRequest) -> Response {
        let Ok(name) = ObjectName::new(request.invitation.to_ascii_lowercase()) else {
            return refused(StatusCode::NOT_FOUND, "the cluster knows no such join code");
        };
        let invitation = match self.invitation(&name).await {
            Ok(Some(invitation)) => invitation,
            Ok(None) => return refused(StatusCode::NOT_FOUND, "the cluster knows no such join code"),
            Err(refusal) => return refusal.into_response(),
        };
        let now = self.clock.now();
        if !invitation.specification.is_usable_at(now) {
            return refused(StatusCode::GONE, "the join code has expired or was used already");
        }
        match self.count_attempt(&name).await {
            Ok(attempts) if attempts > MAXIMUM_ATTEMPTS => {
                self.retire(&name).await;
                return refused(
                    StatusCode::FORBIDDEN,
                    "the join code was tried too often and is replaced; ask for a new one",
                );
            }
            Ok(_) => {}
            Err(refusal) => return refusal.into_response(),
        }
        let Ok(password) = hex::decode(&invitation.specification.password_sha256) else {
            return refused(StatusCode::INTERNAL_SERVER_ERROR, "the invitation is damaged");
        };
        let (reply, key) = match cluster_exchange(&password, &request.message) {
            Ok(exchanged) => exchanged,
            Err(error) => return refused(StatusCode::BAD_REQUEST, &error.to_string()),
        };
        self.respond(name, &invitation.specification, reply, key).await
    }

    async fn respond(
        &self,
        name: ObjectName,
        invitation: &NodeInvitationSpecification,
        reply: String,
        key: SharedKey,
    ) -> Response {
        let minutes_left =
            u64::try_from((invitation.expires_at - self.clock.now()).whole_minutes()).unwrap_or(0);
        let details = InvitationDetails {
            cluster: self.cluster_name().await,
            roles: invitation.roles.iter().map(|role| role_name(*role).to_owned()).collect(),
            zone: invitation.zone.as_ref().map(ToString::to_string),
            proposed_name: self.proposed_name().await,
            minutes_left,
        };
        let sealed = match serde_json::to_vec(&details)
            .map_err(|error| error.to_string())
            .and_then(|plain| key.seal(&plain).map_err(|error| error.to_string()))
        {
            Ok(sealed) => sealed,
            Err(error) => return refused(StatusCode::INTERNAL_SERVER_ERROR, &error),
        };
        let confirmation = key.confirmation(Side::Cluster);
        let session = format!("{}", uuid::Uuid::new_v4().simple());
        let mut sessions = self.sessions();
        sessions.retain(|_, kept| kept.started.elapsed() < SESSION_LIFETIME);
        sessions.insert(
            session.clone(),
            Session {
                key,
                invitation: name,
                roles: invitation.roles.clone(),
                zone: invitation.zone.clone(),
                started: Instant::now(),
            },
        );
        Json(ExchangeResponse { session, message: reply, confirmation, details: sealed }).into_response()
    }

    async fn consume(&self, name: &ObjectName, node: &NodeName) -> Result<(), Refusal> {
        let Some(invitation) = self.invitation(name).await? else {
            return Err(Refusal(
                StatusCode::GONE,
                String::from("the join code was used or replaced meanwhile"),
            ));
        };
        if !invitation.specification.is_usable_at(self.clock.now()) {
            return Err(Refusal(
                StatusCode::GONE,
                String::from("the join code has expired or was used already"),
            ));
        }
        let store = self.store.as_ref();
        let reference = invitation_reference(name);
        let joined = node.clone();
        update_status::<NodeInvitation>(store, &reference, move |current| {
            let mut status = current.status.clone();
            status.joined.push(joined.clone());
            Some(status)
        })
        .await
        .map_err(|error| unavailable(&error))?;
        let remaining = invitation.specification.uses - 1;
        if remaining == 0 {
            self.retire(name).await;
            return Ok(());
        }
        let specification =
            NodeInvitationSpecification { uses: remaining, ..invitation.specification.clone() };
        let change = Change::UpdateSpecification {
            expected_generation: Some(invitation.metadata.generation),
            specification,
        };
        apply::<NodeInvitation>(store, &reference, change)
            .await
            .map(drop)
            .map_err(|error| unavailable(&error))
    }

    async fn authority(&self) -> Result<CertificateAuthority, Refusal> {
        let reference = ObjectReference::of::<ClusterAuthority>(None, cluster_authority_name());
        match get::<ClusterAuthority>(self.store.as_ref(), &reference, Consistency::Linearizable).await {
            Ok(Some(authority)) => Ok(CertificateAuthority {
                certificate_pem: authority.specification.certificate_pem,
                private_key_pem: authority.specification.private_key_pem,
            }),
            Ok(None) => Err(Refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                String::from("the cluster keeps no certificate authority yet"),
            )),
            Err(error) => Err(unavailable(&error)),
        }
    }

    async fn finish(&self, request: FinishRequest) -> Response {
        let Some(session) = self.sessions().remove(&request.session) else {
            return refused(StatusCode::NOT_FOUND, "the join exchange expired; start again");
        };
        if session.key.check_confirmation(Side::Node, &request.confirmation).is_err() {
            return refused(StatusCode::FORBIDDEN, "the machine does not know the join code");
        }
        let join: JoinRequest = match session
            .key
            .open(&request.request)
            .ok()
            .and_then(|plain| serde_json::from_slice(&plain).ok())
        {
            Some(join) => join,
            None => return refused(StatusCode::BAD_REQUEST, "the join request cannot be read"),
        };
        let node_reference = ObjectReference::of::<Node>(
            None,
            ObjectName::new(join.name.as_str()).unwrap_or_else(|_| unreachable!()),
        );
        if matches!(
            get::<Node>(self.store.as_ref(), &node_reference, Consistency::Linearizable).await,
            Ok(Some(_))
        ) {
            return refused(StatusCode::CONFLICT, "a node with this name is in the cluster already");
        }
        let authority = match self.authority().await {
            Ok(authority) => authority,
            Err(refusal) => return refusal.into_response(),
        };
        if let Err(refusal) = self.consume(&session.invitation, &join.name).await {
            return refusal.into_response();
        }
        let member = Member {
            node: join.name.clone(),
            roles: session.roles.clone(),
            zone: session.zone.clone(),
            underlay: join.underlay,
            management: None,
            storage: None,
        };
        let credentials = match MemberCredentials::issue(&authority, &member) {
            Ok(credentials) => credentials,
            Err(error) => return refused(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
        };
        let configuration = node_configuration(&member, &self.cluster, credentials, Vec::new());
        let sealed = serde_yaml_ng::to_string(&configuration)
            .map_err(|error| error.to_string())
            .and_then(|plain| session.key.seal(plain.as_bytes()).map_err(|error| error.to_string()));
        match sealed {
            Ok(configuration) => {
                tracing::info!(node = %join.name, invitation = %session.invitation, "a machine joined the cluster with a code");
                Json(FinishResponse { configuration }).into_response()
            }
            Err(error) => refused(StatusCode::INTERNAL_SERVER_ERROR, &error),
        }
    }
}

pub fn join_router(service: Arc<JoinService>) -> Router {
    let finishing = Arc::clone(&service);
    Router::new()
        .route(
            EXCHANGE_PATH,
            post(move |Json(request): Json<ExchangeRequest>| {
                let service = Arc::clone(&service);
                async move { service.exchange(request).await }
            }),
        )
        .route(
            FINISH_PATH,
            post(move |Json(request): Json<FinishRequest>| {
                let service = Arc::clone(&finishing);
                async move { service.finish(request).await }
            }),
        )
        .with_state(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_join_request_reads_back() {
        let request = JoinRequest {
            name: NodeName::new("node-2").unwrap(),
            underlay: UnderlayConfiguration::on_interface("eth0", "10.0.0.12/24".parse().unwrap()),
        };
        let text = serde_json::to_string(&request).unwrap();
        assert_eq!(serde_json::from_str::<JoinRequest>(&text).unwrap(), request);
    }
}
