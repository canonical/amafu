use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use amafu_api::node_identity::NodeAuthenticator;
use amafu_api::server::{TlsIdentities, serve, tls_configuration};
use amafu_blockstore::protocol::{BULK_TRANSFER_PORT, DISK_SERVICE_PORT};
use amafu_controllers::block_devices::BlockDeviceController;
use amafu_controllers::storage_placement::StoragePlacementController;
use amafu_disk_service::adapters::CertificateAuthenticator;
use amafu_disk_service::attacher::DistributedAttacher;
use amafu_disk_service::device::{VolumeDevice, cgroup_name, device_records_directory, serve_volume_device};
use amafu_disk_service::local::SystemDisks;
use amafu_disk_service::provider::DistributedProvider;
use amafu_disk_service::role::DiskServiceRole;
use amafu_disk_service::server::{DiskRegistry, PeerAuthenticator, disk_service_router};
use amafu_disk_service::transport::{NodeIdentity, StorageTransport};
use amafu_domain::{NodeName, ObjectName};
use amafu_hypervisor::sandbox::{
    Restrictions, ServiceLimits, SocketFamilies, confine_with_io_uring, create_service_cgroup,
    place_in_cgroup, service_cgroup_of,
};
use amafu_interfaces::{ExternalTool, LocalDisks, StorageProvider, Store, VolumeAttacher};
use amafu_node_configuration::NodeConfiguration;
use amafu_reconciler::ReconcilerSettings;
use amafu_storage::DistributedStorage;
use anyhow::Context;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use crate::roles::{Services, controller_role, singleton_role, supervise};

const DEVICE_STATE_DIRECTORY: &str = "volume-devices";
const MARKING_TABLE: &str = "amafu-storage";
const RECOVERY_CHECK: std::time::Duration = std::time::Duration::from_secs(2);
const DEVICES: &str = "/dev";
const VOLUME_DEVICE_READABLE: &[&str] = &["/proc", "/sys", "/usr", "/lib", "/lib64", "/etc"];
const VOLUME_DEVICE_LIMITS: ServiceLimits =
    ServiceLimits { cpu_count: 2, memory_mebibytes: 1024, processes: 1024 };

pub struct NodeDistributedStorage {
    node: NodeName,
    store: Arc<dyn Store>,
    transport: Arc<StorageTransport>,
    attacher: Arc<DistributedAttacher>,
    identity: NodeIdentity,
}

impl DistributedStorage for NodeDistributedStorage {
    fn provider(&self, backend: &ObjectName) -> Arc<dyn StorageProvider> {
        Arc::new(DistributedProvider::new(
            backend.clone(),
            self.node.clone(),
            Arc::clone(&self.store),
            Arc::clone(&self.transport),
        ))
    }

    fn attacher(&self) -> Arc<dyn VolumeAttacher> {
        Arc::clone(&self.attacher) as Arc<dyn VolumeAttacher>
    }
}

fn identity_of(configuration: &NodeConfiguration) -> Option<NodeIdentity> {
    configuration.identity.as_ref().map(|identity| NodeIdentity {
        certificate_pem: identity.certificate.clone(),
        private_key_pem: identity.private_key.clone(),
        certificate_authority_pem: identity.certificate_authority.clone(),
    })
}

pub fn distributed_storage(
    configuration: &NodeConfiguration,
    store: &Arc<dyn Store>,
) -> anyhow::Result<Option<Arc<NodeDistributedStorage>>> {
    let Some(identity) = identity_of(configuration) else {
        return Ok(None);
    };
    let attacher = Arc::new(DistributedAttacher::new(
        std::env::current_exe()?,
        configuration.directories.runtime.join(DEVICE_STATE_DIRECTORY),
        configuration.node.name.clone(),
        identity.clone(),
        Arc::clone(store),
        |volume| service_cgroup_of(&cgroup_name(volume)),
    ));
    Ok(Some(Arc::new(NodeDistributedStorage {
        node: configuration.node.name.clone(),
        store: Arc::clone(store),
        transport: Arc::new(StorageTransport::new(identity.clone())),
        attacher,
        identity,
    })))
}

pub fn place_storage(roles: &mut JoinSet<()>, services: &Services, settings: ReconcilerSettings) {
    let (store, clock) = (Arc::clone(&services.store), Arc::clone(&services.clock));
    singleton_role(
        roles,
        "storage-placement",
        move |_| StoragePlacementController::new(Arc::clone(&store), Arc::clone(&clock)),
        services,
        settings,
    );
}

