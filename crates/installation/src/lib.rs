pub mod answers;
pub mod configuration;
pub mod creation;
pub mod disk;
pub mod esp;
pub mod gpt;
pub mod layout;
pub mod media;

use std::path::{Path, PathBuf};

use crate::disk::{DiskError, DiskTools, DiskWriter, disk_bytes};
use crate::gpt::PartitionTable;
use crate::layout::{DiskLayout, DiskUse, LayoutError};
use crate::media::VerifiedImage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Staging,
    Erasing,
    Partitioning,
    Formatting,
    Copying,
    Checking,
}

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error(transparent)]
    Layout(#[from] LayoutError),
    #[error(transparent)]
    Disk(#[from] DiskError),
    #[error("the boot files cannot be prepared: {0}")]
    Staging(std::io::Error),
}

#[derive(Debug, Clone)]
pub struct Installation {
    pub device: PathBuf,
    pub disk_use: DiskUse,
    pub work: PathBuf,
}

impl Installation {
    pub fn layout(&self) -> Result<DiskLayout, InstallError> {
        Ok(DiskLayout::plan(disk_bytes(&self.device)?, self.disk_use)?)
    }

    pub fn run(
        &self,
        tools: DiskTools,
        image: &VerifiedImage,
        configuration: &amafu_node_configuration::NodeConfiguration,
        report: &mut dyn FnMut(Stage),
    ) -> Result<PartitionTable, InstallError> {
        let layout = self.layout()?;
        let table = layout.table();
        let staging = self.work.join("boot");
        report(Stage::Staging);
        esp::stage(&staging, image, configuration).map_err(InstallError::Staging)?;
        let writer = DiskWriter::open(&self.device, tools)?;
        report(Stage::Erasing);
        writer.erase(&layout)?;
        report(Stage::Partitioning);
        writer.partition(&table)?;
        report(Stage::Formatting);
        writer.format(&layout)?;
        report(Stage::Copying);
        writer.copy_boot_files(&layout, &staging)?;
        report(Stage::Checking);
        writer.check_boot_files(&layout, &staging, &self.work.join("read-back"))?;
        let _ = std::fs::remove_dir_all(&staging);
        Ok(table)
    }
}

#[must_use]
pub fn work_directory(root: &Path) -> PathBuf {
    root.join("installation")
}
