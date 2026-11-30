use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use amafu_domain::kinds::storage_placement::StoragePlacementSpecification;
use amafu_domain::kinds::volume::{VolumeBase, VolumeQos};
use amafu_domain::{NodeName, ObjectName};
use amafu_interfaces::placements::read_placement;
use amafu_interfaces::{ActionError, AttachTarget, StorageProtocol, Store, VolumeAttacher};
use uuid::Uuid;

use crate::device::{
    DeviceState, HandedKey, LimitsRecord, VOLUME_DEVICE_COMMAND, VolumeDevice, limits_file, record_state,
};
use crate::encryption::key_encryption_key;
use crate::transport::NodeIdentity;
use libublk::ctrl::UblkCtrl;

const READY_WITHIN: Duration = Duration::from_secs(30);
const STOPPED_WITHIN: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(100);

pub struct DistributedAttacher {
    executable: PathBuf,
    state_directory: PathBuf,
    node: NodeName,
    identity: NodeIdentity,
    store: Arc<dyn Store>,
    cgroup_of: fn(Uuid) -> PathBuf,
}

struct Launch {
    size_bytes: u64,
    qos: Option<VolumeQos>,
    wrapped_key: Option<String>,
    generation: u64,
    bases: Vec<VolumeBase>,
}

fn failure(reason: impl std::fmt::Display) -> ActionError {
    ActionError::retryable(reason.to_string())
}

fn is_running(process_id: u32) -> bool {
    std::fs::read(format!("/proc/{process_id}/cmdline")).is_ok_and(|command_line| {
        command_line.split(|byte| *byte == 0).any(|word| word == VOLUME_DEVICE_COMMAND.as_bytes())
    })
}

#[must_use]
pub fn device_to_take_over(state: &DeviceState, is_running: bool, device_exists: bool) -> Option<i32> {
    (!is_running && device_exists).then_some(state.device_id).flatten()
}

fn crashed_device(state: &DeviceState) -> Option<i32> {
    device_to_take_over(state, is_running(state.process_id), state.device.exists())
}

fn read_state(path: &Path) -> Option<DeviceState> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

impl DistributedAttacher {
    #[must_use]
    pub fn new(
        executable: PathBuf,
        state_directory: PathBuf,
        node: NodeName,
        identity: NodeIdentity,
        store: Arc<dyn Store>,
        cgroup_of: fn(Uuid) -> PathBuf,
    ) -> Self {
        Self { executable, state_directory, node, identity, store, cgroup_of }
    }

    fn forget(&self, volume: Uuid) {
        let _ = std::fs::remove_file(self.state_file(volume));
        let _ = std::fs::remove_file(limits_file(&self.state_file(volume)));
        let _ = std::fs::remove_dir((self.cgroup_of)(volume));
    }

    fn state_file(&self, volume: Uuid) -> PathBuf {
        self.state_directory.join(format!("{volume}.json"))
    }

    fn running_state(&self, volume: Uuid) -> Option<DeviceState> {
        read_state(&self.state_file(volume))
            .filter(|state| is_running(state.process_id) && state.device.exists())
    }

    async fn placement(&self, backend: &str) -> Result<StoragePlacementSpecification, ActionError> {
        let name = ObjectName::new(backend).map_err(failure)?;
        read_placement(self.store.as_ref(), &name)
            .await?
            .map(|stored| stored.specification)
            .ok_or_else(|| failure(format!("{backend} has no placement yet")))
    }

