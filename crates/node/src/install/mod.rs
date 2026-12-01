mod console;
mod joining;
mod machine;
mod network_check;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use amafu_boot_slots::EspLayout;
use amafu_boot_slots::layout::booted_slot;
use amafu_installation::answers::{Answers, ClusterAnswer};
use amafu_installation::creation::first_member_configuration;
use amafu_installation::disk::DiskTools;
use amafu_installation::gpt::PartitionTable;
use amafu_installation::media::{InstallMedia, VerifiedImage};
use amafu_installation::{Installation, Stage};
use amafu_interfaces::ExternalTool;
use amafu_node_configuration::NodeConfiguration;
use amafu_system::boot_entries::{BootEntry, LOADER_PATH, install_boot_entry};
use amafu_system::boot_media::{INSTALLER_PARTITION_NAME, find_partition};
use amafu_system::early_boot::{allow_firmware_variable_writes, expose_boot_slot, mount_boot_partition};
use amafu_system::modules::load_listed_modules;
use joining::Joiner;

const INSTALL_MODE: &str = "amafu.mode=install";
const EFIVARS: &str = "/sys/firmware/efi/efivars";
const BOOT_ENTRY_DESCRIPTION: &str = "Amafu";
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
    println!("amafu installer: {line}");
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
        crate::hardware::load_hardware_drivers();
        if let Some(device) = find_partition(Path::new(SYSFS_BLOCK), INSTALLER_PARTITION_NAME) {
            return Ok(device);
        }
        if started.elapsed() >= STICK_WAIT {
            anyhow::bail!(
                "the installer stick was not found: no partition named {INSTALLER_PARTITION_NAME} appeared"
            );
        }
        tokio::time::sleep(STICK_POLL).await;
    }
}

async fn prepare() -> anyhow::Result<InstallMedia> {
    load_listed_modules(Path::new(MODULES_DIRECTORY), Path::new(EARLY_MODULE_LIST))?;
    say("looking for the installer stick");
    let stick = find_stick().await?;
    crate::hardware::keep_loading_hardware_drivers();
    mount_boot_partition(&stick, Path::new(STICK_MOUNT))?;
    let slot = booted_slot(&std::fs::read_to_string(KERNEL_COMMAND_LINE)?);
    expose_boot_slot(&EspLayout::new(STICK_MOUNT).slot_directory(slot), Path::new(BOOTED_SLOT_MOUNT))?;
    load_listed_modules(Path::new(BOOT_MODULES_DIRECTORY), Path::new(MODULE_LIST))?;
    Ok(InstallMedia::new(STICK_MOUNT))
}

fn configuration_for(
    answers: &Answers,
    image: &VerifiedImage,
    joiner: &Joiner,
) -> anyhow::Result<NodeConfiguration> {
    match &answers.cluster {
        ClusterAnswer::Create { .. } => Ok(first_member_configuration(answers, &image.image_keys)?),
        ClusterAnswer::Join { code, address } => {
            if !joiner.is_checked() {
                joiner.configure(&answers.network)?;
                joiner.check(code, *address, &answers.network).map_err(|error| anyhow::anyhow!(error))?;
            }
            joiner.finish(&answers.node.name, &answers.network)
        }
    }
}

fn write_disk(
    answers: &Answers,
    image: &VerifiedImage,
    joiner: &Joiner,
    report: &mut dyn FnMut(Stage),
) -> anyhow::Result<String> {
    let configuration = configuration_for(answers, image, joiner)?;
    let installation = Installation {
        device: Path::new("/dev").join(&answers.disk.device),
        disk_use: answers.disk.disk_use(),
        work: PathBuf::from(WORK_DIRECTORY),
    };
    let tools = DiskTools {
        mtools: tool("mtools"),
        mke2fs: tool("mke2fs"),
        codepages: Some(Path::new(TOOLS_DIRECTORY).join("gconv")),
    };
    let table = installation.run(tools, image, &configuration, report).map_err(|error| {
        if find_partition(Path::new(SYSFS_BLOCK), INSTALLER_PARTITION_NAME).is_none() {
            anyhow::anyhow!(
                "the installer stick was removed while the disk was written; put it back and start again"
            )
        } else {
            anyhow::Error::from(error)
        }
    })?;
    register_boot_entry(&table);
    Ok(installation.device.display().to_string())
}

