use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use amafu_blockstore::recovery::{ExtentState, ExtentVersions};
use amafu_blockstore::{BLOCK_BYTES, EXTENT_BYTES, ExtentAddress};

pub const DATA_START: u64 = 1024 * 1024;
const HEADER_BYTES: u64 = 8192;
pub const SLOT_BYTES: u64 = HEADER_BYTES + EXTENT_BYTES;
const BLOCKS: usize = (EXTENT_BYTES / BLOCK_BYTES) as usize;
const MAGIC: &[u8; 8] = b"AMAFUEXT";
const NEVER_WRITTEN: u32 = 0;
const CHECKSUMS_START: usize = 40;
const HEADER_CHECKSUM_AT: usize = CHECKSUMS_START + BLOCKS * 4;
const LABEL_AT: usize = HEADER_CHECKSUM_AT + 4;
const FROZEN_AT: usize = LABEL_AT + 8;
const GENERATION_CHECKSUM_AT: usize = FROZEN_AT + 1;
const GENERATION_END: usize = GENERATION_CHECKSUM_AT + 4;

#[derive(Debug, thiserror::Error)]
pub enum ExtentError {
    #[error("the disk cannot be read or written: {0}")]
    Io(#[from] std::io::Error),
    #[error("block {block} of the extent fails its checksum")]
    Corrupt { block: usize },
    #[error("the disk has no free extent slot left")]
    Full,
    #[error("I/O must cover whole 4 KiB blocks inside one extent")]
    Unaligned,
}

#[derive(Debug, Clone)]
struct Slot {
    number: u64,
    version: u64,
    label: u64,
    is_frozen: bool,
    checksums: Vec<u32>,
}

#[derive(Debug, Default)]
struct Index {
    by_extent: BTreeMap<ExtentAddress, Slot>,
    frozen: BTreeMap<(ExtentAddress, u64), Slot>,
    free: BTreeSet<u64>,
    slots: u64,
}

pub use amafu_blockstore::recovery::FrozenCopy;

pub struct ExtentStore {
    file: File,
    index: Mutex<Index>,
}

fn slot_offset(number: u64) -> u64 {
    DATA_START + number * SLOT_BYTES
}

fn block_checksum(block: &[u8]) -> u32 {
    let checksum = crc32fast::hash(block);
    if checksum == NEVER_WRITTEN { 1 } else { checksum }
}

fn encode_header(extent: ExtentAddress, slot: &Slot) -> Vec<u8> {
    let mut header = vec![0_u8; usize::try_from(HEADER_BYTES).unwrap_or_default()];
    header[..8].copy_from_slice(MAGIC);
    header[8..24].copy_from_slice(extent.volume.as_bytes());
    header[24..32].copy_from_slice(&extent.index.to_le_bytes());
    header[32..40].copy_from_slice(&slot.version.to_le_bytes());
    for (position, checksum) in slot.checksums.iter().enumerate() {
        let start = CHECKSUMS_START + position * 4;
        header[start..start + 4].copy_from_slice(&checksum.to_le_bytes());
    }
    let checksum = crc32fast::hash(&header[..HEADER_CHECKSUM_AT]);
    header[HEADER_CHECKSUM_AT..HEADER_CHECKSUM_AT + 4].copy_from_slice(&checksum.to_le_bytes());
    if slot.label != 0 || slot.is_frozen {
        header[LABEL_AT..FROZEN_AT].copy_from_slice(&slot.label.to_le_bytes());
        header[FROZEN_AT] = u8::from(slot.is_frozen);
        let checksum = crc32fast::hash(&header[LABEL_AT..GENERATION_CHECKSUM_AT]);
        header[GENERATION_CHECKSUM_AT..GENERATION_END].copy_from_slice(&checksum.to_le_bytes());
    }
    header
}

fn decode_generation(header: &[u8]) -> Option<(u64, bool)> {
    if header[LABEL_AT..GENERATION_END].iter().all(|byte| *byte == 0) {
        return Some((0, false));
    }
    let stored = u32::from_le_bytes(number_at(header, GENERATION_CHECKSUM_AT));
    if crc32fast::hash(&header[LABEL_AT..GENERATION_CHECKSUM_AT]) != stored {
        return None;
    }
    Some((u64::from_le_bytes(number_at(header, LABEL_AT)), header[FROZEN_AT] != 0))
}

fn number_at<const N: usize>(bytes: &[u8], start: usize) -> [u8; N] {
    let mut array = [0_u8; N];
    array.copy_from_slice(&bytes[start..start + N]);
    array
}

fn decode_header(header: &[u8], number: u64) -> Option<(ExtentAddress, Slot)> {
    if !header.starts_with(MAGIC) {
        return None;
    }
    let stored = u32::from_le_bytes(number_at(header, HEADER_CHECKSUM_AT));
    if crc32fast::hash(&header[..HEADER_CHECKSUM_AT]) != stored {
        return None;
    }
    let extent = ExtentAddress {
        volume: uuid::Uuid::from_bytes(number_at(header, 8)),
        index: u64::from_le_bytes(number_at(header, 24)),
    };
    let version = u64::from_le_bytes(number_at(header, 32));
    let checksums = (0..BLOCKS)
        .map(|position| u32::from_le_bytes(number_at(header, CHECKSUMS_START + position * 4)))
        .collect();
    let (label, is_frozen) = decode_generation(header)?;
    Some((extent, Slot { number, version, label, is_frozen, checksums }))
}

fn blocks_of(offset: u64, length: u64) -> Result<std::ops::Range<usize>, ExtentError> {
    let fits = offset.is_multiple_of(BLOCK_BYTES)
        && length.is_multiple_of(BLOCK_BYTES)
        && offset + length <= EXTENT_BYTES;
    if !fits || length == 0 {
        return Err(ExtentError::Unaligned);
    }
    let first = usize::try_from(offset / BLOCK_BYTES).map_err(|_| ExtentError::Unaligned)?;
    let count = usize::try_from(length / BLOCK_BYTES).map_err(|_| ExtentError::Unaligned)?;
    Ok(first..first + count)
}

impl ExtentStore {
    pub fn open(path: &Path) -> Result<Self, ExtentError> {
        let file = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
        let size = file.metadata()?.len().max(device_size(path));
        let slots = size.saturating_sub(DATA_START) / SLOT_BYTES;
        let mut index = Index { slots, ..Index::default() };
        let mut header = vec![0_u8; usize::try_from(HEADER_BYTES).unwrap_or_default()];
        for number in 0..slots {
            file.read_exact_at(&mut header, slot_offset(number))?;
            match decode_header(&header, number) {
                Some((extent, slot)) if slot.is_frozen => {
                    index.frozen.insert((extent, slot.label), slot);
                }
                Some((extent, slot)) => {
                    index.by_extent.insert(extent, slot);
                }
                None => {
                    index.free.insert(number);
                }
            }
        }
        Ok(Self { file, index: Mutex::new(index) })
    }