pub fn serve_local_disks(
    roles: &mut JoinSet<()>,
    configuration: &NodeConfiguration,
    services: &Services,
    storage: &NodeDistributedStorage,
) -> anyhow::Result<()> {
    let node = configuration.node.name.clone();
    let disks: Arc<dyn LocalDisks> = Arc::new(SystemDisks::new(configuration.compute.smartctl_tool()));
    let inventory = Arc::new(BlockDeviceController::new(
        node.clone(),
        Arc::clone(&services.store),
        disks,
        Arc::clone(&services.clock),
    ));
    controller_role(roles, "block-devices", inventory, services, ReconcilerSettings::default());
    let registry = Arc::new(DiskRegistry::default());
    let role = Arc::new(DiskServiceRole::new(
        node,
        Arc::clone(&services.store),
        Arc::clone(&registry),
        Arc::clone(&storage.transport),
    ));
    let attacher = Arc::clone(&storage.attacher);
    roles.spawn(supervise("volume-device-recovery", move || {
        let attacher = Arc::clone(&attacher);
        async move {
            let mut checks = tokio::time::interval(RECOVERY_CHECK);
            loop {
                checks.tick().await;
                attacher.recover_crashed().await;
            }
        }
    }));
    roles.spawn(supervise("disk-service", move || {
        let role = Arc::clone(&role);
        async move { role.run().await }
    }));
    let address =
        configuration.storage_address().context("distributed storage needs a storage or underlay address")?;
    let tls: Arc<dyn TlsIdentities> = Arc::new(tls_configuration(
        storage.identity.certificate_pem.as_bytes(),
        storage.identity.private_key_pem.as_bytes(),
    )?);
    let authenticator: Arc<dyn PeerAuthenticator> =
        Arc::new(CertificateAuthenticator::new(NodeAuthenticator::new(
            storage.identity.certificate_authority_pem.as_bytes(),
            Arc::clone(&services.store),
        )?));
    let application = disk_service_router(registry, authenticator);
    for (name, port) in
        [("disk-service-server", DISK_SERVICE_PORT), ("disk-bulk-transfer-server", BULK_TRANSFER_PORT)]
    {
        let listen = SocketAddr::from((address, port));
        let (application, tls) = (application.clone(), Arc::clone(&tls));
        roles.spawn(supervise(name, move || {
            let (application, tls) = (application.clone(), Arc::clone(&tls));
            async move {
                match TcpListener::bind(listen).await {
                    Ok(listener) => {
                        tracing::info!(%listen, "the disk service is serving");
                        serve(listener, Some(tls), application).await.to_string()
                    }
                    Err(error) => format!("binding {listen} failed: {error}"),
                }
            }
        }));
    }
    mark_bulk_transfers(&configuration.compute.nft_tool());
    Ok(())
}

#[must_use]
pub fn bulk_transfer_marking() -> String {
    format!(
        "table inet {MARKING_TABLE}\ndelete table inet {MARKING_TABLE}\ntable inet {MARKING_TABLE} {{\n    chain output {{\n        type filter hook output priority mangle; policy accept;\n        meta nfproto ipv4 tcp dport {BULK_TRANSFER_PORT} ip dscp set cs1\n        meta nfproto ipv4 tcp sport {BULK_TRANSFER_PORT} ip dscp set cs1\n    }}\n}}\n"
    )
}

fn mark_bulk_transfers(nft: &ExternalTool) {
    let applied = nft
        .command()
        .args(["--file", "-"])
        .stdin(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            if let Some(mut input) = child.stdin.take() {
                std::io::Write::write_all(&mut input, bulk_transfer_marking().as_bytes())?;
            }
            child.wait_with_output()
        });
    match applied {
        Ok(output) if output.status.success() => {
            tracing::info!("recovery transfers are marked as bulk traffic");
        }
        Ok(output) => tracing::warn!(
            refusal = %String::from_utf8_lossy(&output.stderr),
            "recovery transfers cannot be marked as bulk traffic"
        ),
        Err(error) => tracing::warn!(%error, "recovery transfers cannot be marked as bulk traffic"),
    }
}

fn confine_volume_device(device: &VolumeDevice) -> anyhow::Result<()> {
    let cgroup = create_service_cgroup(&cgroup_name(device.volume), VOLUME_DEVICE_LIMITS)
        .context("creating the volume device's cgroup")?;
    place_in_cgroup(&cgroup, std::process::id()).context("joining the volume device's cgroup")?;
    let records = device_records_directory();
    std::fs::create_dir_all(&records).context("creating the ublk device records directory")?;
    let mut writable = vec![PathBuf::from(DEVICES), records];
    writable.extend(device.state_file.parent().map(Path::to_path_buf));
    let restrictions =
        Restrictions { readable: VOLUME_DEVICE_READABLE.iter().map(PathBuf::from).collect(), writable };
    confine_with_io_uring(&restrictions, SocketFamilies::UnixAndInternet)
        .context("confining the volume device")?;
    Ok(())
}

pub fn run_volume_device() -> anyhow::Result<()> {
    let mut hand_over = Vec::new();
    std::io::Read::read_to_end(&mut std::io::stdin(), &mut hand_over)?;
    let device: VolumeDevice =
        serde_json::from_slice(&hand_over).context("reading the volume device's hand-over")?;
    confine_volume_device(&device)?;
    serve_volume_device(&device).map_err(anyhow::Error::msg)
}
