use amafu_api::ApiClient;
use amafu_domain::Object;
use amafu_domain::kinds::block_device::{BlockDevice, DeviceState};
use clap::Subcommand;

use crate::output::OutputFormat;
use crate::resources::{Tabulated, print_objects};

#[derive(Subcommand)]
pub enum BlockDeviceCommand {
    #[command(about = "List the disks the compute nodes found, and whether each can be used")]
    List,
    #[command(about = "Show one disk")]
    Show { name: String },
}

fn state(device: &Object<BlockDevice>) -> String {
    match &device.status.state {
        DeviceState::Available => String::from("available"),
        DeviceState::Unavailable { reason } => format!("unavailable: {reason}"),
        DeviceState::Claimed { backend, .. } => format!("claimed by {backend}"),
        DeviceState::Failed { reason } => format!("failed: {reason}"),
    }
}

impl Tabulated for BlockDevice {
    const HEADINGS: &'static [&'static str] = &["NAME", "NODE", "SIZE", "MODEL", "STATE"];

    fn row(device: &Object<Self>) -> Vec<String> {
        vec![
            device.metadata.name.to_string(),
            device.specification.node.to_string(),
            format!("{} GiB", device.specification.size_bytes >> 30),
            device.specification.model.clone(),
            state(device),
        ]
    }
}

pub async fn run(
    client: &ApiClient,
    command: BlockDeviceCommand,
    format: OutputFormat,
) -> anyhow::Result<()> {
    match command {
        BlockDeviceCommand::List => {
            let mut devices = client.list::<BlockDevice>().await?;
            devices.sort_by(|left, right| {
                (&left.specification.node, &left.metadata.name)
                    .cmp(&(&right.specification.node, &right.metadata.name))
            });
            print_objects(&devices, format)
        }
        BlockDeviceCommand::Show { name } => {
            print_objects(&[client.get::<BlockDevice>(&name).await?], format)
        }
    }
}