    fn index(&self) -> std::sync::MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[must_use]
    pub fn version(&self, extent: ExtentAddress) -> Option<u64> {
        self.index().by_extent.get(&extent).map(|slot| slot.version)
    }

    #[must_use]
    pub fn usage(&self) -> (u64, u64) {
        let index = self.index();
        (index.slots, index.by_extent.len() as u64)
    }

    #[must_use]
    pub fn inventory(&self, keep: impl Fn(&ExtentAddress) -> bool) -> Vec<(ExtentAddress, u64)> {
        self.index()
            .by_extent
            .iter()
            .filter(|(extent, _)| keep(extent))
            .map(|(extent, slot)| (*extent, slot.version))
            .collect()
    }

    pub fn read(&self, extent: ExtentAddress, offset: u64, length: u64) -> Result<Vec<u8>, ExtentError> {
        let slot = self.index().by_extent.get(&extent).cloned();
        self.read_slot(slot, offset, length)
    }

    pub fn read_as_of(
        &self,
        extent: ExtentAddress,
        snapshot: u64,
        offset: u64,
        length: u64,
    ) -> Result<Vec<u8>, ExtentError> {
        let slot = {
            let index = self.index();
            let live = index.by_extent.get(&extent).filter(|slot| slot.label < snapshot);
            let frozen =
                index.frozen.range((extent, 0)..(extent, snapshot)).next_back().map(|(_, slot)| slot);
            [live, frozen].into_iter().flatten().max_by_key(|slot| slot.label).cloned()
        };
        self.read_slot(slot, offset, length)
    }

    #[must_use]
    pub fn label(&self, extent: ExtentAddress) -> Option<u64> {
        self.index().by_extent.get(&extent).map(|slot| slot.label)
    }

