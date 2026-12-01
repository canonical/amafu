use amafu_installation::layout::GIBIBYTE;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskFact {
    pub name: String,
    pub size_bytes: u64,
    pub class: String,
    pub model: String,
    pub serial: String,
    pub partitions: Vec<String>,
    pub is_installer: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceFact {
    pub name: String,
    pub has_link: bool,
    pub speed_megabits: Option<u32>,
    pub mac: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineFacts {
    pub version: String,
    pub signed_by: String,
    pub secure_boot: Option<bool>,
    pub processors: String,
    pub has_virtualisation: bool,
    pub memory_bytes: u64,
    pub clock: String,
    pub disks: Vec<DiskFact>,
    pub interfaces: Vec<InterfaceFact>,
}

pub const SMALLEST_MEMORY_GIBIBYTES: u64 = 4;

impl MachineFacts {
    #[must_use]
    pub fn memory_gibibytes(&self) -> u64 {
        self.memory_bytes.div_ceil(GIBIBYTE)
    }

    #[must_use]
    pub fn installable_disks(&self) -> Vec<&DiskFact> {
        self.disks.iter().filter(|disk| !disk.is_installer).collect()
    }

    #[must_use]
    pub fn blockers(&self) -> Vec<String> {
        let mut blockers = Vec::new();
        if !self.has_virtualisation {
            blockers.push(String::from("the processors offer no hardware virtualisation (VT-x or AMD-V)"));
        }
        if self.memory_gibibytes() < SMALLEST_MEMORY_GIBIBYTES {
            blockers.push(String::from("Amafu needs at least 4 GiB of memory"));
        }
        if self.installable_disks().is_empty() {
            blockers.push(String::from("there is no disk to install on"));
        }
        if self.interfaces.is_empty() {
            blockers.push(String::from("there is no network interface"));
        }
        blockers
    }
}

#[must_use]
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes;
    for unit in UNITS {
        if value < 1000 {
            return format!("{value} {unit}");
        }
        value /= 1000;
    }
    let tenths = bytes / 100_000_000_000;
    format!("{}.{} TB", tenths / 10, tenths % 10)
}
