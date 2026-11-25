use std::path::Path;

use amafu_domain::kinds::block_device::DiskId;
use amafu_domain::{ObjectId, ObjectName};
use amafu_interfaces::{ActionError, DiskAvailability, LocalDisks, ProbedDisk};

use crate::label::{self, DiskLabel};
use crate::probe::{Availability, SystemPaths, probe};

#[derive(Default)]
pub struct SystemDisks {
    paths: SystemPaths,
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
        let paths = self.paths.clone();
        let found =
            tokio::task::spawn_blocking(move || probe(&paths)).await.map_err(failure)?.map_err(failure)?;
        Ok(found
            .into_iter()
            .map(|device| ProbedDisk {
                stable_path: device.stable_path,
                size_bytes: device.size_bytes,
                model: device.model,
                serial: device.serial,
                is_rotational: device.is_rotational,
                availability: availability_of(device.availability),
            })
            .collect())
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

    async fn release(&self, stable_path: &str) -> Result<(), ActionError> {
        let path = stable_path.to_owned();
        tokio::task::spawn_blocking(move || label::erase_label(Path::new(&path)))
            .await
            .map_err(failure)?
            .map_err(failure)
    }
}