    async fn launch(
        &self,
        backend: &str,
        volume: Uuid,
        launch: Launch,
        recover_device: Option<i32>,
    ) -> Result<PathBuf, ActionError> {
        let key = match &launch.wrapped_key {
            Some(wrapped) => {
                let key_encryption_key = key_encryption_key(self.store.as_ref()).await?;
                let key =
                    key_encryption_key.unwrap(&volume.to_string(), wrapped).map_err(ActionError::fatal)?;
                Some(HandedKey(key.hexadecimal()))
            }
            None => None,
        };
        let placement = self.placement(backend).await?;
        let seeds = placement
            .disks
            .values()
            .filter_map(|placed| placed.address.map(|address| (placed.node.clone(), address)))
            .collect();
        let device = VolumeDevice {
            backend: backend.to_owned(),
            volume,
            size_bytes: launch.size_bytes,
            node: self.node.clone(),
            identity: self.identity.clone(),
            seeds,
            state_file: self.state_file(volume),
            recover_device,
            qos: launch.qos,
            wrapped_key: launch.wrapped_key,
            key,
            generation: launch.generation,
            bases: launch.bases,
        };
        self.start(&device)?;
        let deadline = tokio::time::Instant::now() + READY_WITHIN;
        while tokio::time::Instant::now() < deadline {
            if let Some(state) = self.running_state(volume) {
                match recover_device {
                    Some(id) => tracing::warn!(%volume, id, "took over a volume device whose process ended"),
                    None => {
                        tracing::info!(%volume, device = %state.device.display(), "attached a distributed volume");
                    }
                }
                return Ok(state.device);
            }
            tokio::time::sleep(POLL).await;
        }
        Err(failure(format!("the device for volume {volume} did not appear")))
    }

    pub async fn recover_crashed(&self) {
        let Ok(entries) = std::fs::read_dir(&self.state_directory) else {
            return;
        };
        for state in entries.flatten().filter_map(|entry| read_state(&entry.path())) {
            let Some(id) = crashed_device(&state) else {
                continue;
            };
            let launch = Launch {
                size_bytes: state.size_bytes,
                qos: state.qos,
                wrapped_key: state.wrapped_key.clone(),
                generation: state.generation,
                bases: state.bases.clone(),
            };
            if let Err(error) = self.launch(&state.backend, state.volume, launch, Some(id)).await {
                tracing::error!(%error, volume = %state.volume, "a volume device whose process ended cannot be taken over");
            }
        }
    }

    fn start(&self, device: &VolumeDevice) -> Result<(), ActionError> {
        std::fs::create_dir_all(&self.state_directory).map_err(failure)?;
        let mut child = Command::new(&self.executable)
            .arg(VOLUME_DEVICE_COMMAND)
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|error| failure(format!("starting the volume device failed: {error}")))?;
        let hand_over = serde_json::to_vec(device).map_err(failure)?;
        child
            .stdin
            .take()
            .ok_or_else(|| failure("the volume device has no input"))?
            .write_all(&hand_over)
            .map_err(failure)?;
        std::thread::spawn(move || child.wait());
        Ok(())
    }
}

#[async_trait::async_trait]
impl VolumeAttacher for DistributedAttacher {
    fn protocol(&self) -> StorageProtocol {
        StorageProtocol::Distributed
    }

    async fn attach(&self, target: &AttachTarget) -> Result<PathBuf, ActionError> {
        let AttachTarget::Distributed { backend, volume, size_bytes, qos, wrapped_key, generation, bases } =
            target
        else {
            return Err(ActionError::invalid("the target does not suit this attacher"));
        };
        let volume: Uuid = volume.parse().map_err(failure)?;
        if let Some(state) = self.running_state(volume) {
            return Ok(state.device);
        }
        let crashed = read_state(&self.state_file(volume)).as_ref().and_then(crashed_device);
        let launch = Launch {
            size_bytes: *size_bytes,
            qos: *qos,
            wrapped_key: wrapped_key.clone(),
            generation: *generation,
            bases: bases.clone(),
        };
        self.launch(backend, volume, launch, crashed).await
    }

