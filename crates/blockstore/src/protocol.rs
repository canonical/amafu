use amafu_domain::kinds::block_device::DiskId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::extent::ExtentAddress;
use crate::recovery::FrozenCopy;
use crate::rules::{Refusal, Stamp};

pub const DISK_SERVICE_PORT: u16 = 7448;
pub const BULK_TRANSFER_PORT: u16 = 7450;

#[must_use]
pub fn port_for(path: &str) -> u16 {
    if path == paths::WHOLE_EXTENT || path == paths::FETCH { BULK_TRANSFER_PORT } else { DISK_SERVICE_PORT }
}
pub const REQUEST_HEADER: &str = "x-amafu-extent-request";
pub const VERSION_HEADER: &str = "x-amafu-extent-version";
pub const PROTOCOL_HEADER: &str = "x-amafu-disk-protocol";
pub const PROTOCOL_VERSION: u32 = 1;
pub const OLDEST_PROTOCOL_VERSION: u32 = 1;

#[must_use]
pub fn speaks(version: Option<u32>) -> bool {
    (OLDEST_PROTOCOL_VERSION..=PROTOCOL_VERSION).contains(&version.unwrap_or(1))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientWrite {
    pub stamp: Stamp,
    pub extent: ExtentAddress,
    pub offset: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub generation: u64,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(value: &u64) -> bool {
    *value == 0
}

pub const ABSENT_HEADER: &str = "x-amafu-extent-absent";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    pub version: u64,
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientDiscard {
    pub stamp: Stamp,
    pub extent: ExtentAddress,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientRead {
    pub stamp: Stamp,
    pub extent: ExtentAddress,
    pub offset: u64,
    pub length: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub as_of: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplicatedWrite {
    pub stamp: Stamp,
    pub sender: DiskId,
    pub extent: ExtentAddress,
    pub offset: u64,
    pub version: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WholeExtent {
    pub stamp: Stamp,
    pub sender: DiskId,
    pub extent: ExtentAddress,
    pub version: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub label: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_frozen: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchExtent {
    pub stamp: Stamp,
    pub sender: DiskId,
    pub extent: ExtentAddress,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupInventory {
    pub stamp: Stamp,
    pub sender: DiskId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteExtents {
    pub stamp: Stamp,
    pub sender: DiskId,
    pub extents: Vec<ExtentAddress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tombstone: Option<Tombstone>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frozen: Vec<FrozenCopy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ping {
    pub sender: DiskId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adopt {
    pub group: u32,
    pub epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgetVolume {
    pub volume: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InventoryEntry {
    pub extent: ExtentAddress,
    pub version: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub label: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frozen: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum Outcome {
    Done,
    Refused(Refusal),
}

pub mod paths {
    pub const CLIENT_WRITE: &str = "/v1/extents/write";
    pub const CLIENT_READ: &str = "/v1/extents/read";
    pub const CLIENT_DISCARD: &str = "/v1/extents/discard";
    pub const REPLICATE: &str = "/v1/extents/replicate";
    pub const WHOLE_EXTENT: &str = "/v1/extents/whole";
    pub const INVENTORY: &str = "/v1/groups/inventory";
    pub const DELETE: &str = "/v1/extents/delete";
    pub const ADOPT: &str = "/v1/groups/adopt";
    pub const FORGET_VOLUME: &str = "/v1/volumes/forget";
    pub const FETCH: &str = "/v1/extents/fetch";
    pub const PLACEMENT: &str = "/v1/placement";
    pub const PING: &str = "/v1/disks/ping";
}
