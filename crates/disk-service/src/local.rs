use std::path::Path;
use std::sync::Arc;

use amafu_domain::kinds::block_device::DiskId;
use amafu_domain::{ObjectId, ObjectName};
use amafu_interfaces::{ActionError, DiskAvailability, ExternalTool, LocalDisks, ProbedDisk};

use crate::label::{self, DiskLabel};
use crate::probe::{Availability, SystemPaths, probe};
use crate::smart::SmartReader;

pub struct SystemDisks {
    paths: SystemPaths,
    smart: Arc<SmartReader>,
}

impl SystemDisks {
    #[must_use]
    pub fn new(smartctl: Option<ExternalTool>) -> Self {
        Self { paths: SystemPaths::default(), smart: Arc::new(SmartReader::new(smartctl)) }
    }
}

fn availability_of(found: Availability) -> DiskAvailability {
    match found {
        Availability::Available => DiskAvailability::Available,
        Availability::Unavailable { reason } => DiskAvailability::Unavailable { reason },
        Availability::Labelled(label) => DiskAvailability::Claimed {
            backend: label.backend,
            backend_id: label.backend_id,
            disk: label.disk,
        },
    }
}

fn failure(error: impl std::fmt::Display) -> ActionError {
    ActionError::retryable(error.to_string())
}

#[async_trait::async_trait]
impl LocalDisks for SystemDisks {
    async fn probe(&self) -> Result<Vec<ProbedDisk>, ActionError> {
        let (paths, smart) = (self.paths.clone(), Arc::clone(&self.smart));
        tokio::task::spawn_blocking(move || {
            probe(&paths).map(|found| {
                found
                    .into_iter()
                    .map(|device| ProbedDisk {
                        health: smart.health(&device.stable_path),
                        stable_path: device.stable_path,
                        size_bytes: device.size_bytes,
                        model: device.model,
                        serial: device.serial,
                        is_rotational: device.is_rotational,
                        availability: availability_of(device.availability),
                    })
                    .collect::<Vec<_>>()
            })
        })
        .await
        .map_err(failure)?
        .map_err(failure)
    }

    async fn claim(
        &self,
        stable_path: &str,
        backend: &ObjectName,
        backend_id: ObjectId,
    ) -> Result<DiskId, ActionError> {
        let path = stable_path.to_owned();
        let label = DiskLabel::new(backend.clone(), backend_id);
        let disk = label.disk;
        tokio::task::spawn_blocking(move || {
            let device = Path::new(&path);
            if label::read_label(device)?.is_some() {
                return Err(label::LabelError::Damaged);
            }
            label::write_label(device, &label)
        })
        .await
        .map_err(failure)?
        .map_err(failure)?;
        Ok(disk)
    }

    async fn erase(&self, stable_path: &str) -> Result<(), ActionError> {
        let path = stable_path.to_owned();
        tokio::task::spawn_blocking(move || erase_whole_disk(Path::new(&path)))
            .await
            .map_err(failure)?
            .map_err(|error| ActionError::retryable(format!("erasing {stable_path} failed: {error}")))
    }

    async fn release(&self, stable_path: &str) -> Result<(), ActionError> {
        let path = stable_path.to_owned();
        tokio::task::spawn_blocking(move || label::erase_label(Path::new(&path)))
            .await
            .map_err(failure)?
            .map_err(failure)
    }
}

const ERASE_CHUNK: u64 = 1 << 30;

fn erase_whole_disk(device: &Path) -> std::io::Result<()> {
    use rustix::fs::{FallocateFlags, fallocate};
    let file = std::fs::OpenOptions::new().write(true).open(device)?;
    let size = crate::extents::space_of(device, &file);
    let mut offset = 0;
    while offset < size {
        let length = ERASE_CHUNK.min(size - offset);
        fallocate(&file, FallocateFlags::PUNCH_HOLE | FallocateFlags::KEEP_SIZE, offset, length)?;
        offset += length;
    }
    file.sync_all()
}
