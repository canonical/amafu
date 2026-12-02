use std::ffi::CStr;
use std::fs;
use std::path::Path;

use rustix::mount::{MountFlags, mount};

#[derive(Debug, thiserror::Error)]
pub enum EarlyBootError {
    #[error("mounting {target} failed: {cause}")]
    Mount { target: String, cause: std::io::Error },
    #[error("creating {path} failed: {cause}")]
    Directory { path: String, cause: std::io::Error },
    #[error("setting the hostname failed: {0}")]
    Hostname(std::io::Error),
}

struct Mount {
    source: &'static str,
    target: &'static str,
    file_system: &'static str,
    flags: MountFlags,
    data: Option<&'static CStr>,
    is_optional: bool,
}

const RESTRICTED: MountFlags = MountFlags::NOSUID.union(MountFlags::NODEV).union(MountFlags::NOEXEC);

const ESSENTIAL_MOUNTS: &[Mount] = &[
    Mount {
        source: "proc",
        target: "/proc",
        file_system: "proc",
        flags: RESTRICTED,
        data: None,
        is_optional: false,
    },
    Mount {
        source: "sysfs",
        target: "/sys",
        file_system: "sysfs",
        flags: RESTRICTED,
        data: None,
        is_optional: false,
    },
    Mount {
        source: "devtmpfs",
        target: "/dev",
        file_system: "devtmpfs",
        flags: MountFlags::NOSUID,
        data: Some(c"mode=0755"),
        is_optional: false,
    },
    Mount {
        source: "tmpfs",
        target: "/run",
        file_system: "tmpfs",
        flags: MountFlags::NOSUID.union(MountFlags::NODEV),
        data: Some(c"mode=0755"),
        is_optional: false,
    },
    Mount {
        source: "tmpfs",
        target: "/tmp",
        file_system: "tmpfs",
        flags: RESTRICTED,
        data: None,
        is_optional: false,
    },
    Mount {
        source: "cgroup2",
        target: "/sys/fs/cgroup",
        file_system: "cgroup2",
        flags: RESTRICTED,
        data: None,
        is_optional: true,
    },
    Mount {
        source: "efivarfs",
        target: "/sys/firmware/efi/efivars",
        file_system: "efivarfs",
        flags: RESTRICTED.union(MountFlags::RDONLY),
        data: None,
        is_optional: true,
    },
];

fn create_directory(path: &Path) -> Result<(), EarlyBootError> {
    fs::create_dir_all(path)
        .map_err(|cause| EarlyBootError::Directory { path: path.display().to_string(), cause })
}

fn mount_failure(target: &Path) -> impl Fn(rustix::io::Errno) -> EarlyBootError + '_ {
    move |error| EarlyBootError::Mount { target: target.display().to_string(), cause: error.into() }
}

pub fn mount_essential_filesystems() -> Result<(), EarlyBootError> {
    for entry in ESSENTIAL_MOUNTS {
        if !Path::new(entry.target).exists() {
            if entry.is_optional {
                tracing::info!(target = entry.target, "an optional file system has no mount point");
                continue;
            }
            create_directory(Path::new(entry.target))?;
        }
        match mount(entry.source, entry.target, entry.file_system, entry.flags, entry.data) {
            Ok(()) | Err(rustix::io::Errno::BUSY) => {}
            Err(error) if entry.is_optional => {
                tracing::info!(target = entry.target, %error, "an optional file system is unavailable");
            }
            Err(error) => {
                return Err(EarlyBootError::Mount { target: entry.target.to_owned(), cause: error.into() });
            }
        }
    }
    Ok(())
}

pub fn mount_data_partition(device: &Path, target: &Path) -> Result<(), EarlyBootError> {
    create_directory(target)?;
    mount(device, target, "ext4", MountFlags::NOSUID.union(MountFlags::NODEV), None)
        .map_err(mount_failure(target))
}

pub const BOOT_PARTITION_CHECKER: &str = "/usr/bin/fsck.fat";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootPartitionCheck {
    Clean,
    Repaired,
    Unrepaired { reason: String },
}

