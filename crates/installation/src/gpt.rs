use uuid::Uuid;

pub const SECTOR_BYTES: u64 = 512;
const ENTRY_COUNT: u64 = 128;
const ENTRY_BYTES: u64 = 128;
const HEADER_BYTES: u32 = 92;
const ENTRY_SECTORS: u64 = ENTRY_COUNT * ENTRY_BYTES / SECTOR_BYTES;
const LONGEST_NAME: usize = 36;
const EFI_SYSTEM: Uuid = Uuid::from_u128(0xC12A_7328_F81F_11D2_BA4B_00A0_C93E_C93B);
const LINUX_FILESYSTEM: Uuid = Uuid::from_u128(0x0FC6_3DAF_8483_4772_8E79_3D69_D847_7DE4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionKind {
    EfiSystem,
    LinuxFilesystem,
}

impl PartitionKind {
    fn type_guid(self) -> Uuid {
        match self {
            Self::EfiSystem => EFI_SYSTEM,
            Self::LinuxFilesystem => LINUX_FILESYSTEM,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GptPartition {
    pub name: String,
    pub kind: PartitionKind,
    pub first_sector: u64,
    pub last_sector: u64,
    pub guid: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionTable {
    pub disk_guid: Uuid,
    pub disk_sectors: u64,
    pub partitions: Vec<GptPartition>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrittenTable {
    pub head: Vec<u8>,
    pub tail: Vec<u8>,
    pub tail_offset: u64,
}

#[must_use]
pub fn first_usable_sector() -> u64 {
    2 + ENTRY_SECTORS
}

#[must_use]
pub fn last_usable_sector(disk_sectors: u64) -> u64 {
    disk_sectors - 2 - ENTRY_SECTORS
}

fn put(buffer: &mut [u8], at: usize, bytes: &[u8]) {
    buffer[at..at + bytes.len()].copy_from_slice(bytes);
}

fn entries(table: &PartitionTable) -> Vec<u8> {
    let mut entries = vec![0_u8; usize::try_from(ENTRY_COUNT * ENTRY_BYTES).unwrap_or_default()];
    for (index, partition) in table.partitions.iter().enumerate() {
        let at = index * usize::try_from(ENTRY_BYTES).unwrap_or_default();
        put(&mut entries, at, &partition.kind.type_guid().to_bytes_le());
        put(&mut entries, at + 16, &partition.guid.to_bytes_le());
        put(&mut entries, at + 32, &partition.first_sector.to_le_bytes());
        put(&mut entries, at + 40, &partition.last_sector.to_le_bytes());
        let name: Vec<u8> =
            partition.name.encode_utf16().take(LONGEST_NAME).flat_map(u16::to_le_bytes).collect();
        put(&mut entries, at + 56, &name);
    }
    entries
}

fn header(
    table: &PartitionTable,
    own_sector: u64,
    other_sector: u64,
    entries_sector: u64,
    entries: &[u8],
) -> Vec<u8> {
    let mut header = vec![0_u8; usize::try_from(SECTOR_BYTES).unwrap_or_default()];
    put(&mut header, 0, b"EFI PART");
    put(&mut header, 8, &0x0001_0000_u32.to_le_bytes());
    put(&mut header, 12, &HEADER_BYTES.to_le_bytes());
    put(&mut header, 24, &own_sector.to_le_bytes());
    put(&mut header, 32, &other_sector.to_le_bytes());
    put(&mut header, 40, &first_usable_sector().to_le_bytes());
    put(&mut header, 48, &last_usable_sector(table.disk_sectors).to_le_bytes());
    put(&mut header, 56, &table.disk_guid.to_bytes_le());
    put(&mut header, 72, &entries_sector.to_le_bytes());
    put(&mut header, 80, &u32::try_from(ENTRY_COUNT).unwrap_or_default().to_le_bytes());
    put(&mut header, 84, &u32::try_from(ENTRY_BYTES).unwrap_or_default().to_le_bytes());
    put(&mut header, 88, &crc32fast::hash(entries).to_le_bytes());
    let checksum = crc32fast::hash(&header[..HEADER_BYTES as usize]);
    put(&mut header, 16, &checksum.to_le_bytes());
    header
}

fn protective_master_boot_record(disk_sectors: u64) -> Vec<u8> {
    let mut record = vec![0_u8; usize::try_from(SECTOR_BYTES).unwrap_or_default()];
    put(&mut record, 446, &[0x00, 0x00, 0x02, 0x00, 0xEE, 0xFF, 0xFF, 0xFF]);
    put(&mut record, 454, &1_u32.to_le_bytes());
    let covered = u32::try_from(disk_sectors - 1).unwrap_or(u32::MAX);
    put(&mut record, 458, &covered.to_le_bytes());
    put(&mut record, 510, &[0x55, 0xAA]);
    record
}

#[must_use]
pub fn write(table: &PartitionTable) -> WrittenTable {
    let entries = entries(table);
    let last_sector = table.disk_sectors - 1;
    let backup_entries_sector = last_sector - ENTRY_SECTORS;
    let mut head = protective_master_boot_record(table.disk_sectors);
    head.extend(header(table, 1, last_sector, 2, &entries));
    head.extend(&entries);
    let mut tail = entries.clone();
    tail.extend(header(table, last_sector, 1, backup_entries_sector, &entries));
    WrittenTable { head, tail, tail_offset: backup_entries_sector * SECTOR_BYTES }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> PartitionTable {
        PartitionTable {
            disk_guid: Uuid::from_u128(1),
            disk_sectors: 4 * 1024 * 1024,
            partitions: vec![
                GptPartition {
                    name: String::from("amafu-boot"),
                    kind: PartitionKind::EfiSystem,
                    first_sector: 2048,
                    last_sector: 2048 + 524_288 - 1,
                    guid: Uuid::from_u128(2),
                },
                GptPartition {
                    name: String::from("amafu-data"),
                    kind: PartitionKind::LinuxFilesystem,
                    first_sector: 2048 + 524_288,
                    last_sector: 4 * 1024 * 1024 - 2048 - 1,
                    guid: Uuid::from_u128(3),
                },
            ],
        }
    }

    #[test]
    fn both_copies_of_the_table_agree_and_their_checksums_hold() {
        let written = write(&table());
        assert_eq!(written.head.len(), 34 * 512);
        assert_eq!(written.tail.len(), 33 * 512);
        assert_eq!(&written.head[510..512], &[0x55, 0xAA]);
        assert_eq!(&written.head[512..520], b"EFI PART");
        let primary = &written.head[512..1024];
        let backup = &written.tail[32 * 512..];
        for header in [primary, backup] {
            let mut zeroed = header[..92].to_vec();
            zeroed[16..20].fill(0);
            assert_eq!(u32::from_le_bytes(header[16..20].try_into().unwrap()), crc32fast::hash(&zeroed));
        }
        assert_eq!(&written.head[1024..], &written.tail[..32 * 512]);
        assert_eq!(written.tail_offset, (4 * 1024 * 1024 - 33) * 512);
    }

    #[test]
    fn sgdisk_reads_the_partitions_back() {
        let Ok(output) = std::process::Command::new("sgdisk").arg("--version").output() else {
            return;
        };
        assert!(output.status.success());
        let disk = tempfile::NamedTempFile::new().unwrap();
        let table = table();
        disk.as_file().set_len(table.disk_sectors * SECTOR_BYTES).unwrap();
        let written = write(&table);
        std::os::unix::fs::FileExt::write_all_at(disk.as_file(), &written.head, 0).unwrap();
        std::os::unix::fs::FileExt::write_all_at(disk.as_file(), &written.tail, written.tail_offset).unwrap();
        let verified =
            std::process::Command::new("sgdisk").arg("--verify").arg(disk.path()).output().unwrap();
        assert!(String::from_utf8_lossy(&verified.stdout).contains("No problems found"), "{verified:?}");
        let printed = std::process::Command::new("sgdisk").arg("--print").arg(disk.path()).output().unwrap();
        let printed = String::from_utf8_lossy(&printed.stdout);
        assert!(
            printed.contains("amafu-boot") && printed.contains("amafu-data") && printed.contains("EF00"),
            "{printed}"
        );
    }
}
