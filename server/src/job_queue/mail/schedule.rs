//! When a mail job that failed is tried again.

use std::time::Duration;

use crate::job_queue::Backoffs;

/// Retries for about nine hours, so that mail outlasts a relay's ordinary outage.
pub(super) const BACKOFFS: Backoffs = Backoffs {
    first: Duration::from_secs(30),
    rest: &[
        Duration::from_mins(2),
        Duration::from_mins(10),
        Duration::from_mins(30),
        Duration::from_hours(2),
        Duration::from_hours(6),
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mail_is_retried_for_about_nine_hours() {
        let seconds = |wait: Duration| wait.as_secs();
        assert_eq!(seconds(BACKOFFS.first), 30);
        let rest: Vec<_> = BACKOFFS.rest.iter().copied().map(seconds).collect();
        assert_eq!(rest, [120, 600, 1800, 7200, 21600]);
    }
}