#[must_use]
pub fn check_outcome(exit_code: Option<i32>, output: &str) -> BootPartitionCheck {
    match exit_code {
        Some(0) => BootPartitionCheck::Clean,
        Some(1) => BootPartitionCheck::Repaired,
        Some(code) => {
            BootPartitionCheck::Unrepaired { reason: format!("the checker ended with {code}: {output}") }
        }
        None => BootPartitionCheck::Unrepaired { reason: String::from("the checker was killed") },
    }
}

#[must_use]
pub fn check_boot_partition(checker: &Path, device: &Path) -> BootPartitionCheck {
    match std::process::Command::new(checker).arg("-a").arg("-w").arg(device).output() {
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            check_outcome(output.status.code(), &text)
        }
        Err(error) => BootPartitionCheck::Unrepaired { reason: format!("the checker cannot run: {error}") },
    }
}

fn is_salvaged_fragment(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() == 12
        && bytes[..4].eq_ignore_ascii_case(b"FSCK")
        && bytes[4..8].iter().all(u8::is_ascii_digit)
        && bytes[8..].eq_ignore_ascii_case(b".REC")
}

pub fn remove_salvaged_fragments(boot_partition: &Path) -> std::io::Result<u64> {
    let mut freed = 0;
    for entry in fs::read_dir(boot_partition)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.file_name().to_str().is_some_and(is_salvaged_fragment) {
            freed += entry.metadata()?.len();
            fs::remove_file(entry.path())?;
        }
    }
    Ok(freed)
}

pub fn mount_boot_partition(device: &Path, target: &Path) -> Result<(), EarlyBootError> {
    create_directory(target)?;
    mount(device, target, "vfat", RESTRICTED, Some(c"fmask=0022,dmask=0022")).map_err(mount_failure(target))
}

pub fn expose_boot_slot(slot_directory: &Path, target: &Path) -> Result<(), EarlyBootError> {
    create_directory(target)?;
    rustix::mount::mount_bind(slot_directory, target).map_err(mount_failure(target))?;
    let read_only =
        MountFlags::BIND.union(MountFlags::RDONLY).union(MountFlags::NOSUID).union(MountFlags::NODEV);
    rustix::mount::mount_remount(target, read_only, c"").map_err(mount_failure(target))
}

pub fn allow_firmware_variable_writes(efivars: &Path) -> Result<(), EarlyBootError> {
    rustix::mount::mount_remount(efivars, RESTRICTED, c"").map_err(mount_failure(efivars))
}

pub fn set_hostname(name: &str) -> Result<(), EarlyBootError> {
    rustix::system::sethostname(name.as_bytes()).map_err(|error| EarlyBootError::Hostname(error.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_boot_partition_check_reports_what_it_did() {
        assert_eq!(check_outcome(Some(0), ""), BootPartitionCheck::Clean);
        assert_eq!(check_outcome(Some(1), "fixed"), BootPartitionCheck::Repaired);
        assert!(matches!(check_outcome(Some(4), "bad"), BootPartitionCheck::Unrepaired { .. }));
        assert!(matches!(check_outcome(None, ""), BootPartitionCheck::Unrepaired { .. }));
    }

    #[test]
    fn only_the_checker_s_salvaged_fragments_are_removed() {
        let partition = tempfile::tempdir().unwrap();
        fs::write(partition.path().join("FSCK0000.REC"), [0; 512]).unwrap();
        fs::write(partition.path().join("fsck0001.rec"), [0; 100]).unwrap();
        fs::write(partition.path().join("FSCKNOTE.REC"), b"kept").unwrap();
        fs::create_dir(partition.path().join("amafu-a")).unwrap();
        fs::write(partition.path().join("amafu-a").join("FSCK0002.REC"), b"kept").unwrap();
        assert_eq!(remove_salvaged_fragments(partition.path()).unwrap(), 612);
        assert!(!partition.path().join("FSCK0000.REC").exists());
        assert!(partition.path().join("FSCKNOTE.REC").exists());
        assert!(partition.path().join("amafu-a").join("FSCK0002.REC").exists());
    }
}