    async fn detach(&self, target: &AttachTarget) -> Result<(), ActionError> {
        let AttachTarget::Distributed { volume, .. } = target else {
            return Err(ActionError::invalid("the target does not suit this attacher"));
        };
        let volume: Uuid = volume.parse().map_err(failure)?;
        let recorded = read_state(&self.state_file(volume));
        if let Some(id) = recorded.as_ref().and_then(crashed_device) {
            tokio::task::spawn_blocking(move || {
                UblkCtrl::new_simple(id).and_then(|crashed| crashed.del_dev())
            })
            .await
            .map_err(failure)?
            .map_err(|error| {
                failure(format!("removing the abandoned device of volume {volume} failed: {error}"))
            })?;
        }
        let Some(state) = recorded.filter(|state| is_running(state.process_id)) else {
            self.forget(volume);
            return Ok(());
        };
        let process = rustix::process::Pid::from_raw(i32::try_from(state.process_id).map_err(failure)?)
            .ok_or_else(|| failure("the device process has no valid id"))?;
        let _ = rustix::process::kill_process(process, rustix::process::Signal::TERM);
        let deadline = tokio::time::Instant::now() + STOPPED_WITHIN;
        while is_running(state.process_id) {
            if tokio::time::Instant::now() >= deadline {
                return Err(failure(format!("the device for volume {volume} did not stop")));
            }
            tokio::time::sleep(POLL).await;
        }
        self.forget(volume);
        Ok(())
    }

    async fn adjust(&self, target: &AttachTarget) -> Result<(), ActionError> {
        let AttachTarget::Distributed { volume, size_bytes, qos, generation, .. } = target else {
            return Err(ActionError::invalid("the target does not suit this attacher"));
        };
        let volume: Uuid = volume.parse().map_err(failure)?;
        let state = self
            .running_state(volume)
            .ok_or_else(|| failure(format!("the device for volume {volume} is not running")))?;
        if state.qos != *qos || state.generation < *generation {
            let limits = serde_json::to_vec(&LimitsRecord { limits: *qos, generation: *generation })
                .map_err(failure)?;
            std::fs::write(limits_file(&self.state_file(volume)), limits).map_err(failure)?;
        }
        if state.size_bytes >= *size_bytes {
            return Ok(());
        }
        let id = state.device_id.ok_or_else(|| failure("the device has no recorded id"))?;
        let size = *size_bytes;
        tokio::task::spawn_blocking(move || {
            UblkCtrl::new_simple(id).and_then(|device| device.update_size(size))
        })
        .await
        .map_err(failure)?
        .map_err(|error| failure(format!("growing the device for volume {volume} failed: {error}")))?;
        record_state(&self.state_file(volume), &DeviceState { size_bytes: size, ..state });
        tracing::info!(%volume, size_bytes = size, "an attached volume grew");
        Ok(())
    }

    async fn attached(&self) -> Result<Vec<(AttachTarget, PathBuf)>, ActionError> {
        let Ok(entries) = std::fs::read_dir(&self.state_directory) else {
            return Ok(Vec::new());
        };
        Ok(entries
            .flatten()
            .filter_map(|entry| read_state(&entry.path()))
            .filter(|state| is_running(state.process_id))
            .map(|state| {
                let target = AttachTarget::Distributed {
                    backend: state.backend,
                    volume: state.volume.to_string(),
                    size_bytes: state.size_bytes,
                    qos: state.qos,
                    wrapped_key: state.wrapped_key,
                    generation: state.generation,
                    bases: state.bases,
                };
                (target, state.device)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(device_id: Option<i32>) -> DeviceState {
        DeviceState {
            process_id: 1,
            device: PathBuf::from("/dev/ublkb3"),
            backend: String::from("pool"),
            volume: Uuid::nil(),
            size_bytes: 1 << 30,
            device_id,
            qos: None,
            wrapped_key: None,
            generation: 0,
            bases: Vec::new(),
        }
    }

    #[test]
    fn only_a_device_that_outlived_its_process_is_taken_over() {
        assert_eq!(device_to_take_over(&state(Some(3)), false, true), Some(3));
        assert_eq!(device_to_take_over(&state(Some(3)), false, false), None);
        assert_eq!(device_to_take_over(&state(Some(3)), true, true), None);
        assert_eq!(device_to_take_over(&state(None), false, true), None);
    }
}
