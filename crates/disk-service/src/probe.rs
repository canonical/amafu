use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use amafu_system::boot_media::STORAGE_PARTITION_NAME;

use crate::label::{self, DiskLabel};

const SKIPPED_PREFIXES: [&str; 11] =
    ["loop", "ram", "zram", "dm-", "md", "nbd", "ublk", "sr", "fd", "rbd", "zd"];
const PREFERRED_STABLE_NAMES: [&str; 6] = ["wwn-", "nvme-eui", "nvme-", "scsi-", "ata-", "virtio-"];
const SIGNATURE_BYTES: usize = 72 * 1024;
const SECTOR_BYTES: u64 = 512;
const SMALLEST_USEFUL_BYTES: u64 = 1024 * 1024 * 1024;
const STORAGE_SUFFIX: &str = "-storage";

#[derive(Debug, Clone)]
pub struct SystemPaths {
    pub sys_block: PathBuf,
    pub by_id: PathBuf,
    pub mounts: PathBuf,
    pub dev: PathBuf,
}

impl Default for SystemPaths {
    fn default() -> Self {
        Self {
            sys_block: PathBuf::from("/sys/block"),
            by_id: PathBuf::from("/dev/disk/by-id"),
            mounts: PathBuf::from("/proc/self/mounts"),
            dev: PathBuf::from("/dev"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Available,
    Unavailable { reason: String },
    Labelled(DiskLabel),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbedDevice {
    pub kernel_name: String,
    pub stable_path: String,
    pub size_bytes: u64,
    pub model: String,
    pub serial: String,
    pub is_rotational: bool,
    pub availability: Availability,
}

fn read_trimmed(path: &Path) -> String {
    std::fs::read_to_string(path).map(|text| text.trim().to_owned()).unwrap_or_default()
}

fn is_skipped(name: &str) -> bool {
    SKIPPED_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

fn is_network_attached(device: &Path) -> bool {
    let transport = read_trimmed(&device.join("device/transport"));
    !transport.is_empty() && transport != "pcie"
}

fn identifier_text(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || "._-".contains(*character))
        .collect()
}

fn serial_of(device: &Path) -> String {
    let serial = read_trimmed(&device.join("device/serial"));
    if !serial.is_empty() {
        return serial;
    }
    std::fs::read(device.join("device/vpd_pg80"))
        .ok()
        .and_then(|page| page.get(4..).map(|serial| String::from_utf8_lossy(serial).trim().to_owned()))
        .unwrap_or_default()
}

fn derived_stable_name(device: &Path, kernel_name: &str) -> Option<String> {
    let wwid = [device.join("device/wwid"), device.join("wwid")]
        .iter()
        .map(|path| read_trimmed(path))
        .find(|wwid| !wwid.is_empty());
    if let Some(wwid) = wwid {
        return Some(format!("wwid-{}", identifier_text(&wwid)));
    }
    let serial = identifier_text(&serial_of(device));
    if serial.is_empty() {
        return None;
    }
    let bus = if kernel_name.starts_with("nvme") {
        "nvme"
    } else if kernel_name.starts_with("vd") {
        "virtio"
    } else {
        "scsi"
    };
    Some(format!("{bus}-{}_{serial}", identifier_text(&read_trimmed(&device.join("device/model")))))
}

fn ensure_link(link: &Path, kernel_name: &str) -> Option<String> {
    if !link.exists() {
        std::os::unix::fs::symlink(format!("../../{kernel_name}"), link).ok()?;
    }
    Some(link.to_string_lossy().into_owned())
}

fn link_stable_name(by_id: &Path, device: &Path, kernel_name: &str) -> Option<String> {
    let name = derived_stable_name(device, kernel_name)?;
    std::fs::create_dir_all(by_id).ok()?;
    ensure_link(&by_id.join(name), kernel_name)
}

fn stable_name(by_id: &Path, kernel_name: &str) -> Option<String> {
    let mut names: Vec<String> = std::fs::read_dir(by_id)
        .ok()?
        .flatten()
        .filter(|entry| {
            std::fs::read_link(entry.path())
                .is_ok_and(|target| target.file_name().is_some_and(|name| name == kernel_name))
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_by_key(|name| {
        PREFERRED_STABLE_NAMES.iter().position(|prefix| name.starts_with(prefix)).unwrap_or(usize::MAX)
    });
    names.into_iter().next().map(|name| by_id.join(name).to_string_lossy().into_owned())
}

fn has_partitions(device: &Path, kernel_name: &str) -> bool {
    std::fs::read_dir(device).into_iter().flatten().flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        name.len() > kernel_name.len() && name.starts_with(kernel_name)
    })
}

fn holders(device: &Path) -> Vec<String> {
    std::fs::read_dir(device.join("holders"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

fn is_mounted(mounts: &str, kernel_name: &str) -> bool {
    let device = format!("/dev/{kernel_name}");
    mounts
        .lines()
        .any(|line| line.split_whitespace().next().is_some_and(|source| source.starts_with(&device)))
}

fn bytes_at(block: &[u8], offset: usize, expected: &[u8]) -> bool {
    block.get(offset..offset + expected.len()) == Some(expected)
}

#[must_use]
pub fn signature(block: &[u8]) -> Option<&'static str> {
    let signatures: [(usize, &[u8], &'static str); 8] = [
        (512, b"EFI PART", "GPT partition table"),
        (1080, &[0x53, 0xef], "ext filesystem"),
        (0, b"XFSB", "XFS filesystem"),
        (0x10040, b"_BHRfS_M", "Btrfs filesystem"),
        (536, b"LVM2 001", "LVM physical volume"),
        (4086, b"SWAPSPACE2", "swap area"),
        (0x8001, b"CD001", "ISO 9660 image"),
        (510, &[0x55, 0xaa], "MBR partition table"),
    ];
    signatures
        .iter()
        .find(|(offset, expected, _)| bytes_at(block, *offset, expected))
        .map(|(_, _, kind)| *kind)
}

fn first_bytes(device: &Path) -> std::io::Result<Vec<u8>> {
    let mut block = Vec::with_capacity(SIGNATURE_BYTES);
    File::open(device)?.take(SIGNATURE_BYTES as u64).read_to_end(&mut block)?;
    Ok(block)
}

fn availability(
    paths: &SystemPaths,
    device: &Path,
    kernel_name: &str,
    size_bytes: u64,
    mounts: &str,
) -> Availability {
    let unavailable = |reason: String| Availability::Unavailable { reason };
    if size_bytes < SMALLEST_USEFUL_BYTES {
        return unavailable(String::from("it is smaller than 1 GiB"));
    }
    if has_partitions(device, kernel_name) {
        return unavailable(String::from("it has partitions"));
    }
    if let Some(holder) = holders(device).into_iter().next() {
        return unavailable(format!("it is in use by {holder}"));
    }
    if is_mounted(mounts, kernel_name) {
        return unavailable(String::from("it is mounted"));
    }
    let block = match first_bytes(&paths.dev.join(kernel_name)) {
        Ok(block) => block,
        Err(error) => return unavailable(format!("it cannot be read: {error}")),
    };
    if label::has_label(&block) {
        return match label::read_label(&paths.dev.join(kernel_name)) {
            Ok(Some(found)) if label::is_understood(&found) => Availability::Labelled(found),
            Ok(Some(found)) => {
                unavailable(format!("it was labelled by a newer Amafu, in disk format {}", found.format))
            }
            Ok(None) | Err(_) => unavailable(String::from("it has a damaged Amafu label")),
        };
    }
    match signature(&block) {
        Some(kind) => unavailable(format!("it holds a {kind}")),
        None => Availability::Available,
    }
}

fn probe_device(paths: &SystemPaths, kernel_name: &str, mounts: &str) -> Option<ProbedDevice> {
    let device = paths.sys_block.join(kernel_name);
    if is_skipped(kernel_name)
        || read_trimmed(&device.join("removable")) == "1"
        || is_network_attached(&device)
    {
        return None;
    }
    let stable_path = stable_name(&paths.by_id, kernel_name)
        .or_else(|| link_stable_name(&paths.by_id, &device, kernel_name))?;
    let size_bytes = read_trimmed(&device.join("size")).parse::<u64>().ok()? * SECTOR_BYTES;
    Some(ProbedDevice {
        kernel_name: kernel_name.to_owned(),
        stable_path,
        size_bytes,
        model: read_trimmed(&device.join("device/model")),
        serial: read_trimmed(&device.join("device/serial")),
        is_rotational: read_trimmed(&device.join("queue/rotational")) == "1",
        availability: availability(paths, &device, kernel_name, size_bytes, mounts),
    })
}

fn storage_partition(disk_directory: &Path) -> Option<String> {
    let wanted = format!("PARTNAME={STORAGE_PARTITION_NAME}");
    std::fs::read_dir(disk_directory).ok()?.flatten().find_map(|entry| {
        let uevent = std::fs::read_to_string(entry.path().join("uevent")).ok()?;
        uevent.lines().any(|line| line == wanted).then(|| entry.file_name().to_string_lossy().into_owned())
    })
}

fn probe_storage_partition(paths: &SystemPaths, disk: &ProbedDevice, mounts: &str) -> Option<ProbedDevice> {
    let disk_directory = paths.sys_block.join(&disk.kernel_name);
    let kernel_name = storage_partition(&disk_directory)?;
    let partition = disk_directory.join(&kernel_name);
    let stable_path = ensure_link(Path::new(&format!("{}{STORAGE_SUFFIX}", disk.stable_path)), &kernel_name)?;
    let size_bytes = read_trimmed(&partition.join("size")).parse::<u64>().ok()? * SECTOR_BYTES;
    let availability = availability(paths, &partition, &kernel_name, size_bytes, mounts);
    Some(ProbedDevice {
        kernel_name,
        stable_path,
        size_bytes,
        model: disk.model.clone(),
        serial: disk.serial.clone(),
        is_rotational: disk.is_rotational,
        availability,
    })
}

pub fn probe(paths: &SystemPaths) -> std::io::Result<Vec<ProbedDevice>> {
    let mounts = std::fs::read_to_string(&paths.mounts).unwrap_or_default();
    let mut devices = Vec::new();
    for entry in std::fs::read_dir(&paths.sys_block)?.flatten() {
        let Some(disk) = probe_device(paths, &entry.file_name().to_string_lossy(), &mounts) else {
            continue;
        };
        devices.extend(probe_storage_partition(paths, &disk, &mounts));
        devices.push(disk);
    }
    devices.sort_by(|left, right| left.stable_path.cmp(&right.stable_path));
    Ok(devices)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use amafu_domain::{ObjectId, ObjectName};

    use super::*;

    struct FakeSystem {
        root: tempfile::TempDir,
    }

    impl FakeSystem {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            for directory in ["sys/block", "dev/disk/by-id", "proc"] {
                std::fs::create_dir_all(root.path().join(directory)).unwrap();
            }
            std::fs::write(root.path().join("proc/mounts"), "").unwrap();
            Self { root }
        }

        fn paths(&self) -> SystemPaths {
            SystemPaths {
                sys_block: self.root.path().join("sys/block"),
                by_id: self.root.path().join("dev/disk/by-id"),
                mounts: self.root.path().join("proc/mounts"),
                dev: self.root.path().join("dev"),
            }
        }

        fn disk(&self, name: &str, stable_name: &str, gigabytes: u64, first_bytes: &[u8]) {
            let device = self.root.path().join("sys/block").join(name);
            std::fs::create_dir_all(device.join("device")).unwrap();
            std::fs::create_dir_all(device.join("queue")).unwrap();
            std::fs::create_dir_all(device.join("holders")).unwrap();
            std::fs::write(device.join("size"), (gigabytes * 1024 * 1024 * 2).to_string()).unwrap();
            std::fs::write(device.join("removable"), "0").unwrap();
            std::fs::write(device.join("queue/rotational"), "0").unwrap();
            std::fs::write(device.join("device/model"), "QEMU HARDDISK  \n").unwrap();
            let mut contents = first_bytes.to_vec();
            contents.resize(SIGNATURE_BYTES, 0);
            std::fs::write(self.root.path().join("dev").join(name), contents).unwrap();
            symlink(format!("../../{name}"), self.root.path().join("dev/disk/by-id").join(stable_name))
                .unwrap();
        }
    }

    fn availability_of(system: &FakeSystem, name: &str) -> Availability {
        probe(&system.paths())
            .unwrap()
            .into_iter()
            .find(|device| device.kernel_name == name)
            .unwrap()
            .availability
    }

    #[test]
    fn a_blank_disk_is_offered_under_its_stable_name() {
        let system = FakeSystem::new();
        system.disk("sdb", "scsi-0QEMU_QEMU_HARDDISK_lxd_storage-1", 20, &[]);
        let devices = probe(&system.paths()).unwrap();
        assert_eq!(devices.len(), 1);
        assert!(devices[0].stable_path.ends_with("/dev/disk/by-id/scsi-0QEMU_QEMU_HARDDISK_lxd_storage-1"));
        assert_eq!(devices[0].size_bytes, 20 * 1024 * 1024 * 1024);
        assert_eq!(devices[0].model, "QEMU HARDDISK");
        assert_eq!(devices[0].availability, Availability::Available);
    }

    #[test]
    fn a_disk_with_data_on_it_is_never_offered() {
        let system = FakeSystem::new();
        let mut ext4 = vec![0_u8; 2048];
        ext4[1080] = 0x53;
        ext4[1081] = 0xef;
        system.disk("sdc", "scsi-old-data", 20, &ext4);
        assert_eq!(
            availability_of(&system, "sdc"),
            Availability::Unavailable { reason: String::from("it holds a ext filesystem") }
        );
    }

    #[test]
    fn a_disk_with_partitions_or_too_small_is_explained() {
        let system = FakeSystem::new();
        system.disk("sda", "scsi-boot", 20, &[]);
        std::fs::create_dir_all(system.root.path().join("sys/block/sda/sda1")).unwrap();
        system.disk("sdd", "scsi-tiny", 0, &[]);
        assert_eq!(
            availability_of(&system, "sda"),
            Availability::Unavailable { reason: String::from("it has partitions") }
        );
        assert_eq!(
            availability_of(&system, "sdd"),
            Availability::Unavailable { reason: String::from("it is smaller than 1 GiB") }
        );
    }

    #[test]
    fn a_storage_partition_on_the_install_disk_is_offered_as_its_own_device() {
        let system = FakeSystem::new();
        system.disk("sda", "scsi-0QEMU_QEMU_HARDDISK_lxd_root", 100, &[]);
        let partitions =
            [("sda1", "amafu-boot", 1), ("sda2", "amafu-data", 64), ("sda3", "amafu-storage", 35)];
        for (name, label, gigabytes) in partitions {
            let directory = system.root.path().join("sys/block/sda").join(name);
            std::fs::create_dir_all(directory.join("holders")).unwrap();
            std::fs::write(directory.join("uevent"), format!("DEVNAME={name}\nPARTNAME={label}\n")).unwrap();
            std::fs::write(directory.join("size"), (gigabytes * 1024 * 1024 * 2).to_string()).unwrap();
            std::fs::write(system.root.path().join("dev").join(name), vec![0_u8; SIGNATURE_BYTES]).unwrap();
        }
        let devices = probe(&system.paths()).unwrap();
        assert_eq!(devices.len(), 2);
        let storage = devices.iter().find(|device| device.kernel_name == "sda3").unwrap();
        assert!(storage.stable_path.ends_with("/dev/disk/by-id/scsi-0QEMU_QEMU_HARDDISK_lxd_root-storage"));
        assert_eq!(std::fs::read_link(&storage.stable_path).unwrap(), Path::new("../../sda3"));
        assert_eq!(storage.size_bytes, 35 * 1024 * 1024 * 1024);
        assert_eq!(storage.availability, Availability::Available);
        assert_eq!(
            amafu_domain::kinds::block_device::block_device_name(
                &amafu_domain::NodeName::new("node-1").unwrap(),
                &storage.stable_path
            )
            .as_str(),
            "node-1-scsi-0qemu-qemu-harddisk-lxd-root-storage"
        );
        assert_eq!(
            availability_of(&system, "sda"),
            Availability::Unavailable { reason: String::from("it has partitions") }
        );
    }

    #[test]
    fn a_disk_amafu_already_owns_is_recognised_by_its_label() {
        let system = FakeSystem::new();
        let owned =
            DiskLabel::new(ObjectName::new("pool").unwrap(), ObjectId::from_uuid(uuid::Uuid::from_u128(1)));
        system.disk("sde", "scsi-owned", 20, &label::encode(&owned));
        assert_eq!(availability_of(&system, "sde"), Availability::Labelled(owned));
    }

    #[test]
    fn a_node_without_udev_links_a_stable_name_from_the_disk_identity() {
        let system = FakeSystem::new();
        let device = system.root.path().join("sys/block/sdf");
        std::fs::create_dir_all(device.join("device")).unwrap();
        std::fs::write(device.join("size"), (20_u64 * 1024 * 1024 * 2).to_string()).unwrap();
        std::fs::write(device.join("device/model"), "QEMU HARDDISK   \n").unwrap();
        std::fs::write(device.join("device/vpd_pg80"), b"\x00\x80\x00\x0blxd_storage").unwrap();
        std::fs::write(system.root.path().join("dev/sdf"), vec![0_u8; SIGNATURE_BYTES]).unwrap();
        let devices = probe(&system.paths()).unwrap();
        assert_eq!(devices.len(), 1);
        assert!(
            devices[0].stable_path.ends_with("/dev/disk/by-id/scsi-QEMU_HARDDISK_lxd_storage"),
            "{}",
            devices[0].stable_path
        );
        assert!(std::fs::read_link(&devices[0].stable_path).is_ok());
    }

    #[test]
    fn virtual_devices_and_disks_without_a_stable_name_are_left_out() {
        let system = FakeSystem::new();
        system.disk("loop0", "loop-thing", 20, &[]);
        std::fs::create_dir_all(system.root.path().join("sys/block/sdz")).unwrap();
        std::fs::write(system.root.path().join("sys/block/sdz/size"), "41943040").unwrap();
        assert_eq!(probe(&system.paths()).unwrap(), Vec::new());
    }
}
