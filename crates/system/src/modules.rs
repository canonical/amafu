use std::fs::File;
use std::path::Path;

use rustix::io::Errno;

#[derive(Debug, thiserror::Error)]
pub enum ModuleError {
    #[error("the module list {path} cannot be read: {cause}")]
    List { path: String, cause: std::io::Error },
    #[error("module {module} cannot be loaded: {cause}")]
    Load { module: String, cause: std::io::Error },
}

fn is_unsupported_by_hardware(error: Errno) -> bool {
    matches!(error, Errno::OPNOTSUPP | Errno::NODEV | Errno::NXIO)
}

pub fn load_listed_modules(directory: &Path, list: &Path) -> Result<usize, ModuleError> {
    let contents = std::fs::read_to_string(list)
        .map_err(|cause| ModuleError::List { path: list.display().to_string(), cause })?;
    let mut loaded = 0;
    for module in contents.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let failure = |cause: std::io::Error| ModuleError::Load { module: module.to_owned(), cause };
        let file = File::open(directory.join(module)).map_err(failure)?;
        match rustix::system::finit_module(&file, c"", 0) {
            Ok(()) => loaded += 1,
            Err(Errno::EXIST) => {}
            Err(error) if is_unsupported_by_hardware(error) => {
                tracing::info!(module, %error, "this hardware does not support the module");
            }
            Err(error) => return Err(failure(error.into())),
        }
    }
    Ok(loaded)
}

const COMPRESSED_FILE: i32 = 4;
const DRIVERS_FILE: &str = "drivers";
const ALIASES_FILE: &str = "aliases";

pub struct HardwareDrivers {
    directory: std::path::PathBuf,
    aliases: Vec<(String, String)>,
    dependencies: std::collections::HashMap<String, Vec<String>>,
    attempted: std::collections::HashSet<String>,
}

fn read_table(path: &Path) -> Result<Vec<Vec<String>>, ModuleError> {
    let contents = std::fs::read_to_string(path)
        .map_err(|cause| ModuleError::List { path: path.display().to_string(), cause })?;
    Ok(contents
        .lines()
        .map(|line| line.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
        .filter(|words| !words.is_empty())
        .collect())
}

fn matches_pattern(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|skip| matches_pattern(rest, &text[skip..])),
        Some((b'?', rest)) => !text.is_empty() && matches_pattern(rest, &text[1..]),
        Some((b'[', rest)) => {
            let Some(end) = rest.iter().skip(1).position(|byte| *byte == b']').map(|position| position + 1)
            else {
                return text.first() == Some(&b'[') && matches_pattern(rest, &text[1..]);
            };
            let Some((first, remaining)) = text.split_first() else {
                return false;
            };
            let class = &rest[..end];
            let (negated, class) = match class.split_first() {
                Some((b'!' | b'^', inner)) => (true, inner),
                _ => (false, class),
            };
            let mut found = false;
            let mut index = 0;
            while index < class.len() {
                if index + 2 < class.len() && class[index + 1] == b'-' {
                    found |= (class[index]..=class[index + 2]).contains(first);
                    index += 3;
                } else {
                    found |= class[index] == *first;
                    index += 1;
                }
            }
            found != negated && matches_pattern(&rest[end + 1..], remaining)
        }
        Some((literal, rest)) => text.first() == Some(literal) && matches_pattern(rest, &text[1..]),
    }
}

fn device_aliases(devices: &Path) -> Vec<String> {
    let mut pending = vec![devices.to_path_buf()];
    let mut found = Vec::new();
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file()
                && entry.file_name() == "modalias"
                && let Ok(alias) = std::fs::read_to_string(entry.path())
                && !alias.trim().is_empty()
            {
                found.push(alias.trim().to_owned());
            }
        }
    }
    found
}

impl HardwareDrivers {
    pub fn open(directory: &Path) -> Result<Self, ModuleError> {
        let aliases = read_table(&directory.join(ALIASES_FILE))?
            .into_iter()
            .filter_map(|words| match words.as_slice() {
                [pattern, module] => Some((pattern.clone(), module.clone())),
                _ => None,
            })
            .collect();
        let dependencies = read_table(&directory.join(DRIVERS_FILE))?
            .into_iter()
            .map(|mut words| {
                let module = words.remove(0);
                (module, words)
            })
            .collect();
        Ok(Self {
            directory: directory.to_path_buf(),
            aliases,
            dependencies,
            attempted: std::collections::HashSet::new(),
        })
    }

