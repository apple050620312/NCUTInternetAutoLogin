use crate::Status;
use std::time::{Duration, Instant};

const FIRST_DELAY_SECONDS: u64 = 15;
const MAX_DELAY_SECONDS: u64 = 300;

/// Spaces out login submissions after the gateway rejects them, so a wrong
/// password is not posted on every check. Connectivity checks are not delayed.
#[derive(Debug, Default)]
pub struct LoginBackoff {
    revision: u64,
    failures: u32,
    retry_at: Option<Instant>,
}

impl LoginBackoff {
    /// Forget earlier failures once the settings have changed.
    pub fn sync(&mut self, revision: u64) {
        if self.revision != revision {
            *self = Self {
                revision,
                ..Self::default()
            };
        }
    }

    pub(crate) fn is_waiting(&self, now: Instant) -> bool {
        self.retry_at.is_some_and(|retry_at| now < retry_at)
    }

    pub(crate) fn record(&mut self, status: Status, now: Instant) {
        match status {
            Status::LoginFailed => {
                let delay = (FIRST_DELAY_SECONDS << self.failures.min(5)).min(MAX_DELAY_SECONDS);
                self.failures = self.failures.saturating_add(1);
                self.retry_at = Some(now + Duration::from_secs(delay));
            }
            Status::Online => {
                self.failures = 0;
                self.retry_at = None;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_up_to_the_limit_and_resets_when_online() {
        let now = Instant::now();
        let mut backoff = LoginBackoff::default();
        assert!(!backoff.is_waiting(now));
        for delay in [15, 30, 60, 120, 240, 300, 300] {
            backoff.record(Status::LoginFailed, now);
            assert!(backoff.is_waiting(now + Duration::from_secs(delay - 1)));
            assert!(!backoff.is_waiting(now + Duration::from_secs(delay)));
        }
        // Losing the network does not make a rejected password valid.
        backoff.record(Status::Unstable, now);
        assert!(backoff.is_waiting(now));
        backoff.record(Status::Online, now);
        assert!(!backoff.is_waiting(now));
        backoff.record(Status::LoginFailed, now);
        assert!(!backoff.is_waiting(now + Duration::from_secs(15)));
    }

    #[test]
    fn a_new_revision_clears_the_wait() {
        let now = Instant::now();
        let mut backoff = LoginBackoff::default();
        backoff.record(Status::LoginFailed, now);
        backoff.sync(0);
        assert!(backoff.is_waiting(now));
        backoff.sync(1);
        assert!(!backoff.is_waiting(now));
    }
}
