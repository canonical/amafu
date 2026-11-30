use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;

use amafu_domain::kinds::block_device::DiskId;
use amafu_domain::{ObjectId, ObjectName};
use serde::{Deserialize, Serialize};

use crate::extents::{DATA_START, SLOT_BYTES, space_of};

pub const LABEL_BYTES: usize = 4096;
const MAGIC: &[u8; 8] = b"AMAFUDSK";
const FORMAT: u32 = 1;
const LENGTH_BYTES: usize = 4;
const CHECKSUM_BYTES: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskLabel {
    pub format: u32,
    pub disk: DiskId,
    pub backend: ObjectName,
    pub backend_id: ObjectId,
}

impl DiskLabel {
    #[must_use]
    pub fn new(backend: ObjectName, backend_id: ObjectId) -> Self {
        Self { format: FORMAT, disk: DiskId(uuid::Uuid::new_v4()), backend, backend_id }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LabelError {
    #[error("the disk label cannot be read or written: {0}")]
    Io(#[from] std::io::Error),
    #[error("the disk label is damaged")]
    Damaged,
}

#[must_use]
pub fn encode(label: &DiskLabel) -> Vec<u8> {
    let body = serde_json::to_vec(label).unwrap_or_default();
    let mut block = vec![0_u8; LABEL_BYTES];
    block[..MAGIC.len()].copy_from_slice(MAGIC);
    let length = u32::try_from(body.len()).unwrap_or_default();
    let body_start = MAGIC.len() + LENGTH_BYTES;
    block[MAGIC.len()..body_start].copy_from_slice(&length.to_le_bytes());
    block[body_start..body_start + body.len()].copy_from_slice(&body);
    let checksum = crc32fast::hash(&block[..LABEL_BYTES - CHECKSUM_BYTES]);
    block[LABEL_BYTES - CHECKSUM_BYTES..].copy_from_slice(&checksum.to_le_bytes());
    block
}

#[must_use]
pub fn has_label(block: &[u8]) -> bool {
    block.starts_with(MAGIC)
}

pub fn decode(block: &[u8]) -> Result<DiskLabel, LabelError> {
    if block.len() < LABEL_BYTES || !has_label(block) {
        return Err(LabelError::Damaged);
    }
    let mut stored = [0_u8; CHECKSUM_BYTES];
    stored.copy_from_slice(&block[LABEL_BYTES - CHECKSUM_BYTES..LABEL_BYTES]);
    if crc32fast::hash(&block[..LABEL_BYTES - CHECKSUM_BYTES]) != u32::from_le_bytes(stored) {
        return Err(LabelError::Damaged);
    }
    let mut length = [0_u8; LENGTH_BYTES];
    length.copy_from_slice(&block[MAGIC.len()..MAGIC.len() + LENGTH_BYTES]);
    let length = usize::try_from(u32::from_le_bytes(length)).map_err(|_| LabelError::Damaged)?;
    let body_start = MAGIC.len() + LENGTH_BYTES;
    let body = block.get(body_start..body_start + length).ok_or(LabelError::Damaged)?;
    serde_json::from_slice(body).map_err(|_| LabelError::Damaged)
}

#[must_use]
pub fn backup_offset(device_bytes: u64) -> Option<u64> {
    let slots = device_bytes.saturating_sub(DATA_START) / SLOT_BYTES;
    let start = DATA_START + slots * SLOT_BYTES;
    (device_bytes >= start + LABEL_BYTES as u64).then_some(start)
}

fn read_block(file: &File, offset: u64) -> Result<Vec<u8>, LabelError> {
    let mut block = vec![0_u8; LABEL_BYTES];
    file.read_exact_at(&mut block, offset)?;
    Ok(block)
}

fn write_block(file: &File, offset: u64, block: &[u8]) -> Result<(), LabelError> {
    file.write_all_at(block, offset)?;
    Ok(())
}

pub fn read_label(device: &Path) -> Result<Option<DiskLabel>, LabelError> {
    let file = std::fs::OpenOptions::new().read(true).open(device)?;
    let primary = read_block(&file, 0)?;
    if !has_label(&primary) {
        return Ok(None);
    }
    if let Ok(label) = decode(&primary) {
        return Ok(Some(label));
    }
    let backup = backup_offset(space_of(device, &file))
        .map(|offset| read_block(&file, offset))
        .transpose()?
        .ok_or(LabelError::Damaged)?;
    let label = decode(&backup)?;
    let writable = std::fs::OpenOptions::new().write(true).open(device)?;
    write_block(&writable, 0, &backup)?;
    writable.sync_all()?;
    tracing::warn!(device = %device.display(), "a damaged disk label was restored from its backup copy");
    Ok(Some(label))
}

fn write_everywhere(device: &Path, block: &[u8]) -> Result<(), LabelError> {
    let file = std::fs::OpenOptions::new().read(true).write(true).open(device)?;
    write_block(&file, 0, block)?;
    if let Some(offset) = backup_offset(space_of(device, &file)) {
        write_block(&file, offset, block)?;
    }
    file.sync_all()?;
    Ok(())
}

pub fn write_label(device: &Path, label: &DiskLabel) -> Result<(), LabelError> {
    write_everywhere(device, &encode(label))
}

pub fn erase_label(device: &Path) -> Result<(), LabelError> {
    write_everywhere(device, &vec![0_u8; LABEL_BYTES])
}

pub fn ensure_backup(device: &Path) -> Result<bool, LabelError> {
    let file = std::fs::OpenOptions::new().read(true).write(true).open(device)?;
    let Some(offset) = backup_offset(space_of(device, &file)) else {
        return Ok(false);
    };
    let primary = read_block(&file, 0)?;
    if decode(&primary).is_err() || read_block(&file, offset)? == primary {
        return Ok(false);
    }
    write_block(&file, offset, &primary)?;
    file.sync_all()?;
    Ok(true)
}

#[must_use]
pub fn is_understood(label: &DiskLabel) -> bool {
    label.format <= FORMAT
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label() -> DiskLabel {
        DiskLabel::new(ObjectName::new("pool").unwrap(), ObjectId::from_uuid(uuid::Uuid::from_u128(5)))
    }

    #[test]
    fn a_label_reads_back_as_it_was_written() {
        let disk = tempfile::NamedTempFile::new().unwrap();
        disk.as_file().set_len(1024 * 1024).unwrap();
        assert_eq!(read_label(disk.path()).unwrap(), None);
        let written = label();
        write_label(disk.path(), &written).unwrap();
        assert_eq!(read_label(disk.path()).unwrap(), Some(written));
        erase_label(disk.path()).unwrap();
        assert_eq!(read_label(disk.path()).unwrap(), None);
    }

    #[test]
    fn a_damaged_label_is_restored_from_its_backup_copy() {
        let disk = tempfile::NamedTempFile::new().unwrap();
        let size = DATA_START + 3 * SLOT_BYTES + 64 * 1024;
        disk.as_file().set_len(size).unwrap();
        let written = label();
        write_label(disk.path(), &written).unwrap();
        disk.as_file().write_all_at(&[0xff; 64], 100).unwrap();
        assert_eq!(read_label(disk.path()).unwrap(), Some(written.clone()));
        let mut restored = vec![0_u8; LABEL_BYTES];
        disk.as_file().read_exact_at(&mut restored, 0).unwrap();
        assert_eq!(decode(&restored).unwrap(), written);
    }

    #[test]
    fn the_backup_copy_lives_where_no_extent_ever_goes() {
        let size = DATA_START + 3 * SLOT_BYTES + 64 * 1024;
        assert_eq!(backup_offset(size), Some(DATA_START + 3 * SLOT_BYTES));
        assert_eq!(backup_offset(DATA_START + 3 * SLOT_BYTES + 100), None);
    }

    #[test]
    fn an_erased_disk_keeps_no_backup_that_could_bring_the_label_back() {
        let disk = tempfile::NamedTempFile::new().unwrap();
        disk.as_file().set_len(DATA_START + 2 * SLOT_BYTES + 64 * 1024).unwrap();
        write_label(disk.path(), &label()).unwrap();
        erase_label(disk.path()).unwrap();
        let mut backup = vec![0_u8; LABEL_BYTES];
        disk.as_file().read_exact_at(&mut backup, DATA_START + 2 * SLOT_BYTES).unwrap();
        assert!(!has_label(&backup));
    }

    #[test]
    fn a_disk_labelled_before_backups_gets_one() {
        let disk = tempfile::NamedTempFile::new().unwrap();
        disk.as_file().set_len(DATA_START + 2 * SLOT_BYTES + 64 * 1024).unwrap();
        disk.as_file().write_all_at(&encode(&label()), 0).unwrap();
        assert!(ensure_backup(disk.path()).unwrap());
        assert!(!ensure_backup(disk.path()).unwrap());
        let mut backup = vec![0_u8; LABEL_BYTES];
        disk.as_file().read_exact_at(&mut backup, DATA_START + 2 * SLOT_BYTES).unwrap();
        assert!(decode(&backup).is_ok());
    }

    #[test]
    fn a_label_from_a_newer_format_is_not_understood() {
        assert!(is_understood(&label()));
        assert!(!is_understood(&DiskLabel { format: FORMAT + 1, ..label() }));
    }

    #[test]
    fn a_damaged_label_is_refused_rather_than_trusted() {
        let mut block = encode(&label());
        block[20] ^= 0xff;
        assert!(matches!(decode(&block), Err(LabelError::Damaged)));
    }
}
