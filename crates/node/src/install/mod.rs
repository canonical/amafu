use std::path::{Path, PathBuf};
use std::time::Duration;

use amafu_boot_slots::EspLayout;
use amafu_boot_slots::layout::booted_slot;
use amafu_installation::answers::{Answers, ClusterAnswer};
use amafu_installation::creation::first_member_configuration;
use amafu_installation::disk::DiskTools;
use amafu_installation::media::{InstallMedia, VerifiedImage};
use amafu_installation::{Installation, Stage};
use amafu_interfaces::ExternalTool;
use amafu_node_configuration::NodeConfiguration;
use amafu_system::boot_media::{INSTALLER_PARTITION_NAME, find_partition};
use amafu_system::early_boot::{expose_boot_slot, mount_boot_partition};
use amafu_system::modules::load_listed_modules;
use amafu_system::mount_essential_filesystems;

const INSTALL_MODE: &str = "amafu.mode=install";
const KERNEL_COMMAND_LINE: &str = "/proc/cmdline";
const STICK_MOUNT: &str = "/run/amafu/esp";
const BOOTED_SLOT_MOUNT: &str = "/run/amafu/boot/amafu";
const MODULES_DIRECTORY: &str = "/usr/lib/amafu/modules";
const EARLY_MODULE_LIST: &str = "/usr/lib/amafu/modules/early-load-order";
const BOOT_MODULES_DIRECTORY: &str = "/run/amafu/boot/amafu/modules";
const MODULE_LIST: &str = "/run/amafu/boot/amafu/modules/load-order";
const TOOLS_DIRECTORY: &str = "/run/amafu/boot/amafu/tools";
const WORK_DIRECTORY: &str = "/run/amafu/installation";
const SYSFS_BLOCK: &str = "/sys/class/block";
const STICK_WAIT: Duration = Duration::from_secs(30);
const STICK_POLL: Duration = Duration::from_millis(200);
const RESTART_DELAY: Duration = Duration::from_secs(5);

#[must_use]
pub fn is_install_mode() -> bool {
    std::fs::read_to_string(KERNEL_COMMAND_LINE)
        .is_ok_and(|line| line.split_whitespace().any(|word| word == INSTALL_MODE))
}

fn say(line: &str) {
    println!("{line}");
}

fn tool(name: &str) -> ExternalTool {
    ExternalTool {
        program: Path::new(TOOLS_DIRECTORY).join(name),
        library_directory: Some(Path::new(TOOLS_DIRECTORY).join("lib")),
    }
}

async fn find_stick() -> anyhow::Result<PathBuf> {
    let started = std::time::Instant::now();
    loop {
        if let Some(device) = find_partition(Path::new(SYSFS_BLOCK), INSTALLER_PARTITION_NAME) {
            return Ok(device);
        }
        if started.elapsed() >= STICK_WAIT {
            anyhow::bail!("no partition named {INSTALLER_PARTITION_NAME} appeared");
        }
        tokio::time::sleep(STICK_POLL).await;
    }
}

async fn prepare() -> anyhow::Result<InstallMedia> {
    mount_essential_filesystems()?;
    load_listed_modules(Path::new(MODULES_DIRECTORY), Path::new(EARLY_MODULE_LIST))?;
    let stick = find_stick().await?;
    mount_boot_partition(&stick, Path::new(STICK_MOUNT))?;
    let slot = booted_slot(&std::fs::read_to_string(KERNEL_COMMAND_LINE)?);
    expose_boot_slot(&EspLayout::new(STICK_MOUNT).slot_directory(slot), Path::new(BOOTED_SLOT_MOUNT))?;
    load_listed_modules(Path::new(BOOT_MODULES_DIRECTORY), Path::new(MODULE_LIST))?;
    Ok(InstallMedia::new(STICK_MOUNT))
}

fn configuration_for(answers: &Answers, image: &VerifiedImage) -> anyhow::Result<NodeConfiguration> {
    match &answers.cluster {
        ClusterAnswer::Create { .. } => Ok(first_member_configuration(answers, &image.image_keys)?),
        ClusterAnswer::Join { .. } => anyhow::bail!("joining a cluster is not available yet"),
    }
}

fn stage_name(stage: Stage) -> &'static str {
    match stage {
        Stage::Staging => "Preparing the boot files",
        Stage::Erasing => "Erasing the disk",
        Stage::Partitioning => "Creating the partitions",
        Stage::Formatting => "Formatting amafu-boot and amafu-data",
        Stage::Copying => "Writing the boot loader and the image",
        Stage::Checking => "Checking the boot partition against what was written",
    }
}

async fn install(media: &InstallMedia) -> anyhow::Result<()> {
    say("amafu installer: checking the image on the stick");
    let image = media.verify()?;
    say(&format!("amafu installer: image {} is signed and intact", image.image.version));
    let Some(answers) = Answers::load(&media.answers())? else {
        anyhow::bail!("there is no answer file on the stick");
    };
    amafu_network::configure_underlay(&answers.network.underlay()).await?;
    let configuration = configuration_for(&answers, &image)?;
    let installation = Installation {
        device: Path::new("/dev").join(&answers.disk.device),
        disk_use: answers.disk.disk_use,
        work: PathBuf::from(WORK_DIRECTORY),
    };
    let tools = DiskTools { mtools: tool("mtools"), mke2fs: tool("mke2fs") };
    let device = installation.device.display().to_string();
    let layout = tokio::task::spawn_blocking(move || {
        installation.run(tools, &image, &configuration, &mut |stage| {
            say(&format!("amafu installer: {}", stage_name(stage)))
        })
    })
    .await??;
    say(&format!(
        "amafu installer: Amafu is installed on {device} ({} partitions)",
        layout.partitions().len()
    ));
    Ok(())
}

pub async fn run_installer() -> anyhow::Result<()> {
    let media = prepare().await?;
    if let Err(error) = install(&media).await {
        say(&format!("amafu installer: the installation failed: {error:#}"));
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    }
    say("amafu installer: restarting into the installed system");
    tokio::time::sleep(RESTART_DELAY).await;
    amafu_system::reboot()?;
    Ok(())
}
