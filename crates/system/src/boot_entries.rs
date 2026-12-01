use std::io::Write;
use std::path::Path;

use rustix::fs::{IFlags, ioctl_getflags, ioctl_setflags};

pub const GLOBAL_VARIABLE_GUID: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";
pub const LOADER_PATH: &str = "\\EFI\\BOOT\\BOOTX64.EFI";
const ATTRIBUTES: u32 = 0x7;
const LOAD_OPTION_ACTIVE: u32 = 0x1;
const MEDIA_DEVICE_PATH: u8 = 0x04;
const HARD_DRIVE_SUBTYPE: u8 = 0x01;
const FILE_PATH_SUBTYPE: u8 = 0x04;
const HARD_DRIVE_LENGTH: u16 = 42;
const GPT_PARTITION_FORMAT: u8 = 0x02;
const GUID_SIGNATURE: u8 = 0x02;
const END_OF_PATH: [u8; 4] = [0x7f, 0xff, 0x04, 0x00];
const BOOT_ORDER: &str = "BootOrder";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootEntry {
    pub description: String,
    pub partition_number: u32,
    pub first_sector: u64,
    pub sector_count: u64,
    pub partition_guid_le: [u8; 16],
    pub loader_path: String,
}

fn utf16_terminated(text: &str) -> Vec<u8> {
    text.encode_utf16().chain(std::iter::once(0)).flat_map(u16::to_le_bytes).collect()
}

impl BootEntry {
    #[must_use]
    pub fn load_option(&self) -> Vec<u8> {
        let loader = utf16_terminated(&self.loader_path);
        let mut device_path = vec![MEDIA_DEVICE_PATH, HARD_DRIVE_SUBTYPE];
        device_path.extend_from_slice(&HARD_DRIVE_LENGTH.to_le_bytes());
        device_path.extend_from_slice(&self.partition_number.to_le_bytes());
        device_path.extend_from_slice(&self.first_sector.to_le_bytes());
        device_path.extend_from_slice(&self.sector_count.to_le_bytes());
        device_path.extend_from_slice(&self.partition_guid_le);
        device_path.push(GPT_PARTITION_FORMAT);
        device_path.push(GUID_SIGNATURE);
        device_path.extend_from_slice(&[MEDIA_DEVICE_PATH, FILE_PATH_SUBTYPE]);
        device_path.extend_from_slice(&u16::try_from(loader.len() + 4).unwrap_or(u16::MAX).to_le_bytes());
        device_path.extend_from_slice(&loader);
        device_path.extend_from_slice(&END_OF_PATH);
        let mut option = LOAD_OPTION_ACTIVE.to_le_bytes().to_vec();
        option.extend_from_slice(&u16::try_from(device_path.len()).unwrap_or(u16::MAX).to_le_bytes());
        option.extend_from_slice(&utf16_terminated(&self.description));
        option.extend_from_slice(&device_path);
        option
    }
}

fn variable_path(efivars: &Path, name: &str) -> std::path::PathBuf {
    efivars.join(format!("{name}-{GLOBAL_VARIABLE_GUID}"))
}

fn read_variable(efivars: &Path, name: &str) -> Option<Vec<u8>> {
    std::fs::read(variable_path(efivars, name)).ok().map(|bytes| bytes.get(4..).unwrap_or_default().to_vec())
}

fn write_variable(efivars: &Path, name: &str, data: &[u8]) -> std::io::Result<()> {
    let path = variable_path(efivars, name);
    if let Ok(existing) = std::fs::File::open(&path)
        && let Ok(flags) = ioctl_getflags(&existing)
        && flags.contains(IFlags::IMMUTABLE)
    {
        ioctl_setflags(&existing, flags.difference(IFlags::IMMUTABLE))?;
    }
    let mut contents = ATTRIBUTES.to_le_bytes().to_vec();
    contents.extend_from_slice(data);
    std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&path)?.write_all(&contents)
}

fn boot_numbers(efivars: &Path) -> Vec<u16> {
    let suffix = format!("-{GLOBAL_VARIABLE_GUID}");
    std::fs::read_dir(efivars)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let number = name.strip_suffix(&suffix)?.strip_prefix("Boot")?;
            (number.len() == 4).then(|| u16::from_str_radix(number, 16).ok()).flatten()
        })
        .collect()
}

fn description_of(option: &[u8]) -> String {
    let units: Vec<u16> = option
        .get(6..)
        .unwrap_or_default()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|unit| *unit != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

#[must_use]
pub fn ordered_first(order: &[u8], number: u16) -> Vec<u8> {
    let mut entries: Vec<u16> = order
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .filter(|entry| *entry != number)
        .collect();
    entries.insert(0, number);
    entries.iter().flat_map(|entry| entry.to_le_bytes()).collect()
}

pub fn install_boot_entry(efivars: &Path, entry: &BootEntry) -> std::io::Result<u16> {
    let numbers = boot_numbers(efivars);
    let existing = numbers.iter().copied().find(|number| {
        read_variable(efivars, &format!("Boot{number:04X}"))
            .is_some_and(|option| description_of(&option) == entry.description)
    });
    let number = existing
        .or_else(|| (0..=u16::MAX).find(|candidate| !numbers.contains(candidate)))
        .ok_or_else(|| std::io::Error::other("every boot entry number is taken"))?;
    write_variable(efivars, &format!("Boot{number:04X}"), &entry.load_option())?;
    let order = read_variable(efivars, BOOT_ORDER).unwrap_or_default();
    write_variable(efivars, BOOT_ORDER, &ordered_first(&order, number))?;
    Ok(number)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> BootEntry {
        BootEntry {
            description: String::from("Amafu"),
            partition_number: 1,
            first_sector: 2048,
            sector_count: 524_288,
            partition_guid_le: [7; 16],
            loader_path: LOADER_PATH.to_owned(),
        }
    }

    #[test]
    fn a_load_option_carries_its_description_and_a_hard_drive_then_file_path() {
        let option = entry().load_option();
        assert_eq!(&option[..4], &1_u32.to_le_bytes());
        assert_eq!(description_of(&option), "Amafu");
        let path_start = 6 + utf16_terminated("Amafu").len();
        assert_eq!(&option[path_start..path_start + 2], &[MEDIA_DEVICE_PATH, HARD_DRIVE_SUBTYPE]);
        let path_length = usize::from(u16::from_le_bytes([option[4], option[5]]));
        assert_eq!(option.len(), path_start + path_length);
        assert!(option.ends_with(&END_OF_PATH));
    }

    #[test]
    fn the_entry_goes_first_in_the_boot_order_once() {
        assert_eq!(ordered_first(&[1, 0, 3, 0, 2, 0], 3), vec![3, 0, 1, 0, 2, 0]);
        assert_eq!(ordered_first(&[], 5), vec![5, 0]);
    }

    #[test]
    fn installing_twice_reuses_the_same_entry_and_puts_it_first() {
        let efivars = tempfile::tempdir().unwrap();
        write_variable(efivars.path(), "Boot0000", &[1, 0, 0, 0, 0, 0]).unwrap();
        write_variable(efivars.path(), BOOT_ORDER, &[0, 0]).unwrap();
        let first = install_boot_entry(efivars.path(), &entry()).unwrap();
        let second = install_boot_entry(efivars.path(), &entry()).unwrap();
        assert_eq!(first, 1);
        assert_eq!(first, second);
        assert_eq!(read_variable(efivars.path(), BOOT_ORDER).unwrap(), vec![1, 0, 0, 0]);
    }
}
