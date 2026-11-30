use std::net::SocketAddrV4;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use amafu_domain::NodeName;
use amafu_domain::kinds::volume::{VolumeBase, VolumeQos};
use libublk::ctrl::{UblkCtrl, UblkCtrlBuilder};
use libublk::helpers::IoBuf;
use libublk::io::{UblkDev, UblkQueue};
use libublk::uring_async::{ublk_reap_io_events_with_update_queue, ublk_wake_task};
use libublk::{BufDesc, UblkError, UblkFlags, with_task_io_ring, with_task_io_ring_mut};
use rustix::event::EventfdFlags;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::client::ExtentClient;
use crate::encryption::{BlockCipher, VolumeKey};
use crate::qos::VolumeLimiter;
use crate::transport::{NodeIdentity, StorageTransport};

pub const VOLUME_DEVICE_COMMAND: &str = "volume-device";
const QUEUES: u16 = 2;
const QUEUE_DEPTH: u16 = 64;
const IO_BUFFER_BYTES: u32 = 512 * 1024;
const LOGICAL_BLOCK_SHIFT: u8 = 12;
const SECTOR_SHIFT: u32 = 9;
const NO_SUCH_OPERATION: i32 = -22;
const INPUT_OUTPUT_ERROR: i32 = -5;
const NEW_DEVICE: i32 = -1;
const DISCARD_GRANULARITY: u32 = 4 * 1024 * 1024;
const LIMITS_CHECK: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeDevice {
    pub backend: String,
    pub volume: Uuid,
    pub size_bytes: u64,
    pub node: NodeName,
    pub identity: NodeIdentity,
    pub seeds: Vec<(NodeName, SocketAddrV4)>,
    pub state_file: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recover_device: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qos: Option<VolumeQos>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<HandedKey>,
    #[serde(default)]
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bases: Vec<VolumeBase>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HandedKey(pub String);

impl std::fmt::Debug for HandedKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("HandedKey").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceState {
    pub process_id: u32,
    pub device: PathBuf,
    pub backend: String,
    pub volume: Uuid,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qos: Option<VolumeQos>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_key: Option<String>,
    #[serde(default)]
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bases: Vec<VolumeBase>,
}

#[must_use]
pub fn limits_file(state_file: &Path) -> PathBuf {
    state_file.with_extension("limits")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitsRecord {
    pub limits: Option<VolumeQos>,
    #[serde(default)]
    pub generation: u64,
}

fn read_limits(path: &Path) -> Option<LimitsRecord> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn update_state(state_file: &Path, change: impl FnOnce(&mut DeviceState)) {
    let state: Option<DeviceState> =
        std::fs::read(state_file).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
    if let Some(mut state) = state {
        change(&mut state);
        record_state(state_file, &state);
    }
}

async fn follow_limits(
    limiter: Arc<VolumeLimiter>,
    client: Arc<ExtentClient>,
    barrier: Arc<tokio::sync::RwLock<()>>,
    state_file: PathBuf,
) {
    let mut checks = tokio::time::interval(LIMITS_CHECK);
    loop {
        checks.tick().await;
        let Some(LimitsRecord { limits, generation }) = read_limits(&limits_file(&state_file)) else {
            continue;
        };
        if limiter.limits() != limits {
            limiter.set(limits, std::time::Instant::now());
            update_state(&state_file, |state| state.qos = limits);
            tracing::info!(?limits, "the volume's limits changed");
        }
        if generation > client.generation() {
            let quiet = barrier.write().await;
            client.set_generation(generation);
            drop(quiet);
            update_state(&state_file, |state| state.generation = generation);
            tracing::info!(generation, "the volume moved to a new generation for a snapshot");
        }
    }
}

#[derive(Clone)]
struct Backing {
    client: Arc<ExtentClient>,
    runtime: tokio::runtime::Handle,
    volume: Uuid,
    limiter: Arc<VolumeLimiter>,
    cipher: Option<Arc<BlockCipher>>,
    barrier: Arc<tokio::sync::RwLock<()>>,
}

impl Backing {
    async fn handle(&self, queue: &UblkQueue<'_>, tag: u16, buffer: &mut IoBuf<u8>) -> i32 {
        let request = queue.get_iod(tag);
        let offset = request.start_sector << SECTOR_SHIFT;
        let length = u64::from(request.nr_sectors) << SECTOR_SHIFT;
        let bytes = usize::try_from(length).unwrap_or_default();
        let answered = i32::try_from(length).unwrap_or(INPUT_OUTPUT_ERROR);
        let operation = request.op_flags & 0xff;
        if operation != libublk::sys::UBLK_IO_OP_FLUSH {
            let moves_data =
                matches!(operation, libublk::sys::UBLK_IO_OP_READ | libublk::sys::UBLK_IO_OP_WRITE);
            let cost = if moves_data { length } else { 0 };
            let limiter = Arc::clone(&self.limiter);
            let _ = self.runtime.spawn(async move { limiter.admit(cost).await }).await;
        }
        match operation {
            libublk::sys::UBLK_IO_OP_READ => {
                let (client, volume) = (Arc::clone(&self.client), self.volume);
                match self.runtime.spawn(async move { client.read(volume, offset, length).await }).await {
                    Ok(Ok(data)) => {
                        let read = &mut buffer.as_mut_slice()[..bytes];
                        read.copy_from_slice(&data);
                        if let Some(cipher) = &self.cipher {
                            cipher.decrypt(read, offset);
                        }
                        answered
                    }
                    Ok(Err(failure)) => {
                        tracing::error!(%failure, offset, length, "a volume read failed");
                        INPUT_OUTPUT_ERROR
                    }
                    Err(_) => INPUT_OUTPUT_ERROR,
                }
            }
            libublk::sys::UBLK_IO_OP_WRITE => {
                let (client, volume) = (Arc::clone(&self.client), self.volume);
                let mut data = buffer.as_slice()[..bytes].to_vec();
                if let Some(cipher) = &self.cipher {
                    cipher.encrypt(&mut data, offset);
                }
                let barrier = Arc::clone(&self.barrier);
                let written = self.runtime.spawn(async move {
                    let _in_generation = barrier.read().await;
                    client.write(volume, offset, &data).await
                });
                match written.await {
                    Ok(Ok(())) => answered,
                    Ok(Err(failure)) => {
                        tracing::error!(%failure, offset, length, "a volume write failed");
                        INPUT_OUTPUT_ERROR
                    }
                    Err(_) => INPUT_OUTPUT_ERROR,
                }
            }
            libublk::sys::UBLK_IO_OP_DISCARD | libublk::sys::UBLK_IO_OP_WRITE_ZEROES => {
                let (client, volume) = (Arc::clone(&self.client), self.volume);
                let must_zero = operation == libublk::sys::UBLK_IO_OP_WRITE_ZEROES;
                match self
                    .runtime
                    .spawn({
                        let barrier = Arc::clone(&self.barrier);
                        async move {
                            let _in_generation = barrier.read().await;
                            client.discard(volume, offset, length, must_zero).await
                        }
                    })
                    .await
                {
                    Ok(Ok(())) => answered,
                    Ok(Err(failure)) => {
                        tracing::error!(%failure, offset, length, "discarding volume blocks failed");
                        INPUT_OUTPUT_ERROR
                    }
                    Err(_) => INPUT_OUTPUT_ERROR,
                }
            }
            libublk::sys::UBLK_IO_OP_FLUSH => 0,
            _ => NO_SUCH_OPERATION,
        }
    }
}

struct Wakeup {
    event: smol::Async<OwnedFd>,
}

impl Wakeup {
    fn new() -> std::io::Result<Self> {
        let event = rustix::event::eventfd(0, EventfdFlags::NONBLOCK | EventfdFlags::CLOEXEC)?;
        with_task_io_ring(|ring| ring.submitter().register_eventfd(event.as_raw_fd()))?;
        Ok(Self { event: smol::Async::new(event)? })
    }

    fn signal(&self) {
        let _ = rustix::io::write(self.event.get_ref(), &1_u64.to_ne_bytes());
    }

    async fn wait(&self) {
        let mut count = [0_u8; 8];
        if rustix::io::read(self.event.get_ref(), &mut count).is_err() {
            let _ = self.event.readable().await;
            let _ = rustix::io::read(self.event.get_ref(), &mut count);
        }
    }
}

async fn serve_tag(
    queue: &UblkQueue<'_>,
    tag: u16,
    backing: Backing,
    wakeup: Rc<Wakeup>,
) -> Result<(), UblkError> {
    let mut buffer = IoBuf::<u8>::new(queue.dev.dev_info.max_io_buf_bytes as usize);
    queue.submit_io_prep_cmd(tag, BufDesc::Slice(buffer.as_slice()), 0, Some(&buffer)).await?;
    loop {
        let result = backing.handle(queue, tag, &mut buffer).await;
        wakeup.signal();
        queue.submit_io_commit_cmd(tag, BufDesc::Slice(buffer.as_slice()), result).await?;
    }
}

async fn wait_for_commands_or_answers(queue: &UblkQueue<'_>, wakeup: &Wakeup) -> Result<bool, UblkError> {
    if queue.is_stopping() {
        return Err(UblkError::QueueIsDown);
    }
    with_task_io_ring_mut(|ring| ring.submit()).map_err(UblkError::IOError)?;
    if with_task_io_ring_mut(|ring| ring.completion().is_empty()) {
        wakeup.wait().await;
    }
    Ok(false)
}

fn serve_queue(queue_number: u16, device: &UblkDev, backing: &Backing) {
    let queue = match UblkQueue::new(queue_number, device) {
        Ok(queue) => Rc::new(queue),
        Err(error) => {
            tracing::error!(%error, "a ublk queue cannot be created");
            return;
        }
    };
    let wakeup = match Wakeup::new() {
        Ok(wakeup) => Rc::new(wakeup),
        Err(error) => {
            tracing::error!(%error, "the ublk queue cannot be watched");
            return;
        }
    };
    let executor = Rc::new(smol::LocalExecutor::new());
    let tasks: Vec<_> = (0..device.dev_info.queue_depth)
        .map(|tag| {
            let (queue, backing, wakeup) = (Rc::clone(&queue), backing.clone(), Rc::clone(&wakeup));
            executor.spawn(async move { serve_tag(&queue, tag, backing, wakeup).await })
        })
        .collect();
    let driver = Rc::clone(&executor);
    smol::block_on(executor.run(async move {
        let run = || while driver.try_tick() {};
        let done = || tasks.iter().all(smol::Task::is_finished);
        let wait = || wait_for_commands_or_answers(&queue, &wakeup);
        let reap = |timed_out| {
            ublk_reap_io_events_with_update_queue(&queue, timed_out, None, |completion| {
                ublk_wake_task(completion.user_data(), completion);
            })
        };
        if let Err(error) = libublk::run_uring_tasks(wait, reap, run, done).await {
            tracing::error!(%error, "the ublk queue stopped");
        }
    }));
}

pub fn record_state(path: &Path, state: &DeviceState) {
    let written = serde_json::to_vec(state)
        .map_err(std::io::Error::other)
        .and_then(|bytes| std::fs::write(path.with_extension("new"), bytes))
        .and_then(|()| std::fs::rename(path.with_extension("new"), path));
    if let Err(error) = written {
        tracing::error!(%error, "the volume device state cannot be recorded");
    }
}

#[must_use]
pub fn device_records_directory() -> PathBuf {
    PathBuf::from(UblkCtrl::run_dir())
}

#[must_use]
pub fn cgroup_name(volume: Uuid) -> String {
    format!("volume-device-{volume}")
}

fn backing_for(
    device: &VolumeDevice,
    client: Arc<ExtentClient>,
    runtime: &tokio::runtime::Runtime,
) -> Result<Backing, String> {
    let limiter = Arc::new(VolumeLimiter::new(device.qos, std::time::Instant::now()));
    let barrier = Arc::new(tokio::sync::RwLock::new(()));
    runtime.spawn(follow_limits(
        Arc::clone(&limiter),
        Arc::clone(&client),
        Arc::clone(&barrier),
        device.state_file.clone(),
    ));
    let cipher = match &device.key {
        Some(HandedKey(key)) => Some(Arc::new(BlockCipher::new(&VolumeKey::from_hexadecimal(key)?))),
        None => None,
    };
    Ok(Backing { client, runtime: runtime.handle().clone(), volume: device.volume, limiter, cipher, barrier })
}

pub fn serve_volume_device(device: &VolumeDevice) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let transport = Arc::new(StorageTransport::new(device.identity.clone()));
    let client = Arc::new(
        ExtentClient::new(device.backend.clone(), device.node.clone(), transport, device.seeds.clone())
            .with_lineage(device.generation, device.bases.clone()),
    );
    runtime.block_on(client.refresh()).map_err(|failure| failure.to_string())?;
    let (id, flags) = match device.recover_device {
        Some(id) => {
            UblkCtrl::new_simple(id)
                .and_then(|crashed| crashed.start_user_recover())
                .map_err(|error| format!("taking over volume device {id} failed: {error}"))?;
            (id, UblkFlags::UBLK_DEV_F_RECOVER_DEV)
        }
        None => (NEW_DEVICE, UblkFlags::UBLK_DEV_F_ADD_DEV),
    };
    let control = Arc::new(
        UblkCtrlBuilder::default()
            .name("amafu")
            .id(id)
            .nr_queues(QUEUES)
            .depth(QUEUE_DEPTH)
            .io_buf_bytes(IO_BUFFER_BYTES)
            .ctrl_flags(u64::from(
                libublk::sys::UBLK_F_USER_RECOVERY | libublk::sys::UBLK_F_USER_RECOVERY_REISSUE,
            ))
            .dev_flags(flags)
            .build()
            .map_err(|error| error.to_string())?,
    );
    let device_id = i32::try_from(control.dev_info().dev_id).map_err(|error| error.to_string())?;
    runtime.spawn(async move {
        if let Ok(mut terminate) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            terminate.recv().await;
            let stopped = tokio::task::spawn_blocking(move || {
                UblkCtrl::new_simple(device_id).and_then(|control| control.kill_dev())
            })
            .await;
            if !matches!(stopped, Ok(Ok(_))) {
                tracing::error!(device_id, "the volume device could not be stopped");
            }
        }
    });
    let backing = backing_for(device, client, &runtime)?;
    let size_bytes = device.size_bytes;
    let announced = device.clone();
    let served = control.run_target(
        move |dev: &mut UblkDev| {
            dev.set_default_params(size_bytes);
            dev.tgt.params.basic.logical_bs_shift = LOGICAL_BLOCK_SHIFT;
            dev.tgt.params.basic.attrs = 0;
            dev.tgt.params.types |= libublk::sys::UBLK_PARAM_TYPE_DISCARD;
            dev.tgt.params.discard = libublk::sys::ublk_param_discard {
                discard_alignment: 0,
                discard_granularity: DISCARD_GRANULARITY,
                max_discard_sectors: DISCARD_GRANULARITY >> SECTOR_SHIFT,
                max_write_zeroes_sectors: DISCARD_GRANULARITY >> SECTOR_SHIFT,
                max_discard_segments: 1,
                reserved0: 0,
            };
            Ok(())
        },
        move |queue_number, dev: &UblkDev| serve_queue(queue_number, dev, &backing),
        move |control: &UblkCtrl| {
            let state = DeviceState {
                process_id: std::process::id(),
                device: PathBuf::from(control.get_bdev_path()),
                backend: announced.backend.clone(),
                volume: announced.volume,
                size_bytes: announced.size_bytes,
                device_id: i32::try_from(control.dev_info().dev_id).ok(),
                qos: announced.qos,
                wrapped_key: announced.wrapped_key.clone(),
                generation: announced.generation,
                bases: announced.bases.clone(),
            };
            tracing::info!(device = %state.device.display(), volume = %state.volume, "the volume device is ready");
            record_state(&announced.state_file, &state);
        },
    );
    let _ = control.del_dev();
    let _ = std::fs::remove_file(&device.state_file);
    served.map(drop).map_err(|error| error.to_string())
}
