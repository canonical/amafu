use std::path::Path;
use std::time::Duration;

use amafu_install_wizard::facts::{DiskFact, InterfaceFact, MachineFacts};
use amafu_installation::media::VerifiedImage;
use amafu_system::boot_media::INSTALLER_PARTITION_NAME;
use amafu_system::host::{capacity, host_cpu_flags};

const SYSFS_BLOCK: &str = "/sys/class/block";
const SYSFS_NET: &str = "/sys/class/net";
const PROC: &str = "/proc";
const SECURE_BOOT_VARIABLE: &str =
    "/sys/firmware/efi/efivars/SecureBoot-8be4df61-93ca-11d2-aa0d-00e098032b8c";
const SKIPPED_DISKS: [&str; 6] = ["loop", "ram", "zram", "sr", "dm-", "md"];
const LINK_SETTLE: Duration = Duration::from_secs(3);
const SECTOR_BYTES: u64 = 512;

fn read_trimmed(path: &Path) -> String {
    std::fs::read_to_string(path).map(|text| text.trim().to_owned()).unwrap_or_default()
}

fn partition_name(partition: &Path) -> Option<String> {
    std::fs::read_to_string(partition.join("uevent"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("PARTNAME=").map(str::to_owned))
}

fn partitions(disk: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(disk) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.join("partition").exists())
        .map(|path| partition_name(&path).unwrap_or_default())
        .collect()
}

fn disk_class(name: &str, disk: &Path) -> String {
    let device = std::fs::canonicalize(disk).unwrap_or_default();
    let class = if device.to_string_lossy().contains("/usb") {
        "usb"
    } else if name.starts_with("nvme") {
        "nvme"
    } else if read_trimmed(&disk.join("queue/rotational")) == "1" {
        "hdd"
    } else {
        "ssd"
    };
    class.to_owned()
}

fn disk_fact(name: &str) -> Option<DiskFact> {
    let disk = Path::new(SYSFS_BLOCK).join(name);
    if SKIPPED_DISKS.iter().any(|prefix| name.starts_with(prefix)) || disk.join("partition").exists() {
        return None;
    }
    let size_bytes = read_trimmed(&disk.join("size")).parse::<u64>().ok()? * SECTOR_BYTES;
    if size_bytes == 0 {
        return None;
    }
    let partitions = partitions(&disk);
    let serial = [disk.join("serial"), disk.join("device/serial")]
        .iter()
        .map(|path| read_trimmed(path))
        .find(|serial| !serial.is_empty())
        .unwrap_or_default();
    Some(DiskFact {
        name: name.to_owned(),
        size_bytes,
        class: disk_class(name, &disk),
        model: read_trimmed(&disk.join("device/model")),
        serial,
        is_installer: partitions.iter().any(|partition| partition == INSTALLER_PARTITION_NAME),
        partitions,
    })
}

fn disks() -> Vec<DiskFact> {
    let Ok(entries) = std::fs::read_dir(SYSFS_BLOCK) else {
        return Vec::new();
    };
    let mut disks: Vec<DiskFact> =
        entries.flatten().filter_map(|entry| disk_fact(&entry.file_name().to_string_lossy())).collect();
    disks.sort_by(|left, right| left.name.cmp(&right.name));
    disks
}

fn physical_interfaces() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(SYSFS_NET) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().join("device").exists())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn interface_fact(name: String) -> InterfaceFact {
    let interface = Path::new(SYSFS_NET).join(&name);
    InterfaceFact {
        has_link: read_trimmed(&interface.join("carrier")) == "1",
        speed_megabits: read_trimmed(&interface.join("speed")).parse().ok().filter(|speed| *speed > 0),
        mac: read_trimmed(&interface.join("address")),
        name,
    }
}

async fn interfaces() -> Vec<InterfaceFact> {
    let names = physical_interfaces();
    for name in &names {
        if let Err(error) = amafu_network::bring_up(Some(name)).await {
            tracing::warn!(interface = %name, %error, "the interface cannot be brought up");
        }
    }
    tokio::time::sleep(LINK_SETTLE).await;
    names.into_iter().map(interface_fact).collect()
}

fn processors() -> (String, bool) {
    let cpuinfo = std::fs::read_to_string(Path::new(PROC).join("cpuinfo")).unwrap_or_default();
    let model = cpuinfo
        .lines()
        .find_map(|line| line.strip_prefix("model name").and_then(|rest| rest.split_once(':')))
        .map(|(_, model)| model.trim().to_owned())
        .unwrap_or_default();
    let flags = host_cpu_flags(Path::new(PROC));
    let extension = if flags.iter().any(|flag| flag == "vmx") {
        Some("VT-x")
    } else if flags.iter().any(|flag| flag == "svm") {
        Some("AMD-V")
    } else {
        None
    };
    let count = capacity(Path::new(PROC)).cpu_count;
    let text = format!("{count} × {model}{}", extension.map_or_else(String::new, |name| format!(", {name}")));
    (text, extension.is_some())
}

fn secure_boot() -> Option<bool> {
    std::fs::read(SECURE_BOOT_VARIABLE).ok().and_then(|bytes| bytes.get(4).map(|state| *state == 1))
}

fn clock() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02} UTC",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute()
    )
}

pub async fn facts(image: &VerifiedImage) -> MachineFacts {
    let (processors, has_virtualisation) = processors();
    let memory_bytes = capacity(Path::new(PROC)).memory_mebibytes * 1024 * 1024;
    MachineFacts {
        version: image.image.version.to_string(),
        signed_by: image.image_keys.first().map(|key| key.chars().take(16).collect()).unwrap_or_default(),
        secure_boot: secure_boot(),
        processors,
        has_virtualisation,
        memory_bytes,
        clock: clock(),
        disks: disks(),
        interfaces: interfaces().await,
    }
}