    #[must_use]
    pub fn states(&self, keep: impl Fn(&ExtentAddress) -> bool) -> ExtentVersions {
        let index = self.index();
        let mut states: ExtentVersions = index
            .by_extent
            .iter()
            .filter(|(extent, _)| keep(extent))
            .map(|(extent, slot)| {
                (*extent, ExtentState { version: slot.version, label: slot.label, frozen: BTreeSet::new() })
            })
            .collect();
        for (extent, label) in index.frozen.keys().filter(|(extent, _)| keep(extent)) {
            states.entry(*extent).or_default().frozen.insert(*label);
        }
        states
    }

    pub fn whole_frozen(&self, copy: FrozenCopy) -> Result<Option<(u64, Vec<u8>)>, ExtentError> {
        let Some(slot) = self.index().frozen.get(&(copy.extent, copy.label)).cloned() else {
            return Ok(None);
        };
        let version = slot.version;
        Ok(Some((version, self.read_slot(Some(slot), 0, EXTENT_BYTES)?)))
    }

    pub fn put_frozen(&self, copy: FrozenCopy, version: u64, data: &[u8]) -> Result<(), ExtentError> {
        if data.len() as u64 != EXTENT_BYTES {
            return Err(ExtentError::Unaligned);
        }
        let existing = self.index().frozen.get(&(copy.extent, copy.label)).map(|slot| slot.number);
        let number = match existing {
            Some(number) => number,
            None => self.index().free.pop_first().ok_or(ExtentError::Full)?,
        };
        self.file.write_all_at(data, slot_offset(number) + HEADER_BYTES)?;
        let block_bytes = usize::try_from(BLOCK_BYTES).unwrap_or_default();
        let checksums = data
            .chunks(block_bytes)
            .map(
                |block| {
                    if block.iter().all(|byte| *byte == 0) { NEVER_WRITTEN } else { block_checksum(block) }
                },
            )
            .collect();
        self.commit(copy.extent, Slot { number, version, label: copy.label, is_frozen: true, checksums })
    }

    #[must_use]
    pub fn frozen_copies(&self, keep: impl Fn(&ExtentAddress) -> bool) -> Vec<FrozenCopy> {
        self.index()
            .frozen
            .keys()
            .filter(|(extent, _)| keep(extent))
            .map(|(extent, label)| FrozenCopy { extent: *extent, label: *label })
            .collect()
    }

    fn read_slot(&self, slot: Option<Slot>, offset: u64, length: u64) -> Result<Vec<u8>, ExtentError> {
        let blocks = blocks_of(offset, length)?;
        let mut data = vec![0_u8; usize::try_from(length).map_err(|_| ExtentError::Unaligned)?];
        let Some(slot) = slot else {
            return Ok(data);
        };
        self.file.read_exact_at(&mut data, slot_offset(slot.number) + HEADER_BYTES + offset)?;
        let block_bytes = usize::try_from(BLOCK_BYTES).unwrap_or_default();
        for (position, block) in blocks.clone().zip(data.chunks_mut(block_bytes)) {
            match slot.checksums[position] {
                NEVER_WRITTEN => block.fill(0),
                expected if block_checksum(block) != expected => {
                    return Err(ExtentError::Corrupt { block: position });
                }
                _ => {}
            }
        }
        Ok(data)
    }

    fn slot_for(&self, extent: ExtentAddress) -> Result<Slot, ExtentError> {
        let mut index = self.index();
        if let Some(slot) = index.by_extent.get(&extent) {
            return Ok(slot.clone());
        }
        let number = index.free.pop_first().ok_or(ExtentError::Full)?;
        Ok(Slot { number, version: 0, label: 0, is_frozen: false, checksums: vec![NEVER_WRITTEN; BLOCKS] })
    }

    fn commit(&self, extent: ExtentAddress, slot: Slot) -> Result<(), ExtentError> {
        self.file.write_all_at(&encode_header(extent, &slot), slot_offset(slot.number))?;
        self.file.sync_data()?;
        let mut index = self.index();
        if slot.is_frozen {
            index.frozen.insert((extent, slot.label), slot);
        } else {
            index.by_extent.insert(extent, slot);
        }
        Ok(())
    }