    fn wanted_for(&self, alias: &str) -> Vec<String> {
        self.aliases
            .iter()
            .filter(|(pattern, _)| matches_pattern(pattern.as_bytes(), alias.as_bytes()))
            .map(|(_, module)| module.clone())
            .collect()
    }

    fn load_one(&mut self, module: &str) -> bool {
        if !self.attempted.insert(module.to_owned()) {
            return false;
        }
        let file = match File::open(self.directory.join(module)) {
            Ok(file) => file,
            Err(error) => {
                tracing::warn!(module, %error, "a hardware driver is missing from the image");
                return false;
            }
        };
        let flags = if Path::new(module).extension().is_some_and(|extension| extension == "zst") {
            COMPRESSED_FILE
        } else {
            0
        };
        match rustix::system::finit_module(&file, c"", flags) {
            Ok(()) => {
                tracing::info!(module, "hardware driver loaded");
                true
            }
            Err(Errno::EXIST) => false,
            Err(error) if is_unsupported_by_hardware(error) => false,
            Err(error) => {
                tracing::warn!(module, %error, "a hardware driver cannot be loaded");
                false
            }
        }
    }

    pub fn load_for_devices(&mut self, devices: &Path) -> usize {
        let mut loaded = 0;
        for alias in device_aliases(devices) {
            for module in self.wanted_for(&alias) {
                if self.attempted.contains(&module) {
                    continue;
                }
                let order = self.dependencies.get(&module).cloned().unwrap_or_default();
                for dependency in order {
                    loaded += usize::from(self.load_one(&dependency));
                }
                loaded += usize::from(self.load_one(&module));
            }
        }
        loaded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_match_like_the_kernel_tables() {
        let usb_storage = "usb:v*p*d*dc*dsc*dp*ic08isc06ip50in*";
        let stick = "usb:v0781p5581d0100dc00dsc00dp00ic08isc06ip50in00";
        assert!(matches_pattern(usb_storage.as_bytes(), stick.as_bytes()));
        assert!(!matches_pattern(
            usb_storage.as_bytes(),
            b"usb:v0781p5581d0100dc00dsc00dp00ic03isc01ip01in00"
        ));
        assert!(matches_pattern(
            b"pci:v00008086d*sv*sd*bc02sc00i*",
            b"pci:v00008086d000015F3sv00008086sd00000000bc02sc00i00"
        ));
        assert!(matches_pattern(b"acpi*:PNP0[Aa]0[38]:*", b"acpi:PNP0A08:"));
        assert!(!matches_pattern(b"acpi*:PNP0[Aa]0[38]:*", b"acpi:PNP0A05:"));
        assert!(matches_pattern(b"x?z", b"xyz"));
    }

    #[test]
    fn devices_are_matched_to_drivers_and_dependencies() {
        let devices = tempfile::tempdir().unwrap();
        let interface = devices.path().join("pci0000:00/0000:00:14.0/usb2/2-1/2-1:1.0");
        std::fs::create_dir_all(&interface).unwrap();
        std::fs::write(interface.join("modalias"), "usb:v0781p5581d0100dc00dsc00dp00ic08isc06ip50in00\n")
            .unwrap();
        let drivers = tempfile::tempdir().unwrap();
        std::fs::write(
            drivers.path().join(DRIVERS_FILE),
            "uas.ko.zst usb-storage.ko.zst\nusb-storage.ko.zst\n",
        )
        .unwrap();
        std::fs::write(
            drivers.path().join(ALIASES_FILE),
            "usb:v*p*d*dc*dsc*dp*ic08isc06ip50in* usb-storage.ko.zst\nusb:v*p*d*dc*dsc*dp*ic08isc06ip62in* uas.ko.zst\n",
        )
        .unwrap();
        let table = HardwareDrivers::open(drivers.path()).unwrap();
        let aliases = device_aliases(devices.path());
        assert_eq!(aliases.len(), 1);
        assert_eq!(table.wanted_for(&aliases[0]), vec![String::from("usb-storage.ko.zst")]);
        assert_eq!(table.dependencies["uas.ko.zst"], vec![String::from("usb-storage.ko.zst")]);
    }
}
