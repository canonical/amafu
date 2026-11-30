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
    const HEADINGS: &'static [&'static str] = &["NAME", "NODE", "SIZE", "MODEL", "HEALTH", "STATE"];

    fn row(device: &Object<Self>) -> Vec<String> {
        vec![
            device.metadata.name.to_string(),
            device.specification.node.to_string(),
            format!("{} GiB", device.specification.size_bytes >> 30),
            device.specification.model.clone(),
            health(device),
            state(device),
        ]
    }
}

fn health(device: &Object<BlockDevice>) -> String {
    let Some(health) = device.status.health else {
        return String::from("-");
    };
    let verdict = if health.passed { "ok" } else { "failing" };
    let details: Vec<String> = [
        health.reallocated_sectors.filter(|count| *count > 0).map(|count| format!("{count} reallocated")),
        health.media_errors.filter(|count| *count > 0).map(|count| format!("{count} media errors")),
        health.percentage_used.map(|used| format!("{used}% worn")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if details.is_empty() { verdict.to_owned() } else { format!("{verdict} ({})", details.join(", ")) }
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
