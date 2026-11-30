use std::collections::BTreeSet;
use std::fs::{self, File};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use amafu_domain::ObjectId;
use amafu_interfaces::{
    ActionError, Hypervisor, InstanceMigration, InstanceState, LaunchDisk, MigrationTarget, RunningInstance,
    VmLaunchSpecification,
};
use rustix::fs::{Mode, chmod};
use rustix::process::Signal;

use crate::boot::{BootError, BootSources};
use crate::control::{self, ControlChannel, Instructions, Work};
use crate::migration::{MigrationRecord, MigrationTransport};
use crate::plan::{DiskFormat, VmProcessPlan};
use crate::probe::{Attempt, ProbeOutcome, outcome_of};
use crate::process::{is_running_vm_process, send_signal};
use crate::runtime::{RuntimeDirectory, VmDirectory};
use crate::sandbox::{
    FIRST_VM_USER_ID, Restrictions, VM_GROUP_ID, allocate_user_id, create_cgroup, distinct_paths, give_to,
    is_vm_identity, owner_of, place_in_cgroup, remove_cgroup,
};
use crate::sending::{self, SendJob};

const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(100);
const KILL_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_USER_ID: u32 = FIRST_VM_USER_ID - 1;
const PROBE_MEMORY_MEBIBYTES: u64 = 64;
const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
const PRIVATE_FILE_MODE: u32 = 0o600;
const SYSTEM_READABLE: &[&str] = &["/dev/urandom", "/dev/null", "/proc", "/sys"];
const SYSTEM_WRITABLE: &[&str] = &["/dev/kvm"];
pub const VM_PROCESS_COMMAND: &str = "vm-process";
pub const DIRECTORY_ARGUMENT: &str = "--directory";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudHypervisorSettings {
    pub runtime: RuntimeDirectory,
    pub boot: BootSources,
    pub executable: PathBuf,
    pub shared_readable: Vec<PathBuf>,
}

pub struct CloudHypervisor {
    settings: CloudHypervisorSettings,
    probes: AtomicU64,
    migration: Option<Arc<MigrationTransport>>,
    sending: Arc<Mutex<BTreeSet<ObjectId>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arrival {
    Boot,
    Receive,
}

struct SandboxedLaunch<'launch> {
    directory: &'launch VmDirectory,
    user_id: u32,
    cgroup: &'launch Path,
    instructions: Instructions,
    descriptors: Vec<OwnedFd>,
    output: Stdio,
    error_output: Stdio,
}

fn is_alive(directory: &VmDirectory) -> bool {
    directory.process_id().is_some_and(|process_id| is_running_vm_process(process_id, directory.path()))
}

fn instance_state(directory: &VmDirectory) -> InstanceState {
    match (is_alive(directory), directory.has_booted()) {
        (false, _) => InstanceState::Exited,
        (true, false) => InstanceState::Booting,
        (true, true) => InstanceState::Running,
    }
}

fn io_failure(action: &str) -> impl Fn(std::io::Error) -> ActionError + '_ {
    move |error| ActionError::retryable(format!("{action}: {error}"))
}

fn boot_failure(error: BootError) -> ActionError {
    match error {
        BootError::Image(crate::images::ImageError::Unreadable { .. }) => ActionError::retryable(error),
        BootError::Image(_) | BootError::Missing(_) => ActionError::invalid(error),
    }
}

async fn wait_for_exit(directory: &VmDirectory, timeout: Duration) -> bool {
    let started = Instant::now();
    while is_alive(directory) {
        if started.elapsed() >= timeout {
            return false;
        }
        tokio::time::sleep(EXIT_POLL_INTERVAL).await;
    }
    true
}

fn failure_of(directory: &VmDirectory) -> Option<String> {
    let log = fs::read_to_string(directory.process_log()).ok()?;
    log.lines().rev().find_map(|line| {
        let event: serde_json::Value = serde_json::from_str(line).ok()?;
        (event["level"] == "ERROR").then(|| event["fields"]["error"].as_str().map(str::to_owned)).flatten()
    })
}

fn vm_cgroup(vm_id: &ObjectId) -> String {
    format!("vm-{vm_id}")
}

fn open_tap(name: &str) -> std::io::Result<OwnedFd> {
    let device =
        tun_rs::DeviceBuilder::new().name(name).layer(tun_rs::Layer::L2).offload(true).build_sync()?;
    device.as_fd().try_clone_to_owned()
}

fn system_paths(paths: &[&str]) -> impl Iterator<Item = PathBuf> {
    paths.iter().map(PathBuf::from)
}