    fn freeze_before(&self, extent: ExtentAddress, generation: u64) -> Result<(), ExtentError> {
        let Some(live) = self.index().by_extent.get(&extent).cloned() else {
            return Ok(());
        };
        if live.label >= generation {
            return Ok(());
        }
        let already_frozen = self.index().frozen.contains_key(&(extent, live.label));
        if !already_frozen {
            let number = self.index().free.pop_first().ok_or(ExtentError::Full)?;
            let mut data = vec![0_u8; usize::try_from(EXTENT_BYTES).unwrap_or_default()];
            self.file.read_exact_at(&mut data, slot_offset(live.number) + HEADER_BYTES)?;
            self.file.write_all_at(&data, slot_offset(number) + HEADER_BYTES)?;
            let frozen = Slot { number, is_frozen: true, ..live.clone() };
            if let Err(error) = self.commit(extent, frozen) {
                self.index().free.insert(number);
                return Err(error);
            }
        }
        self.commit(extent, Slot { label: generation, ..live })
    }

    pub fn write(
        &self,
        extent: ExtentAddress,
        offset: u64,
        data: &[u8],
        version: u64,
    ) -> Result<(), ExtentError> {
        self.write_in(extent, offset, data, version, 0)
    }

    pub fn write_in(
        &self,
        extent: ExtentAddress,
        offset: u64,
        data: &[u8],
        version: u64,
        generation: u64,
    ) -> Result<(), ExtentError> {
        let blocks = blocks_of(offset, data.len() as u64)?;
        self.freeze_before(extent, generation)?;
        let mut slot = self.slot_for(extent)?;
        slot.label = slot.label.max(generation);
        self.file.write_all_at(data, slot_offset(slot.number) + HEADER_BYTES + offset)?;
        let block_bytes = usize::try_from(BLOCK_BYTES).unwrap_or_default();
        for (position, block) in blocks.zip(data.chunks(block_bytes)) {
            slot.checksums[position] = block_checksum(block);
        }
        slot.version = version;
        self.commit(extent, slot)
    }

    pub fn whole(&self, extent: ExtentAddress) -> Result<Option<(u64, Vec<u8>)>, ExtentError> {
        let Some(version) = self.version(extent) else {
            return Ok(None);
        };
        Ok(Some((version, self.read(extent, 0, EXTENT_BYTES)?)))
    }

    pub fn put_whole(&self, extent: ExtentAddress, version: u64, data: &[u8]) -> Result<(), ExtentError> {
        self.put_whole_in(extent, version, 0, data)
    }

    pub fn put_whole_in(
        &self,
        extent: ExtentAddress,
        version: u64,
        label: u64,
        data: &[u8],
    ) -> Result<(), ExtentError> {
        if data.len() as u64 != EXTENT_BYTES {
            return Err(ExtentError::Unaligned);
        }
        let mut slot = self.slot_for(extent)?;
        self.file.write_all_at(data, slot_offset(slot.number) + HEADER_BYTES)?;
        let block_bytes = usize::try_from(BLOCK_BYTES).unwrap_or_default();
        slot.checksums = data
            .chunks(block_bytes)
            .map(
                |block| {
                    if block.iter().all(|byte| *byte == 0) { NEVER_WRITTEN } else { block_checksum(block) }
                },
            )
            .collect();
        slot.version = version;
        slot.label = label;
        self.commit(extent, slot)
    }

    #[must_use]
    pub fn holds_as_of(&self, extent: ExtentAddress, snapshot: Option<u64>) -> bool {
        let index = self.index();
        match snapshot {
            None => index.by_extent.contains_key(&extent),
            Some(snapshot) => {
                index.by_extent.get(&extent).is_some_and(|slot| slot.label < snapshot)
                    || index.frozen.range((extent, 0)..(extent, snapshot)).next().is_some()
            }
        }
    }

    pub fn discard_in(
        &self,
        extent: ExtentAddress,
        version: u64,
        generation: u64,
    ) -> Result<(), ExtentError> {
        let has_snapshots = self.index().by_extent.get(&extent).is_some_and(|live| live.label < generation)
            || self.index().frozen.range((extent, 0)..=(extent, u64::MAX)).next().is_some();
        if !has_snapshots {
            return self.delete(extent);
        }
        self.freeze_before(extent, generation)?;
        let mut slot = self.slot_for(extent)?;
        slot.checksums = vec![NEVER_WRITTEN; BLOCKS];
        slot.version = version;
        slot.label = slot.label.max(generation);
        self.commit(extent, slot)
    }

