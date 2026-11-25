pub mod built_in;
pub mod ceph;
pub mod images;
pub mod local_disk;
pub mod management;
pub mod nfs;
pub mod nvme_tcp;
pub mod plugins;
pub mod qcow2;

pub use built_in::{BuiltInStorage, DistributedStorage};
pub use images::CachedImages;
