use std::time::{Duration, Instant};

const INITIAL_DELAY: u64 = 15;
const MAX_DELAY: u64 = 300;

pub(super) struct OfflineBackoff {
    failures: u32,
    retry_at: Instant,
}

impl OfflineBackoff {
    pub(super) fn first_failure(now: Instant) -> Self {
        Self { failures: 1, retry_at: now + Duration::from_secs(INITIAL_DELAY) }
    }

    pub(super) fn failed_again(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        let multiplier = 1u64 << self.failures.saturating_sub(1).min(5);
        self.retry_at = now + Duration::from_secs(INITIAL_DELAY.saturating_mul(multiplier).min(MAX_DELAY));
    }

    pub(super) fn remaining(&self, now: Instant) -> Option<Duration> {
        self.retry_at.checked_duration_since(now).filter(|delay| !delay.is_zero())
    }
}

#[test]
fn offline_backoff_grows_to_a_cap_and_eventually_becomes_due() {
    let now = Instant::now();
    let mut backoff = OfflineBackoff::first_failure(now);
    assert_eq!(backoff.remaining(now), Some(Duration::from_secs(15)));
    backoff.failed_again(now);
    assert_eq!(backoff.remaining(now), Some(Duration::from_secs(30)));
    for _ in 0..10 { backoff.failed_again(now); }
    assert_eq!(backoff.remaining(now), Some(Duration::from_secs(300)));
    assert_eq!(backoff.remaining(now + Duration::from_secs(300)), None);
}
