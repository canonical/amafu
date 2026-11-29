use std::path::PathBuf;
use std::sync::Arc;

use amafu_api::node_identity::{NodeAuthenticator, PeerCertificate};
use amafu_domain::ObjectId;
use amafu_domain::kinds::node::NodeRole;
use amafu_interfaces::{CONSOLE_BYTES_AT_MOST, LOG_LINES_AT_MOST, LogQuery, VmConsole};
use axum::extract::{Path, Query, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::Deserialize;

pub const LOG_PATH: &str = "/v1/log";
pub const CONSOLE_PATH: &str = "/v1/consoles/{vm}";

pub type ConsolePaths = Arc<dyn Fn(&ObjectId) -> PathBuf + Send + Sync>;

#[derive(Clone)]
pub struct InspectionState {
    pub journal_directory: PathBuf,
    pub consoles: ConsolePaths,
    pub authenticator: Arc<NodeAuthenticator>,
}

#[derive(Debug, Deserialize)]
struct ConsoleQuery {
    bytes: u64,
}

pub fn inspection_router(state: InspectionState) -> Router {
    Router::new()
        .route(LOG_PATH, get(log))
        .route(CONSOLE_PATH, get(console))
        .layer(middleware::from_fn_with_state(state.clone(), only_core_members))
        .with_state(state)
}

async fn only_core_members(
    State(state): State<InspectionState>,
    Extension(peer): Extension<PeerCertificate>,
    request: Request,
    next: Next,
) -> Response {
    match state.authenticator.authenticate(&peer, time::OffsetDateTime::now_utc()).await {
        Ok(caller) if caller.roles.contains(&NodeRole::Core) => next.run(request).await,
        Ok(caller) => {
            (StatusCode::FORBIDDEN, format!("{} is not a core member", caller.name)).into_response()
        }
        Err(refusal) => (StatusCode::UNAUTHORIZED, refusal.to_string()).into_response(),
    }
}

fn unreadable(error: impl std::fmt::Display) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
}

async fn log(State(state): State<InspectionState>, Query(query): Query<LogQuery>) -> Response {
    let query = LogQuery { lines: query.lines.min(LOG_LINES_AT_MOST), ..query };
    let directory = state.journal_directory.clone();
    match tokio::task::spawn_blocking(move || crate::journal::read(&directory, &query)).await {
        Ok(Ok(log)) => Json(log).into_response(),
        Ok(Err(error)) => unreadable(error),
        Err(error) => unreadable(error),
    }
}

async fn console(
    State(state): State<InspectionState>,
    Path(vm): Path<ObjectId>,
    Query(query): Query<ConsoleQuery>,
) -> Response {
    let path = (state.consoles)(&vm);
    let bytes = query.bytes.min(CONSOLE_BYTES_AT_MOST);
    match tokio::task::spawn_blocking(move || crate::journal::read_console(&path, bytes)).await {
        Ok(Ok(text)) => Json(VmConsole { text }).into_response(),
        Ok(Err(error)) => unreadable(error),
        Err(error) => unreadable(error),
    }
}
