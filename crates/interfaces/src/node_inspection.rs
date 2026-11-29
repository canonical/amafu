use std::net::Ipv4Addr;

use amafu_domain::{NodeName, ObjectId};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::ActionError;

pub const NODE_INSPECTION_PORT: u16 = 7449;
pub const LOG_LINES_AT_MOST: u32 = 10_000;
pub const CONSOLE_BYTES_AT_MOST: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeEndpoint {
    pub name: NodeName,
    pub address: Ipv4Addr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogQuery {
    pub lines: u32,
    #[serde(default, with = "time::serde::rfc3339::option", skip_serializing_if = "Option::is_none")]
    pub since: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeLog {
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmConsole {
    pub text: String,
}

#[async_trait::async_trait]
pub trait NodeInspector: Send + Sync {
    async fn log(&self, node: &NodeEndpoint, query: &LogQuery) -> Result<NodeLog, ActionError>;

    async fn console(&self, node: &NodeEndpoint, vm: ObjectId, bytes: u64) -> Result<VmConsole, ActionError>;
}

pub struct NoNodeInspector;

#[async_trait::async_trait]
impl NodeInspector for NoNodeInspector {
    async fn log(&self, _node: &NodeEndpoint, _query: &LogQuery) -> Result<NodeLog, ActionError> {
        Err(ActionError::retryable("nodes cannot be inspected from this API server"))
    }

    async fn console(
        &self,
        _node: &NodeEndpoint,
        _vm: ObjectId,
        _bytes: u64,
    ) -> Result<VmConsole, ActionError> {
        Err(ActionError::retryable("nodes cannot be inspected from this API server"))
    }
}
