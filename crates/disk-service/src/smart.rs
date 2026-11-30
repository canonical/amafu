use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use amafu_domain::kinds::block_device::DiskHealth;
use amafu_interfaces::ExternalTool;
use serde_json::Value;

const ASKED_AT_MOST_EVERY: Duration = Duration::from_secs(600);
const REALLOCATED_SECTORS: u64 = 5;

fn number(report: &Value, pointer: &str) -> Option<u64> {
    report.pointer(pointer).and_then(Value::as_u64)
}

fn reallocated_sectors(report: &Value) -> Option<u64> {
    report
        .pointer("/ata_smart_attributes/table")?
        .as_array()?
        .iter()
        .find(|attribute| attribute.get("id").and_then(Value::as_u64) == Some(REALLOCATED_SECTORS))
        .and_then(|attribute| number(attribute, "/raw/value"))
        .or_else(|| number(report, "/scsi_grown_defect_list"))
}

#[must_use]
pub fn health_from_report(report: &Value) -> Option<DiskHealth> {
    let passed = report.pointer("/smart_status/passed")?.as_bool()?;
    let nvme = "/nvme_smart_health_information_log";
    let has_nvme_warning =
        number(report, &format!("{nvme}/critical_warning")).is_some_and(|warning| warning != 0);
    Some(DiskHealth {
        passed: passed && !has_nvme_warning,
        temperature_celsius: number(report, "/temperature/current"),
        power_on_hours: number(report, "/power_on_time/hours"),
        reallocated_sectors: reallocated_sectors(report),
        media_errors: number(report, &format!("{nvme}/media_errors")),
        percentage_used: number(report, &format!("{nvme}/percentage_used")),
    })
}

pub struct SmartReader {
    smartctl: Option<ExternalTool>,
    asked: Mutex<BTreeMap<String, (Instant, Option<DiskHealth>)>>,
}

impl SmartReader {
    #[must_use]
    pub fn new(smartctl: Option<ExternalTool>) -> Self {
        Self { smartctl, asked: Mutex::default() }
    }

    fn ask(&self, device: &str) -> Option<DiskHealth> {
        let output =
            self.smartctl.as_ref()?.command().args(["--json=c", "-H", "-A", device]).output().ok()?;
        health_from_report(&serde_json::from_slice(&output.stdout).ok()?)
    }

    pub fn health(&self, device: &str) -> Option<DiskHealth> {
        if let Some((at, health)) = self.asked.lock().unwrap_or_else(PoisonError::into_inner).get(device)
            && at.elapsed() < ASKED_AT_MOST_EVERY
        {
            return *health;
        }
        let health = self.ask(device);
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(device.to_owned(), (Instant::now(), health));
        health
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_sata_disk_reports_its_reallocated_sectors() {
        let report = json!({
            "smart_status": {"passed": true},
            "temperature": {"current": 34},
            "power_on_time": {"hours": 18_000},
            "ata_smart_attributes": {"table": [
                {"id": 1, "raw": {"value": 0}},
                {"id": 5, "raw": {"value": 12}},
            ]},
        });
        let health = health_from_report(&report).unwrap();
        assert!(health.passed);
        assert_eq!(health.reallocated_sectors, Some(12));
        assert_eq!(health.temperature_celsius, Some(34));
        assert_eq!(health.power_on_hours, Some(18_000));
    }

    #[test]
    fn an_nvme_disk_with_a_critical_warning_is_failing_even_if_it_passes() {
        let report = json!({
            "smart_status": {"passed": true},
            "nvme_smart_health_information_log": {"critical_warning": 4, "media_errors": 3, "percentage_used": 97},
        });
        let health = health_from_report(&report).unwrap();
        assert!(!health.passed);
        assert_eq!((health.media_errors, health.percentage_used), (Some(3), Some(97)));
    }

    #[test]
    fn a_disk_without_smart_has_no_health() {
        assert_eq!(health_from_report(&json!({"smartctl": {"exit_status": 4}})), None);
    }
}
