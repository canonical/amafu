use amafu_api::ApiClient;
use amafu_domain::durability::Durability;
use amafu_domain::kinds::block_device::DeviceClass;
use amafu_domain::kinds::storage_backend::{
    DEFAULT_PLACEMENT_GROUPS, StorageBackend, StorageBackendSpecification, StorageProviderSpecification,
};
use amafu_domain::{Object, ObjectName};
use clap::Subcommand;

use crate::output::OutputFormat;
use crate::resources::{CommonCommand, Tabulated, create, kebab_name, print_objects, run_common};

#[derive(clap::Args)]
#[group(required = true, multiple = false)]
pub struct ProviderChoice {
    #[arg(long, help = "Keep volumes on the disk of the node that runs the VM")]
    local_disk: bool,
    #[arg(long, value_name = "SERVER:EXPORT", help = "Keep volumes on an NFS export")]
    nfs: Option<String>,
    #[arg(
        long,
        value_name = "FILE",
        help = "Read the provider from a YAML file, for NVMe/TCP targets and Ceph clusters"
    )]
    provider_file: Option<std::path::PathBuf>,
    #[arg(
        long,
        help = "Keep volumes on disks Amafu takes over in the compute nodes, spread across failure domains"
    )]
    distributed: bool,
}

#[derive(clap::Args)]
pub struct DistributedChoice {
    #[arg(
        long = "device",
        value_name = "BLOCK-DEVICE",
        requires = "distributed",
        help = "A disk from amafu block-device list, repeated"
    )]
    devices: Vec<ObjectName>,
    #[arg(long, value_name = "POLICY", requires = "distributed", help = "copies=3 by default")]
    durability: Option<Durability>,
    #[arg(long, value_name = "CLASS", requires = "distributed", help = "Take only nvme, ssd or hdd disks")]
    device_class: Option<DeviceClass>,
}

#[derive(Subcommand)]
pub enum StorageBackendCommand {
    #[command(about = "Declare where volumes are kept")]
    Create {
        name: ObjectName,
        #[command(flatten)]
        provider: ProviderChoice,
        #[command(flatten)]
        distributed: DistributedChoice,
    },
    #[command(about = "Change how many copies a distributed backend keeps")]
    SetDurability { name: String, durability: Durability },
    #[command(about = "Give a distributed backend another disk; data is spread onto it")]
    AddDevice { name: String, device: ObjectName },
    #[command(about = "Take a disk out of a distributed backend once its copies live elsewhere")]
    RemoveDevice { name: String, device: ObjectName },
    #[command(flatten)]
    Common(CommonCommand),
}

fn gibibytes(bytes: u64) -> u64 {
    bytes >> 30
}

fn distributed_summary(backend: &Object<StorageBackend>, durability: Durability, devices: usize) -> String {
    let Some(status) = &backend.status.distributed else {
        return format!("distributed {durability} on {devices} devices");
    };
    let groups =
        status.healthy_groups + status.recovering_groups + status.degraded_groups + status.unavailable_groups;
    let healing =
        if status.cannot_heal { "; too few failure domains left to rebuild missing copies" } else { "" };
    format!(
        "distributed {durability} on {devices} devices, {} of {} GiB used, {} of {groups} groups healthy{healing}",
        gibibytes(status.used_bytes),
        gibibytes(status.usable_bytes),
        status.healthy_groups
    )
}

impl Tabulated for StorageBackend {
    const HEADINGS: &'static [&'static str] = &["NAME", "PHASE", "PROVIDER"];

    fn row(backend: &Object<Self>) -> Vec<String> {
        let provider = match &backend.specification.provider {
            StorageProviderSpecification::LocalDisk => String::from("local disk"),
            StorageProviderSpecification::Nfs { server, export } => format!("nfs {server}:{export}"),
            StorageProviderSpecification::NvmeTcp { management, pool, .. } => {
                format!("nvme-tcp {management} {pool}")
            }
            StorageProviderSpecification::CephRbd { management, pool, .. } => {
                format!("ceph-rbd {management} {pool}")
            }
            StorageProviderSpecification::Plugin(plugin) => format!("plugin {}", plugin.module.url),
            StorageProviderSpecification::Distributed { devices, durability, .. } => {
                distributed_summary(backend, *durability, devices.len())
            }
        };
        vec![backend.metadata.name.to_string(), kebab_name(backend.status.phase), provider]
    }
}

fn provider(
    choice: ProviderChoice,
    distributed: DistributedChoice,
) -> anyhow::Result<StorageProviderSpecification> {
    if choice.distributed {
        return Ok(StorageProviderSpecification::Distributed {
            devices: distributed.devices,
            durability: distributed.durability.unwrap_or_default(),
            placement_groups: DEFAULT_PLACEMENT_GROUPS,
            device_class: distributed.device_class,
        });
    }
    if let Some(path) = choice.provider_file {
        return Ok(serde_yaml_ng::from_str(&std::fs::read_to_string(path)?)?);
    }
    match choice.nfs {
        Some(location) => {
            let (server, export) = location
                .split_once(':')
                .ok_or_else(|| anyhow::anyhow!("give the NFS location as SERVER:EXPORT"))?;
            Ok(StorageProviderSpecification::Nfs { server: server.to_owned(), export: export.to_owned() })
        }
        None => Ok(StorageProviderSpecification::LocalDisk),
    }
}

pub async fn run(
    client: &ApiClient,
    command: StorageBackendCommand,
    format: OutputFormat,
) -> anyhow::Result<()> {
    match command {
        StorageBackendCommand::Create { name, provider: choice, distributed } => {
            let specification = StorageBackendSpecification { provider: provider(choice, distributed)? };
            create::<StorageBackend>(client, &name, &specification, format).await
        }
        StorageBackendCommand::SetDurability { name, durability: wanted } => {
            let updated = change_distributed(client, &name, |_, durability| *durability = wanted).await?;
            print_objects(&[updated], format)
        }
        StorageBackendCommand::AddDevice { name, device } => {
            let updated = change_distributed(client, &name, |devices, _| {
                if !devices.contains(&device) {
                    devices.push(device.clone());
                }
            })
            .await?;
            print_objects(&[updated], format)
        }
        StorageBackendCommand::RemoveDevice { name, device } => {
            let updated =
                change_distributed(client, &name, |devices, _| devices.retain(|kept| *kept != device))
                    .await?;
            print_objects(&[updated], format)
        }
        StorageBackendCommand::Common(command) => run_common::<StorageBackend>(client, command, format).await,
    }
}

async fn change_distributed(
    client: &ApiClient,
    name: &str,
    change: impl FnOnce(&mut Vec<ObjectName>, &mut Durability),
) -> anyhow::Result<Object<StorageBackend>> {
    let backend = client.get::<StorageBackend>(name).await?;
    let StorageProviderSpecification::Distributed {
        mut devices,
        mut durability,
        placement_groups,
        device_class,
    } = backend.specification.provider
    else {
        anyhow::bail!("{name} is not a distributed backend");
    };
    change(&mut devices, &mut durability);
    let provider =
        StorageProviderSpecification::Distributed { devices, durability, placement_groups, device_class };
    let specification = StorageBackendSpecification { provider };
    Ok(client.update::<StorageBackend>(name, &specification, Some(backend.metadata.generation)).await?)
}
