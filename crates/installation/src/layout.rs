use amafu_system::boot_media::{BOOT_PARTITION_NAME, DATA_PARTITION_NAME, STORAGE_PARTITION_NAME};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::gpt::{GptPartition, PartitionKind, PartitionTable, SECTOR_BYTES, last_usable_sector};

pub const MEBIBYTE: u64 = 1024 * 1024;
pub const GIBIBYTE: u64 = 1024 * MEBIBYTE;
pub const BOOT_BYTES: u64 = 256 * MEBIBYTE;
pub const SMALLEST_DATA_BYTES: u64 = 64 * GIBIBYTE;
pub const SMALLEST_WHOLE_DATA_BYTES: u64 = 16 * GIBIBYTE;
const ALIGNMENT_SECTORS: u64 = MEBIBYTE / SECTOR_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "use")]
pub enum DiskUse {
    #[default]
    Whole,
    Split {
        data_gibibytes: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LayoutError {
    #[error("the disk holds {have} GiB; Amafu needs at least {needed} GiB")]
    TooSmall { have: u64, needed: u64 },
    #[error("Amafu's data needs at least {SMALLEST_DATA_GIB} GiB when the disk is split")]
    DataTooSmall,
    #[error("splitting leaves no room for distributed storage")]
    NothingLeft,
}

const SMALLEST_DATA_GIB: u64 = SMALLEST_DATA_BYTES / GIBIBYTE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Partition {
    pub name: &'static str,
    pub kind: PartitionKind,
    pub offset_bytes: u64,
    pub size_bytes: u64,
}

impl Partition {
    fn table_entry(&self) -> GptPartition {
        let first_sector = self.offset_bytes / SECTOR_BYTES;
        GptPartition {
            name: self.name.to_owned(),
            kind: self.kind,
            first_sector,
            last_sector: first_sector + self.size_bytes / SECTOR_BYTES - 1,
            guid: Uuid::new_v4(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskLayout {
    pub disk_bytes: u64,
    pub boot: Partition,
    pub data: Partition,
    pub storage: Option<Partition>,
}

fn align_down(sector: u64) -> u64 {
    sector / ALIGNMENT_SECTORS * ALIGNMENT_SECTORS
}

impl DiskLayout {
    pub fn plan(disk_bytes: u64, disk_use: DiskUse) -> Result<Self, LayoutError> {
        let disk_sectors = disk_bytes / SECTOR_BYTES;
        let start = ALIGNMENT_SECTORS * SECTOR_BYTES;
        let end =
            (align_down(last_usable_sector(disk_sectors.max(ALIGNMENT_SECTORS * 4)) + 1)) * SECTOR_BYTES;
        let available = end.saturating_sub(start + BOOT_BYTES);
        let needed = match disk_use {
            DiskUse::Whole => SMALLEST_WHOLE_DATA_BYTES,
            DiskUse::Split { .. } => SMALLEST_DATA_BYTES,
        };
        if available < needed {
            return Err(LayoutError::TooSmall {
                have: disk_bytes / GIBIBYTE,
                needed: (needed + BOOT_BYTES).div_ceil(GIBIBYTE),
            });
        }
        let boot = Partition {
            name: BOOT_PARTITION_NAME,
            kind: PartitionKind::EfiSystem,
            offset_bytes: start,
            size_bytes: BOOT_BYTES,
        };
        let data_offset = start + BOOT_BYTES;
        let data_bytes = match disk_use {
            DiskUse::Whole => available,
            DiskUse::Split { data_gibibytes } => {
                let wanted = data_gibibytes * GIBIBYTE;
                if wanted < SMALLEST_DATA_BYTES {
                    return Err(LayoutError::DataTooSmall);
                }
                if wanted + MEBIBYTE > available {
                    return Err(LayoutError::NothingLeft);
                }
                wanted
            }
        };
        let data = Partition {
            name: DATA_PARTITION_NAME,
            kind: PartitionKind::LinuxFilesystem,
            offset_bytes: data_offset,
            size_bytes: data_bytes,
        };
        let storage = (data_bytes < available).then(|| Partition {
            name: STORAGE_PARTITION_NAME,
            kind: PartitionKind::LinuxFilesystem,
            offset_bytes: data_offset + data_bytes,
            size_bytes: available - data_bytes,
        });
        Ok(Self { disk_bytes, boot, data, storage })
    }

    #[must_use]
    pub fn partitions(&self) -> Vec<Partition> {
        [Some(self.boot), Some(self.data), self.storage].into_iter().flatten().collect()
    }

    #[must_use]
    pub fn table(&self) -> PartitionTable {
        PartitionTable {
            disk_guid: Uuid::new_v4(),
            disk_sectors: self.disk_bytes / SECTOR_BYTES,
            partitions: self.partitions().iter().map(Partition::table_entry).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_disk_gives_everything_after_the_boot_partition_to_data() {
        let layout = DiskLayout::plan(1000 * GIBIBYTE, DiskUse::Whole).unwrap();
        assert_eq!(layout.boot.offset_bytes, MEBIBYTE);
        assert_eq!(layout.boot.size_bytes, BOOT_BYTES);
        assert_eq!(layout.data.offset_bytes, MEBIBYTE + BOOT_BYTES);
        assert!(layout.data.size_bytes > 999 * GIBIBYTE);
        assert_eq!(layout.storage, None);
        assert!(layout.data.offset_bytes + layout.data.size_bytes <= 1000 * GIBIBYTE - 33 * 512);
    }

    #[test]
    fn a_split_disk_leaves_the_rest_for_distributed_storage() {
        let layout = DiskLayout::plan(1000 * GIBIBYTE, DiskUse::Split { data_gibibytes: 200 }).unwrap();
        assert_eq!(layout.data.size_bytes, 200 * GIBIBYTE);
        let storage = layout.storage.unwrap();
        assert_eq!(storage.offset_bytes, layout.data.offset_bytes + 200 * GIBIBYTE);
        assert!(storage.size_bytes > 799 * GIBIBYTE);
        assert_eq!(layout.table().partitions.len(), 3);
        assert!(layout.partitions().iter().all(|partition| partition.offset_bytes % MEBIBYTE == 0));
    }

    #[test]
    fn layouts_that_cannot_work_are_refused() {
        assert!(matches!(DiskLayout::plan(8 * GIBIBYTE, DiskUse::Whole), Err(LayoutError::TooSmall { .. })));
        assert_eq!(
            DiskLayout::plan(1000 * GIBIBYTE, DiskUse::Split { data_gibibytes: 32 }),
            Err(LayoutError::DataTooSmall)
        );
        assert_eq!(
            DiskLayout::plan(100 * GIBIBYTE, DiskUse::Split { data_gibibytes: 100 }),
            Err(LayoutError::NothingLeft)
        );
    }
}
