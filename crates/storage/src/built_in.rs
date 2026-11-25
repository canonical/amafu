use std::path::PathBuf;
use std::sync::Arc;

use amafu_domain::NodeName;
use amafu_domain::kinds::storage_backend::{NamedProvider, StorageProviderSpecification};
use amafu_interfaces::{ActionError, Storage, StorageProtocol, StorageProvider, VolumeAttacher};

use crate::ceph::{CephCluster, CephSettings, RbdAttacher};
use crate::local_disk::{LocalDiskProvider, LocalFileAttacher};
use crate::nfs::{NfsAttacher, NfsProvider};
use crate::nvme_tcp::{NvmeTcpAttacher, SpdkTarget};
use crate::plugins::{PluginHost, WebAssemblyProvider};

pub trait DistributedStorage: Send + Sync {
    fn provider(&self, backend: &amafu_domain::ObjectName) -> Arc<dyn StorageProvider>;

    fn attacher(&self) -> Arc<dyn VolumeAttacher>;
}

pub struct BuiltInStorage {
    distributed: Option<Arc<dyn DistributedStorage>>,
    local_disk: Arc<LocalDiskProvider>,
    local_file: Arc<LocalFileAttacher>,
    nfs: Arc<NfsAttacher>,
    nvme_tcp: Arc<NvmeTcpAttacher>,
    rbd: Arc<RbdAttacher>,
    plugins: Option<Arc<PluginHost>>,
}

impl BuiltInStorage {
    #[must_use]
    pub fn new(node: NodeName, volumes_directory: PathBuf) -> Self {
        Self {
            local_disk: Arc::new(LocalDiskProvider::new(node.clone(), volumes_directory)),
            nvme_tcp: Arc::new(NvmeTcpAttacher::new(&node)),
            local_file: Arc::new(LocalFileAttacher::new(node)),
            nfs: Arc::new(NfsAttacher::default()),
            rbd: Arc::new(RbdAttacher),
            plugins: None,
            distributed: None,
        }
    }

    #[must_use]
    pub fn with_distributed(mut self, distributed: Arc<dyn DistributedStorage>) -> Self {
        self.distributed = Some(distributed);
        self
    }

    fn distributed(&self) -> Result<&Arc<dyn DistributedStorage>, ActionError> {
        self.distributed
            .as_ref()
            .ok_or_else(|| ActionError::invalid("distributed storage is not available on this node"))
    }

    #[must_use]
    pub fn with_plugins(mut self, plugins: Arc<PluginHost>) -> Self {
        self.plugins = Some(plugins);
        self
    }
}

impl Storage for BuiltInStorage {
    fn provider(&self, backend: &NamedProvider) -> Result<Arc<dyn StorageProvider>, ActionError> {
        Ok(match &backend.provider {
            StorageProviderSpecification::LocalDisk => {
                Arc::clone(&self.local_disk) as Arc<dyn StorageProvider>
            }
            StorageProviderSpecification::Nfs { server, export } => {
                Arc::new(NfsProvider::new(server.clone(), export.clone()))
            }
            StorageProviderSpecification::NvmeTcp {
                management,
                management_user,
                management_password,
                addresses,
                pool,
            } => {
                let credentials = management_user.clone().zip(management_password.clone());
                Arc::new(SpdkTarget::new(management, credentials, addresses.clone(), pool)?)
            }
            StorageProviderSpecification::CephRbd {
                monitors,
                pool,
                user,
                key,
                management,
                management_user,
                management_password,
                command_endpoint,
                command_user,
                command_key,
                command_certificate_authority,
            } => Arc::new(CephCluster::new(&CephSettings {
                monitors,
                pool,
                user,
                key,
                management,
                management_user,
                management_password,
                command_endpoint,
                command_user,
                command_key,
                command_certificate_authority: command_certificate_authority.as_deref(),
            })?),
            StorageProviderSpecification::Distributed { .. } => {
                self.distributed()?.provider(&backend.backend)
            }
            StorageProviderSpecification::Plugin(plugin) => {
                let host = self
                    .plugins
                    .as_ref()
                    .ok_or_else(|| ActionError::invalid("this node runs no storage plugin host"))?;
                Arc::new(WebAssemblyProvider::new(Arc::clone(host), plugin.clone()))
            }
        })
    }

    fn attacher(&self, protocol: StorageProtocol) -> Result<Arc<dyn VolumeAttacher>, ActionError> {
        Ok(match protocol {
            StorageProtocol::LocalFile => Arc::clone(&self.local_file) as Arc<dyn VolumeAttacher>,
            StorageProtocol::Nfs => Arc::clone(&self.nfs) as Arc<dyn VolumeAttacher>,
            StorageProtocol::NvmeTcp => Arc::clone(&self.nvme_tcp) as Arc<dyn VolumeAttacher>,
            StorageProtocol::Rbd => Arc::clone(&self.rbd) as Arc<dyn VolumeAttacher>,
            StorageProtocol::Distributed => self.distributed()?.attacher(),
        })
    }
}
