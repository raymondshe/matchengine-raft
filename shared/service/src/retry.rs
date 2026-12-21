//! Shared retry/backoff and rate-limited failure logging helpers.
//!
//! Worker loops that talk to rolling Raft groups and Services can fail for a
//! few seconds during leader election or pod replacement. They need bounded
//! exponential reconnect delays and should not emit one warning per failed
//! poll. [`Backoff`] provides the delay schedule; [`FailureLog`] tracks one
//! failure episode and tells the caller when a warning is due, including how
//! many identical failures were suppressed since the previous warning.

use std::time::Duration;
use std::time::Instant;

/// Bounded exponential retry delay (initial, ×2, capped at `max`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    initial: Duration,
    max: Duration,
    next: Duration,
}

impl Backoff {
    /// Creates a backoff schedule. Delays are clamped to at least 1 ms so a
    /// zero poll interval cannot turn a failure into a busy loop.
    pub fn new(initial: Duration, max: Duration) -> Self {
        let initial = initial.max(Duration::from_millis(1));
        let max = max.max(initial);
        Self {
            initial,
            max,
            next: initial,
        }
    }

    /// Returns the delay for this attempt and advances the schedule.
    pub fn next_delay(&mut self) -> Duration {
        let delay = self.next;
        self.next = self.next.saturating_mul(2).min(self.max);
        delay
    }

    /// Restores the initial delay after a successful operation.
    pub fn reset(&mut self) {
        self.next = self.initial;
    }

    /// Delay that the next call to [`Self::next_delay`] will return.
    pub fn current(&self) -> Duration {
        self.next
    }

    pub fn initial(&self) -> Duration {
        self.initial
    }

    pub fn max(&self) -> Duration {
        self.max
    }

    /// True after at least one delay has been handed out without a reset.
    pub fn is_backed_off(&self) -> bool {
        self.next > self.initial
    }
}

/// A warning that should be emitted now for an ongoing failure episode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailureNotice {
    /// Total failures observed in this episode, including this one.
    pub attempts: u64,
    /// Time elapsed since the episode started.
    pub elapsed_ms: u64,
    /// Failures suppressed since the previous emitted warning.
    pub suppressed: u64,
}

/// An informational recovery notice for a failure episode that ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryNotice {
    /// Total failures observed in the episode.
    pub attempts: u64,
    /// Total duration of the episode.
    pub elapsed_ms: u64,
    /// Total failures suppressed during the episode.
    pub suppressed: u64,
}

/// Rate limiter for warnings about a repeated failure.
///
/// The first failure of an episode is emitted immediately. Subsequent failures
/// are counted and only emit again once `interval` has elapsed since the last
/// emitted warning; that warning carries the suppressed count. A successful
/// operation ends the episode and returns a [`RecoveryNotice`] so callers can
/// log one recovery line without flooding at normal cadence.
#[derive(Debug)]
pub struct FailureLog {
    interval: Duration,
    active_since: Option<Instant>,
    attempts: u64,
    last_warn: Option<Instant>,
    suppressed_since_warn: u64,
    suppressed_episode: u64,
    suppressed_total: u64,
}

