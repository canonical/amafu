use amafu_domain::kinds::block_device::{DiskHealth, DiskId};
use amafu_domain::{ObjectId, ObjectName};

use crate::error::ActionError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskAvailability {
    Available,
    Unavailable { reason: String },
    Claimed { backend: ObjectName, backend_id: ObjectId, disk: DiskId },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbedDisk {
    pub stable_path: String,
    pub size_bytes: u64,
    pub model: String,
    pub serial: String,
    pub is_rotational: bool,
    pub availability: DiskAvailability,
    pub health: Option<DiskHealth>,
}

#[async_trait::async_trait]
pub trait LocalDisks: Send + Sync {
    async fn probe(&self) -> Result<Vec<ProbedDisk>, ActionError>;

    async fn claim(
        &self,
        stable_path: &str,
        backend: &ObjectName,
        backend_id: ObjectId,
    ) -> Result<DiskId, ActionError>;

    async fn release(&self, stable_path: &str) -> Result<(), ActionError>;

    async fn erase(&self, stable_path: &str) -> Result<(), ActionError>;
}
