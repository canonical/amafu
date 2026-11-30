use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use amafu_domain::kinds::volume::VolumeQos;

const NANOSECONDS_PER_SECOND: i128 = 1_000_000_000;

#[derive(Debug, Clone, Copy)]
struct Bucket {
    rate: i128,
    burst: i128,
    available: i128,
    refilled_at: Instant,
}

impl Bucket {
    fn new(rate: u64, burst_seconds: u32, now: Instant) -> Self {
        let rate = i128::from(rate.max(1));
        let burst = rate.saturating_mul(i128::from(burst_seconds.max(1)));
        Self { rate, burst, available: burst, refilled_at: now }
    }

    fn take(&mut self, cost: u64, now: Instant) -> Duration {
        let elapsed =
            i128::try_from(now.saturating_duration_since(self.refilled_at).as_nanos()).unwrap_or(i128::MAX);
        let refill = elapsed.saturating_mul(self.rate) / NANOSECONDS_PER_SECOND;
        self.available = self.available.saturating_add(refill).min(self.burst);
        self.refilled_at = now;
        self.available -= i128::from(cost);
        if self.available >= 0 {
            return Duration::ZERO;
        }
        let nanoseconds = (-self.available).saturating_mul(NANOSECONDS_PER_SECOND) / self.rate;
        Duration::from_nanos(u64::try_from(nanoseconds).unwrap_or(u64::MAX))
    }
}

#[derive(Debug, Default)]
struct Buckets {
    limits: Option<VolumeQos>,
    operations: Option<Bucket>,
    bytes: Option<Bucket>,
}

#[derive(Debug, Default)]
pub struct VolumeLimiter {
    buckets: Mutex<Buckets>,
}

impl VolumeLimiter {
    #[must_use]
    pub fn new(limits: Option<VolumeQos>, now: Instant) -> Self {
        let limiter = Self::default();
        limiter.set(limits, now);
        limiter
    }

    pub fn set(&self, limits: Option<VolumeQos>, now: Instant) {
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        if buckets.limits == limits {
            return;
        }
        *buckets = Buckets {
            limits,
            operations: limits.and_then(|qos| Some(Bucket::new(qos.iops?, qos.burst_seconds, now))),
            bytes: limits.and_then(|qos| Some(Bucket::new(qos.bytes_per_second?, qos.burst_seconds, now))),
        };
    }

    #[must_use]
    pub fn limits(&self) -> Option<VolumeQos> {
        self.buckets.lock().unwrap_or_else(PoisonError::into_inner).limits
    }

    #[must_use]
    pub fn delay_for(&self, bytes: u64, now: Instant) -> Duration {
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        let for_operations = buckets.operations.as_mut().map_or(Duration::ZERO, |bucket| bucket.take(1, now));
        let for_bytes = buckets.bytes.as_mut().map_or(Duration::ZERO, |bucket| bucket.take(bytes, now));
        for_operations.max(for_bytes)
    }

    pub async fn admit(&self, bytes: u64) {
        let delay = self.delay_for(bytes, Instant::now());
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn qos(iops: Option<u64>, bytes_per_second: Option<u64>) -> VolumeQos {
        VolumeQos { iops, bytes_per_second, burst_seconds: 2 }
    }

    #[test]
    fn a_burst_is_free_and_then_operations_run_at_the_limit() {
        let start = Instant::now();
        let limiter = VolumeLimiter::new(Some(qos(Some(100), None)), start);
        for _ in 0..200 {
            assert_eq!(limiter.delay_for(4096, start), Duration::ZERO);
        }
        assert_eq!(limiter.delay_for(4096, start), Duration::from_millis(10));
        assert_eq!(limiter.delay_for(4096, start + Duration::from_secs(1)), Duration::ZERO);
    }

    #[test]
    fn the_stricter_limit_decides() {
        let start = Instant::now();
        let limiter = VolumeLimiter::new(Some(qos(Some(1000), Some(1024 * 1024))), start);
        assert_eq!(limiter.delay_for(2 * 1024 * 1024, start), Duration::ZERO);
        assert_eq!(limiter.delay_for(1024 * 1024, start), Duration::from_secs(1));
    }

    #[test]
    fn a_volume_without_limits_never_waits_and_limits_can_change() {
        let start = Instant::now();
        let limiter = VolumeLimiter::new(None, start);
        assert_eq!(limiter.delay_for(u64::MAX / 2, start), Duration::ZERO);
        limiter.set(Some(qos(Some(1), None)), start);
        assert_eq!(limiter.delay_for(4096, start), Duration::ZERO);
        assert_eq!(limiter.delay_for(4096, start), Duration::ZERO);
        assert_eq!(limiter.delay_for(4096, start), Duration::from_secs(1));
    }
}
