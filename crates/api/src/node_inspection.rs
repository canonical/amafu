use amafu_domain::access::Verb;
use amafu_domain::kinds::node::Node;
use amafu_domain::kinds::vm::Vm;
use amafu_domain::registry::KindDescriptor;
use amafu_domain::{NodeName, Object, ObjectName, ObjectReference, Resource};
use amafu_interfaces::objects::get;
use amafu_interfaces::{
    ActionError, CONSOLE_BYTES_AT_MOST, Consistency, LOG_LINES_AT_MOST, LogQuery, NodeEndpoint,
};
use axum::extract::Query;
use http::{StatusCode, Uri};
use serde::Deserialize;
use time::OffsetDateTime;

use crate::handlers::{ApiError, ApiSuccess, Operation};
use crate::request_chain::RequestContext;
use crate::routes::ApiState;
use crate::wire::ErrorCode;

const DEFAULT_LOG_LINES: u32 = 200;
const DEFAULT_CONSOLE_BYTES: u64 = 64 * 1024;

#[derive(Debug, Default, Deserialize)]
struct LogParameters {
    lines: Option<u32>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    since: Option<OffsetDateTime>,
}

#[derive(Debug, Default, Deserialize)]
struct ConsoleParameters {
    bytes: Option<u64>,
}

fn parameters<T: serde::de::DeserializeOwned + Default>(
    operation: &Operation,
    target: &Uri,
) -> Result<T, ApiError> {
    Query::<T>::try_from_uri(target)
        .map(|query| query.0)
        .map_err(|error| operation.error(StatusCode::BAD_REQUEST, ErrorCode::Malformed, error.to_string()))
}

async fn found<R: Resource>(state: &ApiState, operation: &Operation) -> Result<Object<R>, ApiError> {
    let reference: ObjectReference = operation.reference()?;
    get::<R>(state.store.as_ref(), &reference, Consistency::Linearizable)
        .await
        .map_err(|error| operation.store_error(error))?
        .ok_or_else(|| {
            operation.error(
                StatusCode::NOT_FOUND,
                ErrorCode::NotFound,
                format!("no {} named {}", R::KIND, reference.name),
            )
        })
}

fn endpoint(operation: &Operation, node: &Object<Node>) -> Result<NodeEndpoint, ApiError> {
    let address = node.status.underlay_address.ok_or_else(|| {
        operation.error(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            format!("{} has not reported its address yet", node.metadata.name),
        )
    })?;
    let name = NodeName::new(node.metadata.name.as_str()).map_err(|error| {
        operation.error(StatusCode::INTERNAL_SERVER_ERROR, ErrorCode::Internal, error.to_string())
    })?;
    Ok(NodeEndpoint { name, address })
}

fn unreachable(operation: &Operation, error: &ActionError) -> ApiError {
    operation.error(StatusCode::BAD_GATEWAY, ErrorCode::Unavailable, error.to_string())
}

pub async fn node_log(
    state: ApiState,
    context: RequestContext,
    target: Uri,
    name: String,
) -> Result<ApiSuccess, ApiError> {
    let operation = Operation::new(KindDescriptor::of::<Node>(), Verb::Update, context, &target, Some(name))?;
    operation.authorize()?;
    let wanted: LogParameters = parameters(&operation, &target)?;
    let node = found::<Node>(&state, &operation).await?;
    let query = LogQuery {
        lines: wanted.lines.unwrap_or(DEFAULT_LOG_LINES).min(LOG_LINES_AT_MOST),
        since: wanted.since,
    };
    let log = state
        .inspector
        .log(&endpoint(&operation, &node)?, &query)
        .await
        .map_err(|error| unreachable(&operation, &error))?;
    operation.json(StatusCode::OK, &log)
}

pub async fn vm_console(
    state: ApiState,
    context: RequestContext,
    target: Uri,
    name: String,
) -> Result<ApiSuccess, ApiError> {
    let operation = Operation::new(KindDescriptor::of::<Vm>(), Verb::Update, context, &target, Some(name))?;
    operation.authorize()?;
    let wanted: ConsoleParameters = parameters(&operation, &target)?;
    let vm = found::<Vm>(&state, &operation).await?;
    let node_name = vm.status.node.clone().ok_or_else(|| {
        operation.error(
            StatusCode::CONFLICT,
            ErrorCode::Conflict,
            format!("{} is not on a node", vm.metadata.name),
        )
    })?;
    let node_reference = ObjectReference::of::<Node>(None, ObjectName::from(&node_name));
    let node = get::<Node>(state.store.as_ref(), &node_reference, Consistency::Linearizable)
        .await
        .map_err(|error| operation.store_error(error))?
        .ok_or_else(|| {
            operation.error(
                StatusCode::CONFLICT,
                ErrorCode::Conflict,
                format!("{node_name} is not a known node"),
            )
        })?;
    let bytes = wanted.bytes.unwrap_or(DEFAULT_CONSOLE_BYTES).min(CONSOLE_BYTES_AT_MOST);
    let console = state
        .inspector
        .console(&endpoint(&operation, &node)?, vm.metadata.id, bytes)
        .await
        .map_err(|error| unreachable(&operation, &error))?;
    operation.json(StatusCode::OK, &console)
}
