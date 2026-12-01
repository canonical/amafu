use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use amafu_system::modules::HardwareDrivers;

const HARDWARE_DIRECTORY: &str = "/usr/lib/amafu/hardware";
const SYSFS_DEVICES: &str = "/sys/devices";
const RESCAN_INTERVAL: Duration = Duration::from_secs(3);

static DRIVERS: Mutex<Option<HardwareDrivers>> = Mutex::new(None);

pub fn load_hardware_drivers() {
    let Ok(mut drivers) = DRIVERS.lock() else {
        return;
    };
    if drivers.is_none() {
        match HardwareDrivers::open(Path::new(HARDWARE_DIRECTORY)) {
            Ok(opened) => *drivers = Some(opened),
            Err(error) => {
                tracing::warn!(%error, "no hardware drivers are available");
                return;
            }
        }
    }
    if let Some(drivers) = drivers.as_mut() {
        let loaded = drivers.load_for_devices(Path::new(SYSFS_DEVICES));
        if loaded > 0 {
            tracing::info!(loaded, "hardware drivers loaded for the devices found");
        }
    }
}

pub fn keep_loading_hardware_drivers() {
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(RESCAN_INTERVAL);
            load_hardware_drivers();
        }
    });
}
