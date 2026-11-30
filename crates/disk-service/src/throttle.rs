use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

pub const RECOVERY_BYTES_PER_SECOND: u64 = 128 * 1024 * 1024;
const GUEST_ACTIVE_FOR: Duration = Duration::from_secs(1);
const SHARE_WHILE_GUESTS_WORK: u64 = 4;
const NANOSECONDS_PER_SECOND: i128 = 1_000_000_000;

#[derive(Debug)]
struct Bucket {
    available: i128,
    refilled_at: Instant,
    guest_seen_at: Option<Instant>,
}

#[derive(Debug)]
pub struct RecoveryBudget {
    bytes_per_second: u64,
    bucket: Mutex<Bucket>,
}

impl RecoveryBudget {
    #[must_use]
    pub fn new(bytes_per_second: u64, now: Instant) -> Self {
        Self {
            bytes_per_second,
            bucket: Mutex::new(Bucket { available: 0, refilled_at: now, guest_seen_at: None }),
        }
    }

    pub fn note_guest_io(&self, now: Instant) {
        self.bucket.lock().unwrap_or_else(PoisonError::into_inner).guest_seen_at = Some(now);
    }

    fn rate(&self, bucket: &Bucket, now: Instant) -> i128 {
        let guests_work =
            bucket.guest_seen_at.is_some_and(|seen| now.duration_since(seen) < GUEST_ACTIVE_FOR);
        let rate =
            if guests_work { self.bytes_per_second / SHARE_WHILE_GUESTS_WORK } else { self.bytes_per_second };
        i128::from(rate.max(1))
    }

    #[must_use]
    pub fn delay_for(&self, bytes: u64, now: Instant) -> Duration {
        let mut bucket = self.bucket.lock().unwrap_or_else(PoisonError::into_inner);
        let rate = self.rate(&bucket, now);
        let elapsed = i128::try_from(now.duration_since(bucket.refilled_at).as_nanos()).unwrap_or(i128::MAX);
        let refill = elapsed.saturating_mul(rate) / NANOSECONDS_PER_SECOND;
        bucket.available = bucket.available.saturating_add(refill).min(rate);
        bucket.refilled_at = now;
        bucket.available -= i128::from(bytes);
        if bucket.available >= 0 {
            return Duration::ZERO;
        }
        let nanoseconds = (-bucket.available).saturating_mul(NANOSECONDS_PER_SECOND) / rate;
        Duration::from_nanos(u64::try_from(nanoseconds).unwrap_or(u64::MAX))
    }

    pub async fn wait_for(&self, bytes: u64) {
        let delay = self.delay_for(bytes, Instant::now());
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEBIBYTE: u64 = 1024 * 1024;

    #[test]
    fn recovery_runs_at_its_budget() {
        let start = Instant::now();
        let budget = RecoveryBudget::new(100 * MEBIBYTE, start);
        let delay = budget.delay_for(50 * MEBIBYTE, start);
        assert_eq!(delay, Duration::from_millis(500));
        assert_eq!(budget.delay_for(50 * MEBIBYTE, start + Duration::from_secs(2)), Duration::ZERO);
    }

    #[test]
    fn recovery_slows_down_while_guests_use_the_disk() {
        let start = Instant::now();
        let budget = RecoveryBudget::new(100 * MEBIBYTE, start);
        budget.note_guest_io(start);
        assert_eq!(budget.delay_for(25 * MEBIBYTE, start), Duration::from_secs(1));
        let later = start + Duration::from_secs(5);
        assert_eq!(budget.delay_for(0, later), Duration::ZERO);
        assert_eq!(budget.delay_for(50 * MEBIBYTE, later + Duration::from_secs(1)), Duration::ZERO);
    }
}