fn prepare_directory(directory: &VmDirectory, user_id: u32) -> std::io::Result<()> {
    if directory.path().exists() {
        fs::remove_dir_all(directory.path())?;
    }
    fs::create_dir_all(directory.path())?;
    directory.record_user_id(user_id)?;
    give_to(directory.path(), user_id)?;
    chmod(directory.path(), Mode::from_raw_mode(PRIVATE_DIRECTORY_MODE)).map_err(Into::into)
}

impl CloudHypervisor {
    #[must_use]
    pub fn new(settings: CloudHypervisorSettings) -> Self {
        Self { settings, probes: AtomicU64::new(0), migration: None, sending: Arc::default() }
    }

    #[must_use]
    pub fn with_migration(mut self, transport: Arc<MigrationTransport>) -> Self {
        self.migration = Some(transport);
        self
    }

    fn launch_sandboxed(&self, launch: SandboxedLaunch<'_>) -> Result<Child, ActionError> {
        let channel = ControlChannel::new().map_err(io_failure("creating the VM process channel"))?;
        let mut child = Command::new(&self.settings.executable)
            .arg(VM_PROCESS_COMMAND)
            .arg(DIRECTORY_ARGUMENT)
            .arg(launch.directory.path())
            .current_dir(launch.directory.path())
            .uid(launch.user_id)
            .gid(VM_GROUP_ID)
            .env_clear()
            .stdin(Stdio::from(channel.child))
            .stdout(launch.output)
            .stderr(launch.error_output)
            .spawn()
            .map_err(io_failure("starting the VM process"))?;
        let handed_over = place_in_cgroup(launch.cgroup, child.id())
            .and_then(|()| {
                let descriptors: Vec<_> = launch.descriptors.iter().map(AsFd::as_fd).collect();
                control::send(&channel.parent, &launch.instructions, &descriptors)
            })
            .map_err(io_failure("handing the VM to its process"));
        if let Err(error) = handed_over {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(child)
    }

    fn restrictions(&self, plan: &VmProcessPlan, directory: &VmDirectory) -> Restrictions {
        let (read_only, writable): (Vec<_>, Vec<_>) =
            plan.launch.disks.iter().partition(|disk| disk.is_read_only);
        Restrictions {
            readable: distinct_paths(
                plan.boot
                    .paths()
                    .into_iter()
                    .chain(self.settings.shared_readable.iter().cloned())
                    .chain(read_only.into_iter().map(|disk| disk.path.clone()))
                    .chain(system_paths(SYSTEM_READABLE)),
            ),
            writable: distinct_paths(
                std::iter::once(directory.path().to_path_buf())
                    .chain(writable.into_iter().map(|disk| disk.path.clone()))
                    .chain(system_paths(SYSTEM_WRITABLE)),
            ),
        }
    }

    fn spawn(
        &self,
        directory: &VmDirectory,
        mut plan: VmProcessPlan,
        arrival: Arrival,
    ) -> Result<(), ActionError> {
        let restrictions = self.restrictions(&plan, directory);
        let launch = &plan.launch;
        let writable: Vec<_> = launch.disks.iter().filter(|disk| !disk.is_read_only).collect();
        let owners: Vec<u32> = writable
            .iter()
            .filter_map(|disk| owner_of(&disk.path))
            .filter(|owner| is_vm_identity(*owner))
            .collect();
        let previous = owners.first().copied();
        let user_id = allocate_user_id(&self.settings.runtime, &launch.vm_id, previous)
            .map_err(io_failure("allocating a VM identity"))?;
        if matches!(arrival, Arrival::Receive) && owners.iter().any(|owner| *owner != user_id) {
            return Err(ActionError::invalid(String::from(
                "the VM's shared disks belong to an identity that is taken on this node",
            )));
        }
        prepare_directory(directory, user_id).map_err(io_failure("preparing the VM directory"))?;
        for disk in writable {
            give_to(&disk.path, user_id).map_err(io_failure("handing a disk to the VM"))?;
            chmod(&disk.path, Mode::from_raw_mode(PRIVATE_FILE_MODE))
                .map_err(|error| ActionError::retryable(format!("protecting a disk: {error}")))?;
        }
        let taps = launch
            .network_interfaces
            .iter()
            .map(|interface| open_tap(&interface.tap))
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(io_failure("opening the VM taps"))?;
        let cgroup = create_cgroup(&vm_cgroup(&launch.vm_id), launch.cpu_count, launch.memory_mebibytes)
            .map_err(io_failure("creating the VM cgroup"))?;
        let log = File::create(directory.process_log()).map_err(io_failure("creating the VM process log"))?;
        let error_log = log.try_clone().map_err(io_failure("sharing the VM process log"))?;
        link_disks(directory, &mut plan.launch.disks).map_err(io_failure("linking the VM disks"))?;
        let plan_json = serde_json::to_vec_pretty(&plan).map_err(ActionError::fatal)?;
        fs::write(directory.plan_file(), plan_json).map_err(io_failure("writing the VM plan"))?;
        let work = match arrival {
            Arrival::Boot => Work::Boot { plan: Box::new(plan) },
            Arrival::Receive => Work::Receive { plan: Box::new(plan) },
        };
        let child = self.launch_sandboxed(SandboxedLaunch {
            directory,
            user_id,
            cgroup: &cgroup,
            instructions: Instructions { restrictions, work },
            descriptors: taps,
            output: Stdio::from(log),
            error_output: Stdio::from(error_log),
        })?;
        fs::write(directory.process_id_file(), child.id().to_string())
            .map_err(io_failure("recording the VM process"))
    }

    pub async fn probe(&self, attempt: Attempt) -> Result<ProbeOutcome, ActionError> {
        let name = format!("probe-{}", self.probes.fetch_add(1, Ordering::Relaxed));
        let directory = VmDirectory::at(&self.settings.runtime.root().join(&name));
        prepare_directory(&directory, PROBE_USER_ID).map_err(io_failure("preparing the probe directory"))?;
        let cgroup = create_cgroup(&name, 1, PROBE_MEMORY_MEBIBYTES)
            .map_err(io_failure("creating the probe cgroup"))?;
        let restrictions = Restrictions {
            readable: distinct_paths(
                self.settings.shared_readable.iter().cloned().chain(system_paths(SYSTEM_READABLE)),
            ),
            writable: vec![directory.path().to_path_buf()],
        };
        let launched = self.launch_sandboxed(SandboxedLaunch {
            directory: &directory,
            user_id: PROBE_USER_ID,
            cgroup: &cgroup,
            instructions: Instructions { restrictions, work: Work::Probe { attempt } },
            descriptors: Vec::new(),
            output: Stdio::piped(),
            error_output: Stdio::null(),
        });
        let finished = match launched {
            Ok(child) => tokio::task::spawn_blocking(move || child.wait_with_output())
                .await
                .map_err(ActionError::retryable)
                .and_then(|output| output.map_err(io_failure("waiting for the probe"))),
            Err(error) => Err(error),
        };
        let _ = fs::remove_dir_all(directory.path());
        let _ = remove_cgroup(&name);
        let output = finished?;
        outcome_of(output.status, &String::from_utf8_lossy(&output.stdout)).map_err(ActionError::retryable)
    }
}

fn link_disks(directory: &VmDirectory, disks: &mut [LaunchDisk]) -> std::io::Result<()> {
    for (index, disk) in disks.iter_mut().enumerate() {
        let link = directory.disk_link(index);
        if let Some(parent) = link.parent() {
            fs::create_dir_all(parent)?;
        }
        std::os::unix::fs::symlink(&disk.path, &link)?;
        disk.path = link;
    }
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn directory_plan(directory: &VmDirectory) -> Option<VmProcessPlan> {
    serde_json::from_slice(&fs::read(directory.plan_file()).ok()?).ok()
}

fn reported_migration(directory: &VmDirectory, is_sending: bool) -> Option<InstanceMigration> {
    if directory.is_receiving() {
        return Some(InstanceMigration::Receiving);
    }
    Some(match MigrationRecord::read(directory)? {
        MigrationRecord::Sending { attempt } if is_sending => InstanceMigration::Sending { attempt },
        MigrationRecord::Sending { attempt } => InstanceMigration::Failed {
            attempt,
            reason: String::from("the node restarted while it was sending the VM"),
        },
        MigrationRecord::Sent { attempt, report } => InstanceMigration::Sent { attempt, report },
        MigrationRecord::Failed { attempt, reason } => InstanceMigration::Failed { attempt, reason },
    })
}

impl CloudHypervisor {
    fn arrive(&self, launch: &VmLaunchSpecification, arrival: Arrival) -> Result<(), ActionError> {
        let boot = self.settings.boot.resolve(&launch.payload).map_err(boot_failure)?;
        let directory = self.settings.runtime.vm(&launch.vm_id);
        if is_alive(&directory) {
            return Ok(());
        }
        let disk_formats = launch
            .disks
            .iter()
            .map(|disk| DiskFormat::of(&disk.path))
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(io_failure("reading a disk"))?;
        let plan = VmProcessPlan {
            launch: launch.clone(),
            boot,
            disk_formats,
            serial_log: directory.serial_log(),
            vsock_socket: directory.vsock_socket(),
        };
        self.spawn(&directory, plan, arrival)
    }
}

#[async_trait::async_trait]
impl Hypervisor for CloudHypervisor {
    async fn start(&self, launch: &VmLaunchSpecification) -> Result<(), ActionError> {
        self.arrive(launch, Arrival::Boot)?;
        tracing::info!(vm_id = %launch.vm_id, "started a VM process");
        Ok(())
    }

    async fn receive(&self, launch: &VmLaunchSpecification) -> Result<(), ActionError> {
        if self.migration.is_none() {
            return Err(ActionError::invalid("this node has no identity to receive migrations with"));
        }
        self.arrive(launch, Arrival::Receive)?;
        tracing::info!(vm_id = %launch.vm_id, "waiting for a VM to arrive");
        Ok(())
    }

    async fn send(&self, vm_id: &ObjectId, target: &MigrationTarget) -> Result<(), ActionError> {
        let transport = self
            .migration
            .clone()
            .ok_or_else(|| ActionError::invalid("this node has no identity to send migrations with"))?;
        let directory = self.settings.runtime.vm(vm_id);
        if MigrationRecord::read(&directory).is_some_and(|record| {
            record.attempt() == target.attempt && !matches!(record, MigrationRecord::Failed { .. })
        }) {
            return Ok(());
        }
        if !is_alive(&directory) {
            return Err(ActionError::retryable("the VM process is not running"));
        }
        let cpu_count = directory_plan(&directory).map_or(1, |plan| plan.launch.cpu_count);
        MigrationRecord::Sending { attempt: target.attempt }
            .write(&directory)
            .map_err(io_failure("recording the migration"))?;
        lock(&self.sending).insert(*vm_id);
        let (in_flight, sent) = (Arc::clone(&self.sending), *vm_id);
        let job = SendJob {
            directory,
            transport,
            vm_id: *vm_id,
            attempt: target.attempt,
            node: target.node.clone(),
            node_address: target.node_address,
            downtime_milliseconds: target.downtime_milliseconds,
            cgroup: vm_cgroup(vm_id),
            cpu_count,
            is_alive,
        };
        tokio::spawn(async move {
            sending::run(job).await;
            lock(&in_flight).remove(&sent);
        });
        tracing::info!(%vm_id, destination = %target.node, "sending a VM");
        Ok(())
    }

    async fn resize_disk(&self, vm_id: &ObjectId, disk: &Path, size_bytes: u64) -> Result<(), ActionError> {
        let directory = self.settings.runtime.vm(vm_id);
        if !is_alive(&directory) {
            return Err(ActionError::retryable("the VM process is not running"));
        }
        crate::disk_resize::resize(&directory.api_socket(), disk, size_bytes)
            .await
            .map_err(io_failure("resizing a disk of the running VM"))
    }

    async fn stop(&self, vm_id: &ObjectId, grace_period: Duration) -> Result<(), ActionError> {
        let directory = self.settings.runtime.vm(vm_id);
        if !directory.path().exists() {
            return remove_cgroup(&vm_cgroup(vm_id)).map_err(io_failure("removing the VM cgroup"));
        }
        if let Some(process_id) = directory.process_id().filter(|_| is_alive(&directory)) {
            send_signal(process_id, Signal::TERM).map_err(io_failure("asking the VM process to stop"))?;
            if !wait_for_exit(&directory, grace_period).await {
                send_signal(process_id, Signal::KILL).map_err(io_failure("killing the VM process"))?;
                if !wait_for_exit(&directory, KILL_TIMEOUT).await {
                    return Err(ActionError::retryable(format!("VM process {process_id} did not exit")));
                }
            }
        }
        fs::remove_dir_all(directory.path()).map_err(io_failure("removing the VM directory"))?;
        remove_cgroup(&vm_cgroup(vm_id)).map_err(io_failure("removing the VM cgroup"))?;
        tracing::info!(%vm_id, "stopped a VM process");
        Ok(())
    }

    async fn running(&self) -> Result<Vec<RunningInstance>, ActionError> {
        let vms = self.settings.runtime.vms().map_err(io_failure("listing VM directories"))?;
        let sending = lock(&self.sending).clone();
        Ok(vms
            .iter()
            .map(|(vm_id, directory)| {
                let state = instance_state(directory);
                RunningInstance {
                    vm_id: *vm_id,
                    state,
                    failure: (state == InstanceState::Exited).then(|| failure_of(directory)).flatten(),
                    migration: reported_migration(directory, sending.contains(vm_id)),
                }
            })
            .collect())
    }
}
