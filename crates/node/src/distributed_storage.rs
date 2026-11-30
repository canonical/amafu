use std::net::SocketAddr;
use std::sync::Arc;

use amafu_api::node_identity::NodeAuthenticator;
use amafu_api::server::{TlsIdentities, serve, tls_configuration};
use amafu_blockstore::protocol::DISK_SERVICE_PORT;
use amafu_controllers::block_devices::BlockDeviceController;
use amafu_controllers::storage_placement::StoragePlacementController;
use amafu_disk_service::adapters::CertificateAuthenticator;
use amafu_disk_service::attacher::DistributedAttacher;
use amafu_disk_service::device::{VolumeDevice, serve_volume_device};
use amafu_disk_service::local::SystemDisks;
use amafu_disk_service::provider::DistributedProvider;
use amafu_disk_service::role::DiskServiceRole;
use amafu_disk_service::server::{DiskRegistry, PeerAuthenticator, disk_service_router};
use amafu_disk_service::transport::{NodeIdentity, StorageTransport};
use amafu_domain::{NodeName, ObjectName};
use amafu_interfaces::{LocalDisks, StorageProvider, Store, VolumeAttacher};
use amafu_node_configuration::NodeConfiguration;
use amafu_reconciler::ReconcilerSettings;
use amafu_storage::DistributedStorage;
use anyhow::Context;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use crate::roles::{Services, controller_role, singleton_role, supervise};

const DEVICE_STATE_DIRECTORY: &str = "volume-devices";
const RECOVERY_CHECK: std::time::Duration = std::time::Duration::from_secs(2);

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
    let disks: Arc<dyn LocalDisks> = Arc::new(SystemDisks::default());
    let inventory = Arc::new(BlockDeviceController::new(node.clone(), Arc::clone(&services.store), disks));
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
    let listen = SocketAddr::from((address, DISK_SERVICE_PORT));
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
    roles.spawn(supervise("disk-service-server", move || {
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
    Ok(())
}

pub fn run_volume_device() -> anyhow::Result<()> {
    let mut hand_over = Vec::new();
    std::io::Read::read_to_end(&mut std::io::stdin(), &mut hand_over)?;
    let device: VolumeDevice =
        serde_json::from_slice(&hand_over).context("reading the volume device's hand-over")?;
    serve_volume_device(&device).map_err(anyhow::Error::msg)
}
