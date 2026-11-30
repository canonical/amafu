use amafu_api::ApiClient;
use amafu_domain::kinds::volume::{
    DEFAULT_BURST_SECONDS, Volume, VolumeQos, VolumeSnapshot, VolumeSnapshotSpecification,
    VolumeSpecification,
};
use amafu_domain::{Object, ObjectName};
use clap::Subcommand;

use crate::output::OutputFormat;
use crate::resources::{CommonCommand, Tabulated, create, kebab_name, or_dash, print_objects, run_common};

#[derive(Subcommand)]
pub enum VolumeCommand {
    #[command(about = "Create a volume, empty or cloned from an image")]
    Create {
        name: ObjectName,
        #[arg(long = "size", value_name = "GIBIBYTES")]
        size_gibibytes: u32,
        #[arg(long, value_name = "STORAGE_BACKEND")]
        backend: ObjectName,
        #[arg(long = "from-image", value_name = "IMAGE")]
        source_image: Option<ObjectName>,
        #[arg(long, help = "Encrypt the volume with its own key; only distributed backends can")]
        encrypted: bool,
        #[arg(long = "from-snapshot", value_name = "SNAPSHOT", conflicts_with = "source_image")]
        source_snapshot: Option<ObjectName>,
    },
    #[command(about = "Grow a volume, even while a VM uses it; volumes never shrink")]
    Grow {
        name: ObjectName,
        #[arg(long = "size", value_name = "GIBIBYTES")]
        size_gibibytes: u32,
    },
    #[command(about = "Limit a volume's operations and bandwidth, even while a VM uses it")]
    Limit {
        name: ObjectName,
        #[arg(long, value_name = "OPERATIONS_PER_SECOND")]
        iops: Option<u64>,
        #[arg(long, value_name = "BYTES_PER_SECOND")]
        bandwidth: Option<u64>,
        #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_BURST_SECONDS)]
        burst: u32,
        #[arg(long, conflicts_with_all = ["iops", "bandwidth"], help = "Remove every limit")]
        clear: bool,
    },
    #[command(flatten)]
    Common(CommonCommand),
}

impl Tabulated for Volume {
    const HEADINGS: &'static [&'static str] = &["NAME", "PHASE", "SIZE", "BACKEND", "IMAGE", "ATTACHED TO"];

    fn row(volume: &Object<Self>) -> Vec<String> {
        vec![
            volume.metadata.name.to_string(),
            kebab_name(volume.status.phase),
            format!("{} GiB", volume.specification.size_gibibytes),
            volume.specification.backend.to_string(),
            or_dash(volume.specification.source_image.as_ref().map(ToString::to_string)),
            or_dash(volume.status.attached_to.as_ref().map(ToString::to_string)),
        ]
    }
}

pub async fn run(client: &ApiClient, command: VolumeCommand, format: OutputFormat) -> anyhow::Result<()> {
    match command {
        VolumeCommand::Create { name, size_gibibytes, backend, source_image, encrypted, source_snapshot } => {
            let specification = VolumeSpecification {
                size_gibibytes,
                backend,
                source_image,
                qos: None,
                encrypted,
                source_snapshot,
            };
            create::<Volume>(client, &name, &specification, format).await
        }
        VolumeCommand::Grow { name, size_gibibytes } => {
            let current = client.get::<Volume>(name.as_str()).await?;
            let specification = VolumeSpecification { size_gibibytes, ..current.specification };
            let grown = client
                .update::<Volume>(name.as_str(), &specification, Some(current.metadata.generation))
                .await?;
            print_objects(&[grown], format)
        }
        VolumeCommand::Limit { name, iops, bandwidth, burst, clear } => {
            if !clear && iops.is_none() && bandwidth.is_none() {
                anyhow::bail!("give --iops, --bandwidth or both, or --clear");
            }
            let qos =
                (!clear).then_some(VolumeQos { iops, bytes_per_second: bandwidth, burst_seconds: burst });
            let current = client.get::<Volume>(name.as_str()).await?;
            let specification = VolumeSpecification { qos, ..current.specification };
            let limited = client
                .update::<Volume>(name.as_str(), &specification, Some(current.metadata.generation))
                .await?;
            print_objects(&[limited], format)
        }
        VolumeCommand::Common(command) => run_common::<Volume>(client, command, format).await,
    }
}

#[derive(Subcommand)]
pub enum VolumeSnapshotCommand {
    #[command(about = "Take a crash-consistent snapshot of a volume, also while a VM writes to it")]
    Create {
        name: ObjectName,
        #[arg(long, value_name = "VOLUME")]
        volume: ObjectName,
    },
    #[command(flatten)]
    Common(CommonCommand),
}

impl Tabulated for VolumeSnapshot {
    const HEADINGS: &'static [&'static str] = &["NAME", "VOLUME", "PHASE", "SIZE", "MESSAGE"];

    fn row(snapshot: &Object<Self>) -> Vec<String> {
        vec![
            snapshot.metadata.name.to_string(),
            snapshot.specification.volume.to_string(),
            kebab_name(snapshot.status.phase),
            format!("{} GiB", snapshot.status.size_bytes >> 30),
            or_dash(snapshot.status.message.clone()),
        ]
    }
}

pub async fn run_snapshot(
    client: &ApiClient,
    command: VolumeSnapshotCommand,
    format: OutputFormat,
) -> anyhow::Result<()> {
    match command {
        VolumeSnapshotCommand::Create { name, volume } => {
            create::<VolumeSnapshot>(client, &name, &VolumeSnapshotSpecification { volume }, format).await
        }
        VolumeSnapshotCommand::Common(command) => run_common::<VolumeSnapshot>(client, command, format).await,
    }
}
