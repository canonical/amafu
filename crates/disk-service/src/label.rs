use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use amafu_domain::kinds::block_device::DiskId;
use amafu_domain::{ObjectId, ObjectName};
use serde::{Deserialize, Serialize};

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

pub fn read_label(device: &Path) -> Result<Option<DiskLabel>, LabelError> {
    let mut block = vec![0_u8; LABEL_BYTES];
    File::open(device)?.read_exact(&mut block)?;
    if !has_label(&block) {
        return Ok(None);
    }
    decode(&block).map(Some)
}

pub fn write_label(device: &Path, label: &DiskLabel) -> Result<(), LabelError> {
    let mut file = std::fs::OpenOptions::new().write(true).open(device)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&encode(label))?;
    file.sync_all()?;
    Ok(())
}

pub fn erase_label(device: &Path) -> Result<(), LabelError> {
    let mut file = std::fs::OpenOptions::new().write(true).open(device)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&vec![0_u8; LABEL_BYTES])?;
    file.sync_all()?;
    Ok(())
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
    fn a_damaged_label_is_refused_rather_than_trusted() {
        let mut block = encode(&label());
        block[20] ^= 0xff;
        assert!(matches!(decode(&block), Err(LabelError::Damaged)));
    }
}
