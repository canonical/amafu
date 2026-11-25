use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

pub const BUDGET_WINDOW: Duration = Duration::from_secs(60);
pub const BYTES_PER_KIND_PER_WINDOW: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Overspend {
    pub writes: u64,
    pub bytes: u64,
}

#[derive(Debug, Default)]
struct Window {
    started: Option<Instant>,
    writes: u64,
    bytes: u64,
    is_reported: bool,
}

#[derive(Debug, Default)]
pub struct WriteBudget {
    windows: Mutex<BTreeMap<String, Window>>,
}

impl WriteBudget {
    pub fn record(&self, kind: &str, bytes: usize, now: Instant) -> Option<Overspend> {
        let mut windows = self.windows.lock().unwrap_or_else(PoisonError::into_inner);
        let window = windows.entry(kind.to_owned()).or_default();
        if window.started.is_none_or(|started| now.duration_since(started) >= BUDGET_WINDOW) {
            *window = Window { started: Some(now), ..Window::default() };
        }
        window.writes += 1;
        window.bytes += u64::try_from(bytes).unwrap_or(u64::MAX);
        if window.bytes <= BYTES_PER_KIND_PER_WINDOW || window.is_reported {
            return None;
        }
        window.is_reported = true;
        Some(Overspend { writes: window.writes, bytes: window.bytes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_is_reported_once_per_window_when_it_writes_more_than_its_budget() {
        let budget = WriteBudget::default();
        let start = Instant::now();
        let object = 512 * 1024;
        let reports: Vec<_> =
            (0..20).filter_map(|_| budget.record("StoragePlacement", object, start)).collect();
        assert_eq!(reports, vec![Overspend { writes: 9, bytes: 9 * 512 * 1024 }]);
        assert_eq!(budget.record("Node", 1024, start), None);
        let later = start + BUDGET_WINDOW;
        assert_eq!(budget.record("StoragePlacement", object, later), None);
    }
}