    pub fn forget_frozen(&self, copy: FrozenCopy) -> Result<(), ExtentError> {
        let Some(slot) = self.index().frozen.get(&(copy.extent, copy.label)).cloned() else {
            return Ok(());
        };
        self.file.write_all_at(
            &vec![0_u8; usize::try_from(HEADER_BYTES).unwrap_or_default()],
            slot_offset(slot.number),
        )?;
        self.file.sync_data()?;
        let mut index = self.index();
        index.frozen.remove(&(copy.extent, copy.label));
        index.free.insert(slot.number);
        Ok(())
    }

    pub fn delete(&self, extent: ExtentAddress) -> Result<(), ExtentError> {
        let Some(slot) = self.index().by_extent.get(&extent).cloned() else {
            return Ok(());
        };
        self.file.write_all_at(
            &vec![0_u8; usize::try_from(HEADER_BYTES).unwrap_or_default()],
            slot_offset(slot.number),
        )?;
        self.file.sync_data()?;
        let mut index = self.index();
        index.by_extent.remove(&extent);
        index.free.insert(slot.number);
        Ok(())
    }

    pub fn verify(&self, extent: ExtentAddress) -> Result<(), ExtentError> {
        self.read(extent, 0, EXTENT_BYTES).map(drop)
    }
}

#[must_use]
pub fn space_of(path: &Path, file: &std::fs::File) -> u64 {
    file.metadata().map(|metadata| metadata.len()).unwrap_or_default().max(device_size(path))
}

fn device_size(path: &Path) -> u64 {
    let Some(name) = std::fs::canonicalize(path)
        .ok()
        .and_then(|real| real.file_name().map(|name| name.to_string_lossy().into_owned()))
    else {
        return 0;
    };
    std::fs::read_to_string(format!("/sys/class/block/{name}/size"))
        .ok()
        .and_then(|sectors| sectors.trim().parse::<u64>().ok())
        .map_or(0, |sectors| sectors * 512)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(slots: u64) -> tempfile::NamedTempFile {
        let disk = tempfile::NamedTempFile::new().unwrap();
        disk.as_file().set_len(DATA_START + slots * SLOT_BYTES).unwrap();
        disk
    }

    fn extent(index: u64) -> ExtentAddress {
        ExtentAddress { volume: uuid::Uuid::from_u128(1), index }
    }

    fn block(byte: u8) -> Vec<u8> {
        vec![byte; usize::try_from(BLOCK_BYTES).unwrap()]
    }

    #[test]
    fn an_extent_reads_back_what_was_written_and_zeros_elsewhere() {
        let disk = disk(4);
        let store = ExtentStore::open(disk.path()).unwrap();
        assert_eq!(store.read(extent(0), 0, BLOCK_BYTES).unwrap(), block(0));
        store.write(extent(0), BLOCK_BYTES, &block(7), 1).unwrap();
        assert_eq!(store.read(extent(0), BLOCK_BYTES, BLOCK_BYTES).unwrap(), block(7));
        assert_eq!(store.read(extent(0), 0, BLOCK_BYTES).unwrap(), block(0));
        assert_eq!(store.version(extent(0)), Some(1));
        assert_eq!(store.usage(), (4, 1));
    }

    #[test]
    fn extents_survive_reopening_the_disk() {
        let disk = disk(4);
        ExtentStore::open(disk.path()).unwrap().write(extent(3), 0, &block(9), 5).unwrap();
        let reopened = ExtentStore::open(disk.path()).unwrap();
        assert_eq!(reopened.version(extent(3)), Some(5));
        assert_eq!(reopened.read(extent(3), 0, BLOCK_BYTES).unwrap(), block(9));
    }

    #[test]
    fn a_damaged_block_is_reported_instead_of_returned() {
        let disk = disk(2);
        let store = ExtentStore::open(disk.path()).unwrap();
        store.write(extent(0), 0, &block(4), 1).unwrap();
        disk.as_file().write_all_at(&[0xff], DATA_START + HEADER_BYTES + 100).unwrap();
        assert!(matches!(store.read(extent(0), 0, BLOCK_BYTES), Err(ExtentError::Corrupt { block: 0 })));
        assert!(store.verify(extent(0)).is_err());
    }

    #[test]
    fn a_deleted_extent_frees_its_slot_for_another() {
        let disk = disk(1);
        let store = ExtentStore::open(disk.path()).unwrap();
        store.write(extent(0), 0, &block(1), 1).unwrap();
        assert!(matches!(store.write(extent(1), 0, &block(2), 1), Err(ExtentError::Full)));
        store.delete(extent(0)).unwrap();
        store.write(extent(1), 0, &block(2), 1).unwrap();
        assert_eq!(store.read(extent(1), 0, BLOCK_BYTES).unwrap(), block(2));
        assert_eq!(store.read(extent(1), BLOCK_BYTES, BLOCK_BYTES).unwrap(), block(0));
    }

    #[test]
    fn a_whole_extent_copies_its_version_and_data() {
        let disk = disk(2);
        let store = ExtentStore::open(disk.path()).unwrap();
        store.write(extent(0), 2 * BLOCK_BYTES, &block(3), 4).unwrap();
        let (version, data) = store.whole(extent(0)).unwrap().unwrap();
        let other = self::disk(2);
        let copy = ExtentStore::open(other.path()).unwrap();
        copy.put_whole(extent(0), version, &data).unwrap();
        assert_eq!(copy.version(extent(0)), Some(4));
        assert_eq!(copy.read(extent(0), 2 * BLOCK_BYTES, BLOCK_BYTES).unwrap(), block(3));
        assert_eq!(copy.inventory(|_| true), vec![(extent(0), 4)]);
    }

    #[test]
    fn a_write_after_a_snapshot_freezes_the_old_contents_for_it() {
        let disk = disk(4);
        let store = ExtentStore::open(disk.path()).unwrap();
        store.write_in(extent(0), 0, &block(1), 1, 0).unwrap();
        store.write_in(extent(0), 0, &block(2), 2, 0).unwrap();
        store.write_in(extent(0), 0, &block(3), 3, 1).unwrap();
        store.write_in(extent(0), 0, &block(4), 4, 1).unwrap();
        store.write_in(extent(0), 0, &block(5), 5, 3).unwrap();
        assert_eq!(store.read(extent(0), 0, BLOCK_BYTES).unwrap(), block(5));
        assert_eq!(store.read_as_of(extent(0), 1, 0, BLOCK_BYTES).unwrap(), block(2));
        assert_eq!(store.read_as_of(extent(0), 2, 0, BLOCK_BYTES).unwrap(), block(4));
        assert_eq!(store.read_as_of(extent(0), 3, 0, BLOCK_BYTES).unwrap(), block(4));
        assert_eq!(store.read_as_of(extent(0), 4, 0, BLOCK_BYTES).unwrap(), block(5));
        assert_eq!(store.read_as_of(extent(1), 1, 0, BLOCK_BYTES).unwrap(), block(0));
        assert_eq!(store.usage(), (4, 1));
        let reopened = ExtentStore::open(disk.path()).unwrap();
        assert_eq!(reopened.read_as_of(extent(0), 2, 0, BLOCK_BYTES).unwrap(), block(4));
        assert_eq!(reopened.label(extent(0)), Some(3));
        assert_eq!(
            reopened.frozen_copies(|_| true),
            vec![FrozenCopy { extent: extent(0), label: 0 }, FrozenCopy { extent: extent(0), label: 1 }]
        );
    }

    #[test]
    fn a_discard_after_a_snapshot_keeps_the_snapshot_and_reads_as_zeros_now() {
        let disk = disk(3);
        let store = ExtentStore::open(disk.path()).unwrap();
        store.write_in(extent(0), 0, &block(6), 1, 0).unwrap();
        store.discard_in(extent(0), 2, 1).unwrap();
        assert_eq!(store.read(extent(0), 0, BLOCK_BYTES).unwrap(), block(0));
        assert_eq!(store.read_as_of(extent(0), 1, 0, BLOCK_BYTES).unwrap(), block(6));
        store.forget_frozen(FrozenCopy { extent: extent(0), label: 0 }).unwrap();
        assert_eq!(store.read_as_of(extent(0), 1, 0, BLOCK_BYTES).unwrap(), block(0));
        store.write_in(extent(1), 0, &block(1), 1, 0).unwrap();
        store.discard_in(extent(1), 2, 0).unwrap();
        assert_eq!(store.version(extent(1)), None);
    }

    #[test]
    fn misaligned_io_is_refused() {
        let disk = disk(1);
        let store = ExtentStore::open(disk.path()).unwrap();
        assert!(matches!(store.write(extent(0), 100, &block(1), 1), Err(ExtentError::Unaligned)));
        assert!(matches!(
            store.read(extent(0), EXTENT_BYTES - BLOCK_BYTES, 2 * BLOCK_BYTES),
            Err(ExtentError::Unaligned)
        ));
    }
}
