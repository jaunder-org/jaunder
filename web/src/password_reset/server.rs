//! Password-reset vertical — server-only admission (ADR-0070).

use std::{
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use host::rate_limit::TokenBucket;

/// Requests admitted at once before the rate applies.
const BURST: u32 = 30;
/// One more request is admitted per period: far above real demand, and an
/// eighth of the runner's ~4 jobs a second (#2301).
const REFILL: Duration = Duration::from_secs(2);

/// The process's one limit on password-reset requests, taken before the request
/// writes. It counts requests, not whom they name, so a refusal says nothing
/// about any account.
pub struct PasswordResetAdmission {
    bucket: Mutex<TokenBucket>,
}

impl Default for PasswordResetAdmission {
    fn default() -> Self {
        Self::new()
    }
}

impl PasswordResetAdmission {
    #[must_use]
    pub fn new() -> Self {
        Self::with_burst(BURST)
    }

    /// A limit that admits `burst` requests at once; tests pick a small one to
    /// spend.
    pub(super) fn with_burst(burst: u32) -> Self {
        Self {
            bucket: Mutex::new(TokenBucket::full(burst, REFILL, Instant::now())),
        }
    }

    /// Whether one more request may be admitted now.
    #[must_use]
    pub fn admit(&self) -> bool {
        self.admit_at(Instant::now())
    }

    fn admit_at(&self, now: Instant) -> bool {
        self.bucket
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .try_take(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_is_admitted_then_one_request_per_period() {
        let admission = PasswordResetAdmission::new();
        let now = Instant::now();
        for _ in 0..BURST {
            assert!(admission.admit_at(now));
        }
        assert!(!admission.admit_at(now));
        assert!(admission.admit_at(now + REFILL));
        assert!(!admission.admit_at(now + REFILL));
    }
}