fn register_boot_entry(table: &PartitionTable) {
    let Some(boot) = table.partitions.first() else {
        return;
    };
    let entry = BootEntry {
        description: String::from(BOOT_ENTRY_DESCRIPTION),
        partition_number: 1,
        first_sector: boot.first_sector,
        sector_count: boot.last_sector - boot.first_sector + 1,
        partition_guid_le: boot.guid.to_bytes_le(),
        loader_path: LOADER_PATH.to_owned(),
    };
    let written = allow_firmware_variable_writes(Path::new(EFIVARS))
        .map_err(std::io::Error::other)
        .and_then(|()| install_boot_entry(Path::new(EFIVARS), &entry));
    match written {
        Ok(number) => tracing::info!(
            entry = format!("Boot{number:04X}"),
            "the firmware starts Amafu from the disk first"
        ),
        Err(error) => {
            tracing::warn!(%error, "the firmware's boot entry cannot be written; the stick can still start the disk");
        }
    }
}

fn stage_name(stage: Stage) -> &'static str {
    match stage {
        Stage::Staging => "preparing the boot files",
        Stage::Erasing => "erasing the disk",
        Stage::Partitioning => "creating the partitions",
        Stage::Formatting => "formatting amafu-boot and amafu-data",
        Stage::Copying => "writing the boot loader and the image",
        Stage::Checking => "checking the boot partition against what was written",
    }
}

fn keep_failure(logs: &Path, error: &anyhow::Error) {
    let written = std::fs::create_dir_all(logs)
        .and_then(|()| std::fs::write(logs.join("install-failure.txt"), format!("{error:#}\n")));
    if let Err(write_error) = written {
        tracing::warn!(%write_error, "the failure cannot be written to the stick");
    }
}

fn unattended(answers: &Answers, image: &VerifiedImage, joiner: &Joiner) -> anyhow::Result<()> {
    say("installing from the answer file on the stick");
    let device = write_disk(answers, image, joiner, &mut |stage| say(stage_name(stage)))?;
    say(&format!("Amafu {} is installed on {device}", image.image.version));
    Ok(())
}

async fn install(media: InstallMedia) -> anyhow::Result<()> {
    say("checking the image on the stick");
    let image = media.verify()?;
    say(&format!("image {} is signed and intact", image.image.version));
    let joiner = Joiner::new(tokio::runtime::Handle::current());
    if let Some(answers) = Answers::load(&media.answers())? {
        let logs = media.logs();
        return tokio::task::spawn_blocking(move || {
            let outcome = unattended(&answers, &image, &joiner);
            if let Err(error) = &outcome {
                keep_failure(&logs, error);
            }
            outcome
        })
        .await?;
    }
    let facts = machine::facts(&image).await;
    let answers_path = media.answers();
    let logs = media.logs();
    let installing = joiner.clone();
    let install: console::Installer = Arc::new(move |answers: &Answers, report: &mut dyn FnMut(Stage)| {
        answers.save(&answers_path)?;
        let outcome = write_disk(answers, &image, &installing, report);
        if let Err(error) = &outcome {
            keep_failure(&logs, error);
        }
        outcome
    });
    let runtime = tokio::runtime::Handle::current();
    let actions = console::Actions {
        install,
        check_network: Arc::new(move |network, cluster_address| {
            network_check::check_network(&runtime, network, cluster_address)
        }),
        check_invitation: Arc::new(move |code, address, network| joiner.check(code, address, network)),
    };
    tokio::task::spawn_blocking(move || console::run_wizard(facts, &actions)).await??;
    Ok(())
}

pub async fn run_installer() -> anyhow::Result<()> {
    let outcome = match prepare().await {
        Ok(media) => install(media).await.map_err(|error| format!("the installation failed: {error:#}")),
        Err(error) => {
            Err(format!("the installer cannot start, and nothing was written to this machine: {error:#}"))
        }
    };
    if let Err(message) = outcome {
        say(&message);
        loop {
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    }
    say("restarting into the installed system");
    tokio::time::sleep(RESTART_DELAY).await;
    amafu_system::reboot()?;
    Ok(())
}
