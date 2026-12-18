//! The token bucket every in-process admission limit shares.
//!
//! A bucket admits a burst, then one more admission per refill period. Callers
//! own its key, if any, its clock and its lock, and pass it the current instant.

use std::time::{Duration, Instant};

/// A burst of admissions, refilled one token per period.
#[derive(Debug, Clone)]
pub struct TokenBucket {
    burst: u32,
    refill: Duration,
    tokens: u32,
    last_refill: Instant,
}

impl TokenBucket {
    /// A full bucket of `burst` tokens, refilled one token every `refill`.
    #[must_use]
    pub const fn full(burst: u32, refill: Duration, now: Instant) -> Self {
        Self {
            burst,
            refill,
            tokens: burst,
            last_refill: now,
        }
    }

    /// Takes a token if one is left.
    pub fn try_take(&mut self, now: Instant) -> bool {
        self.refill(now);
        if self.tokens == 0 {
            return false;
        }
        self.tokens -= 1;
        true
    }

    /// Whether every token is back.
    pub fn is_full(&mut self, now: Instant) -> bool {
        self.refill(now);
        self.tokens == self.burst
    }

    fn refill(&mut self, now: Instant) {
        if self.tokens == self.burst {
            // Time spent full earns nothing, so a token taken after an idle
            // spell waits a whole period to come back.
            self.last_refill = now;
            return;
        }
        let elapsed = now.saturating_duration_since(self.last_refill);
        // A zero period refills at once.
        let periods = elapsed
            .as_nanos()
            .checked_div(self.refill.as_nanos())
            .unwrap_or(u128::MAX);
        let missing = self.burst - self.tokens;
        match u32::try_from(periods) {
            Ok(periods) if periods < missing => {
                self.tokens += periods;
                // Keeps the part of a period already waited.
                self.last_refill += self.refill * periods;
            }
            _ => {
                self.tokens = self.burst;
                self.last_refill = now;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: Duration = Duration::from_secs(2);

    fn drained(burst: u32, now: Instant) -> TokenBucket {
        let mut bucket = TokenBucket::full(burst, PERIOD, now);
        for _ in 0..burst {
            assert!(bucket.try_take(now));
        }
        bucket
    }

    #[test]
    fn a_full_bucket_admits_its_burst_then_refuses() {
        let now = Instant::now();
        let mut bucket = drained(3, now);
        assert!(!bucket.try_take(now));
    }

    #[test]
    fn each_whole_period_returns_one_token_up_to_the_burst() {
        let start = Instant::now();
        let mut bucket = drained(3, start);
        assert!(!bucket.try_take(start + PERIOD / 2));
        let half_past = start + PERIOD + PERIOD / 2;
        assert!(bucket.try_take(half_past));
        assert!(!bucket.try_take(half_past));
        // The half period waited past the refill counts toward the next one.
        assert!(bucket.try_take(start + PERIOD * 2));
        assert!(bucket.is_full(start + PERIOD * 100));
        let mut bucket = drained(3, start);
        assert!(bucket.is_full(start + PERIOD * 3));
    }

    #[test]
    fn time_spent_full_does_not_accumulate() {
        let start = Instant::now();
        let mut bucket = TokenBucket::full(2, PERIOD, start);
        let later = start + PERIOD * 10;
        assert!(bucket.try_take(later));
        assert!(bucket.try_take(later));
        assert!(!bucket.try_take(later));
        assert!(!bucket.try_take(later + PERIOD / 2));
        assert!(bucket.try_take(later + PERIOD));
    }

    #[test]
    fn a_zero_period_refills_at_once() {
        let now = Instant::now();
        let mut bucket = TokenBucket::full(1, Duration::ZERO, now);
        assert!(bucket.try_take(now));
        assert!(bucket.try_take(now));
    }
}