impl FailureLog {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval: interval.max(Duration::from_millis(1)),
            active_since: None,
            attempts: 0,
            last_warn: None,
            suppressed_since_warn: 0,
            suppressed_episode: 0,
            suppressed_total: 0,
        }
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    pub fn is_failing(&self) -> bool {
        self.active_since.is_some()
    }

    pub fn attempts(&self) -> u64 {
        self.attempts
    }

    /// Total failures suppressed over the lifetime of this log.
    pub fn suppressed_total(&self) -> u64 {
        self.suppressed_total
    }

    /// Records one failure and returns a notice when a warning is due.
    pub fn fail(&mut self) -> Option<FailureNotice> {
        self.fail_at(Instant::now())
    }

    /// Records one success and ends the active episode, returning a recovery
    /// notice when there was an active failure.
    pub fn succeed(&mut self) -> Option<RecoveryNotice> {
        self.succeed_at(Instant::now())
    }

    fn fail_at(&mut self, now: Instant) -> Option<FailureNotice> {
        let active_since = *self.active_since.get_or_insert(now);
        self.attempts = self.attempts.saturating_add(1);
        let due = self
            .last_warn
            .is_none_or(|last| now.saturating_duration_since(last) >= self.interval);
        if due {
            let suppressed = std::mem::take(&mut self.suppressed_since_warn);
            self.last_warn = Some(now);
            Some(FailureNotice {
                attempts: self.attempts,
                elapsed_ms: saturating_ms(now.saturating_duration_since(active_since)),
                suppressed,
            })
        } else {
            self.suppressed_since_warn = self.suppressed_since_warn.saturating_add(1);
            self.suppressed_episode = self.suppressed_episode.saturating_add(1);
            self.suppressed_total = self.suppressed_total.saturating_add(1);
            None
        }
    }

    fn succeed_at(&mut self, now: Instant) -> Option<RecoveryNotice> {
        let active_since = self.active_since.take()?;
        let attempts = std::mem::replace(&mut self.attempts, 0);
        let suppressed = std::mem::replace(&mut self.suppressed_episode, 0);
        self.last_warn = None;
        self.suppressed_since_warn = 0;
        Some(RecoveryNotice {
            attempts,
            elapsed_ms: saturating_ms(now.saturating_duration_since(active_since)),
            suppressed,
        })
    }
}

fn saturating_ms(duration: Duration) -> u64 {
    duration.as_millis().min(u128::from(u64::MAX)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_caps_and_resets() {
        let mut backoff = Backoff::new(Duration::from_millis(25), Duration::from_millis(200));
        assert_eq!(backoff.next_delay(), Duration::from_millis(25));
        assert_eq!(backoff.next_delay(), Duration::from_millis(50));
        assert_eq!(backoff.next_delay(), Duration::from_millis(100));
        assert_eq!(backoff.next_delay(), Duration::from_millis(200));
        assert_eq!(backoff.next_delay(), Duration::from_millis(200));
        assert!(backoff.is_backed_off());
        backoff.reset();
        assert_eq!(backoff.next_delay(), Duration::from_millis(25));
    }

    #[test]
    fn backoff_clamps_zero_initial_and_inverted_max() {
        let mut backoff = Backoff::new(Duration::ZERO, Duration::ZERO);
        assert_eq!(backoff.initial(), Duration::from_millis(1));
        assert_eq!(backoff.max(), Duration::from_millis(1));
        assert_eq!(backoff.next_delay(), Duration::from_millis(1));
        assert_eq!(backoff.next_delay(), Duration::from_millis(1));
    }

    #[test]
    fn failure_log_emits_first_warns_on_interval_and_reports_suppressed() {
        let start = Instant::now();
        let mut log = FailureLog::new(Duration::from_secs(30));
        let first = log.fail_at(start).expect("first failure emits");
        assert_eq!(first.attempts, 1);
        assert_eq!(first.suppressed, 0);
        assert!(log.is_failing());

        for _ in 0..4 {
            assert!(log.fail_at(start + Duration::from_secs(5)).is_none());
        }
        assert_eq!(log.attempts(), 5);
        assert_eq!(log.suppressed_total(), 4);

        let next = log
            .fail_at(start + Duration::from_secs(30))
            .expect("interval emits");
        assert_eq!(next.attempts, 6);
        assert_eq!(next.elapsed_ms, 30_000);
        assert_eq!(next.suppressed, 4);

        assert!(log.fail_at(start + Duration::from_secs(31)).is_none());
        let recovered = log
            .succeed_at(start + Duration::from_secs(40))
            .expect("active failure recovers");
        assert_eq!(recovered.attempts, 7);
        assert_eq!(recovered.suppressed, 5);
        assert_eq!(recovered.elapsed_ms, 40_000);
        assert!(!log.is_failing());
        assert!(log.succeed_at(start + Duration::from_secs(41)).is_none());

        // A new episode starts with an immediate warning again.
        let second = log
            .fail_at(start + Duration::from_secs(42))
            .expect("new episode emits");
        assert_eq!(second.attempts, 1);
        assert_eq!(second.suppressed, 0);
    }
}
