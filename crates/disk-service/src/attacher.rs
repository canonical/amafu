use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use amafu_domain::kinds::storage_placement::{StoragePlacement, StoragePlacementSpecification};
use amafu_domain::{NodeName, ObjectName, ObjectReference};
use amafu_interfaces::objects::get;
use amafu_interfaces::{ActionError, AttachTarget, Consistency, StorageProtocol, Store, VolumeAttacher};
use uuid::Uuid;

use crate::device::{DeviceState, VOLUME_DEVICE_COMMAND, VolumeDevice};
use crate::transport::NodeIdentity;

const READY_WITHIN: Duration = Duration::from_secs(30);
const STOPPED_WITHIN: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(100);

pub struct DistributedAttacher {
    executable: PathBuf,
    state_directory: PathBuf,
    node: NodeName,
    identity: NodeIdentity,
    store: Arc<dyn Store>,
}

fn failure(reason: impl std::fmt::Display) -> ActionError {
    ActionError::retryable(reason.to_string())
}

fn is_running(process_id: u32) -> bool {
    std::fs::read(format!("/proc/{process_id}/cmdline")).is_ok_and(|command_line| {
        command_line.split(|byte| *byte == 0).any(|word| word == VOLUME_DEVICE_COMMAND.as_bytes())
    })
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
    ) -> Self {
        Self { executable, state_directory, node, identity, store }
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
        let reference = ObjectReference::of::<StoragePlacement>(None, name);
        get::<StoragePlacement>(self.store.as_ref(), &reference, Consistency::Linearizable)
            .await?
            .map(|placement| placement.specification)
            .ok_or_else(|| failure(format!("{backend} has no placement yet")))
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
        let AttachTarget::Distributed { backend, volume, size_bytes } = target else {
            return Err(ActionError::invalid("the target does not suit this attacher"));
        };
        let volume: Uuid = volume.parse().map_err(failure)?;
        if let Some(state) = self.running_state(volume) {
            return Ok(state.device);
        }
        let placement = self.placement(backend).await?;
        let seeds = placement
            .disks
            .values()
            .filter_map(|placed| placed.address.map(|address| (placed.node.clone(), address)))
            .collect();
        let device = VolumeDevice {
            backend: backend.clone(),
            volume,
            size_bytes: *size_bytes,
            node: self.node.clone(),
            identity: self.identity.clone(),
            seeds,
            state_file: self.state_file(volume),
        };
        self.start(&device)?;
        let deadline = tokio::time::Instant::now() + READY_WITHIN;
        while tokio::time::Instant::now() < deadline {
            if let Some(state) = self.running_state(volume) {
                tracing::info!(%volume, device = %state.device.display(), "attached a distributed volume");
                return Ok(state.device);
            }
            tokio::time::sleep(POLL).await;
        }
        Err(failure(format!("the device for volume {volume} did not appear")))
    }

    async fn detach(&self, target: &AttachTarget) -> Result<(), ActionError> {
        let AttachTarget::Distributed { volume, .. } = target else {
            return Err(ActionError::invalid("the target does not suit this attacher"));
        };
        let volume: Uuid = volume.parse().map_err(failure)?;
        let Some(state) = read_state(&self.state_file(volume)).filter(|state| is_running(state.process_id))
        else {
            let _ = std::fs::remove_file(self.state_file(volume));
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
        let _ = std::fs::remove_file(self.state_file(volume));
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
                };
                (target, state.device)
            })
            .collect())
    }
}
