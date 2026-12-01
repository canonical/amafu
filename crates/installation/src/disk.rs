use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use amafu_interfaces::ExternalTool;
use sha2::{Digest, Sha256};

use crate::gpt::{self, PartitionTable};
use crate::layout::{DiskLayout, MEBIBYTE, Partition};

const BOOT_VOLUME_LABEL: &str = "AMAFU-BOOT";
const DATA_VOLUME_LABEL: &str = "amafu-data";
const TRACKS_PER_CYLINDER: &str = "64";
const SECTORS_PER_TRACK: &str = "32";

#[derive(Debug, thiserror::Error)]
pub enum DiskError {
    #[error("{0} cannot be written: {1}")]
    Device(String, std::io::Error),
    #[error("{tool} failed: {output}")]
    Tool { tool: String, output: String },
    #[error("the boot partition does not read back as written: {0}")]
    Mismatch(String),
}

#[derive(Debug, Clone)]
pub struct DiskTools {
    pub mtools: ExternalTool,
    pub mke2fs: ExternalTool,
    pub codepages: Option<PathBuf>,
}

const CODEPAGES_VARIABLE: &str = "GCONV_PATH";

pub fn disk_bytes(device: &Path) -> Result<u64, DiskError> {
    let failure = |error| DiskError::Device(device.display().to_string(), error);
    let mut file = File::open(device).map_err(failure)?;
    file.seek(SeekFrom::End(0)).map_err(failure)
}

fn run(tool: &ExternalTool, arguments: &[String]) -> Result<(), DiskError> {
    run_command(tool, tool.command(), arguments)
}

fn run_command(
    tool: &ExternalTool,
    mut command: std::process::Command,
    arguments: &[String],
) -> Result<(), DiskError> {
    let output = command.args(arguments).output().map_err(|error| DiskError::Tool {
        tool: tool.program.display().to_string(),
        output: error.to_string(),
    })?;
    if output.status.success() {
        return Ok(());
    }
    Err(DiskError::Tool {
        tool: format!(
            "{} {}",
            tool.program.display(),
            arguments.iter().take(2).cloned().collect::<Vec<_>>().join(" ")
        ),
        output: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    })
}

fn image_argument(device: &Path, partition: &Partition) -> String {
    format!("{}@@{}", device.display(), partition.offset_bytes)
}

pub struct DiskWriter {
    device: PathBuf,
    file: File,
    tools: DiskTools,
}

impl DiskWriter {
    pub fn open(device: &Path, tools: DiskTools) -> Result<Self, DiskError> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(device)
            .map_err(|error| DiskError::Device(device.display().to_string(), error))?;
        Ok(Self { device: device.to_path_buf(), file, tools })
    }

    fn failure(&self, error: std::io::Error) -> DiskError {
        DiskError::Device(self.device.display().to_string(), error)
    }

    fn zero(&self, offset: u64, length: u64) -> Result<(), DiskError> {
        let zeros = vec![0_u8; usize::try_from(length).unwrap_or_default()];
        self.file.write_all_at(&zeros, offset).map_err(|error| self.failure(error))
    }

    pub fn erase(&self, layout: &DiskLayout) -> Result<(), DiskError> {
        self.zero(0, MEBIBYTE)?;
        self.zero(layout.disk_bytes - MEBIBYTE, MEBIBYTE)?;
        for partition in layout.partitions() {
            self.zero(partition.offset_bytes, MEBIBYTE.min(partition.size_bytes))?;
        }
        self.file.sync_all().map_err(|error| self.failure(error))
    }

    pub fn partition(&self, table: &PartitionTable) -> Result<(), DiskError> {
        let written = gpt::write(table);
        self.file.write_all_at(&written.head, 0).map_err(|error| self.failure(error))?;
        self.file.write_all_at(&written.tail, written.tail_offset).map_err(|error| self.failure(error))?;
        self.file.sync_all().map_err(|error| self.failure(error))
    }

    fn mtools(&self, arguments: &[String]) -> Result<(), DiskError> {
        let mut command = self.tools.mtools.command();
        if let Some(codepages) = &self.tools.codepages {
            command.env(CODEPAGES_VARIABLE, codepages);
        }
        run_command(&self.tools.mtools, command, arguments)
    }

    pub fn format(&self, layout: &DiskLayout) -> Result<(), DiskError> {
        let sectors = (layout.boot.size_bytes / gpt::SECTOR_BYTES).to_string();
        self.mtools(&[
            String::from("-c"),
            String::from("mformat"),
            String::from("-i"),
            image_argument(&self.device, &layout.boot),
            String::from("-F"),
            String::from("-v"),
            BOOT_VOLUME_LABEL.to_owned(),
            String::from("-T"),
            sectors,
            String::from("-h"),
            TRACKS_PER_CYLINDER.to_owned(),
            String::from("-s"),
            SECTORS_PER_TRACK.to_owned(),
            String::from("::"),
        ])?;
        run(
            &self.tools.mke2fs,
            &[
                String::from("-t"),
                String::from("ext4"),
                String::from("-q"),
                String::from("-F"),
                String::from("-L"),
                DATA_VOLUME_LABEL.to_owned(),
                String::from("-E"),
                format!("offset={}", layout.data.offset_bytes),
                self.device.display().to_string(),
                format!("{}k", layout.data.size_bytes / 1024),
            ],
        )
    }

    pub fn copy_boot_files(&self, layout: &DiskLayout, staging: &Path) -> Result<(), DiskError> {
        let entries = std::fs::read_dir(staging).map_err(|error| self.failure(error))?;
        for entry in entries {
            let entry = entry.map_err(|error| self.failure(error))?;
            self.mtools(&[
                String::from("-c"),
                String::from("mcopy"),
                String::from("-s"),
                String::from("-Q"),
                String::from("-i"),
                image_argument(&self.device, &layout.boot),
                entry.path().display().to_string(),
                String::from("::/"),
            ])?;
        }
        self.file.sync_all().map_err(|error| self.failure(error))
    }

    pub fn check_boot_files(
        &self,
        layout: &DiskLayout,
        staging: &Path,
        read_back: &Path,
    ) -> Result<u64, DiskError> {
        if read_back.exists() {
            std::fs::remove_dir_all(read_back).map_err(|error| self.failure(error))?;
        }
        std::fs::create_dir_all(read_back).map_err(|error| self.failure(error))?;
        self.mtools(&[
            String::from("-c"),
            String::from("mcopy"),
            String::from("-s"),
            String::from("-n"),
            String::from("-i"),
            image_argument(&self.device, &layout.boot),
            String::from("::/*"),
            read_back.display().to_string(),
        ])?;
        let expected = digests(staging).map_err(|error| self.failure(error))?;
        let found = digests(read_back).map_err(|error| self.failure(error))?;
        let _ = std::fs::remove_dir_all(read_back);
        if let Some(path) = expected.keys().find(|path| expected.get(*path) != found.get(*path)) {
            return Err(DiskError::Mismatch(path.clone()));
        }
        Ok(expected.len() as u64)
    }
}

fn digests(root: &Path) -> std::io::Result<BTreeMap<String, String>> {
    let mut found = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let mut hasher = Sha256::new();
            let mut file = File::open(&path)?;
            let mut buffer = vec![0_u8; usize::try_from(MEBIBYTE).unwrap_or_default()];
            loop {
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
            let relative = path.strip_prefix(root).map_err(std::io::Error::other)?;
            found.insert(relative.display().to_string().to_ascii_lowercase(), hex::encode(hasher.finalize()));
        }
    }
    Ok(found)
}
