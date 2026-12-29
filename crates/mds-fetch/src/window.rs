//! The request window of a driver that runs for a long time.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

/// The refusal of [`Driver::try_reserve`](crate::Driver::try_reserve): nothing was
/// counted.
///
/// This type is `#[non_exhaustive]`: obtain values from the driver.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReserveRefused {
    pub(crate) free_in: Option<Duration>,
}

impl ReserveRefused {
    /// The time until the window has room for the refused count, if no other request is
    /// counted before. `None` when no wait helps: a driver with no window, a count above
    /// the limit of the window, or a window with no period.
    #[must_use]
    pub fn free_in(&self) -> Option<Duration> {
        self.free_in
    }
}

/// At most `limit` requests in each `period`. Its `Debug` shows the counts only.
pub(crate) struct Window {
    limit: usize,
    period: Duration,
    log: Mutex<Log>,
}

/// The counted groups that are still in the window, oldest first, and their sum. Each
/// group has at least one request and the sum is at most the limit, so the limit bounds
/// the length.
#[derive(Default)]
struct Log {
    groups: VecDeque<(Instant, usize)>,
    total: usize,
}

impl Window {
    pub(crate) fn new(limit: usize, period: Duration) -> Self {
        Self {
            limit,
            period,
            log: Mutex::new(Log::default()),
        }
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    pub(crate) fn period(&self) -> Duration {
        self.period
    }

    /// Count `count` requests at the time of `clock`, or nothing.
    pub(crate) fn take(
        &self,
        count: usize,
        clock: &dyn Fn() -> Instant,
    ) -> Result<(), ReserveRefused> {
        // Only the clock of a host can panic with the lock held, and it runs before any
        // change to the log.
        let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        let now = clock();
        self.expire(&mut log, now);
        if count == 0 {
            return Ok(());
        }
        if count <= self.room_of(&log) {
            log.groups.push_back((now, count));
            log.total += count;
            return Ok(());
        }
        Err(ReserveRefused {
            free_in: self.free_in(&log, now, count),
        })
    }

    /// The requests that can be counted at the time of `clock`; with none, the refusal
    /// of one.
    pub(crate) fn room(&self, clock: &dyn Fn() -> Instant) -> Result<usize, ReserveRefused> {
        let mut log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        let now = clock();
        self.expire(&mut log, now);
        match self.room_of(&log) {
            0 => Err(ReserveRefused {
                free_in: self.free_in(&log, now, 1),
            }),
            room => Ok(room),
        }
    }

    /// Drop the groups that left the window. Each group leaves one time.
    fn expire(&self, log: &mut Log, now: Instant) {
        while let Some(&(at, taken)) = log.groups.front() {
            if now.saturating_duration_since(at) < self.period {
                break;
            }
            log.groups.pop_front();
            log.total = log.total.saturating_sub(taken);
        }
    }

    /// A window with no period would forget each request at once, so it has no room.
    fn room_of(&self, log: &Log) -> usize {
        if self.period.is_zero() {
            0
        } else {
            self.limit.saturating_sub(log.total)
        }
    }

    /// The wait for the last of the oldest groups that must leave before `count` fits.
    fn free_in(&self, log: &Log, now: Instant, count: usize) -> Option<Duration> {
        // The most requests that can stay in the window beside this count.
        let beside = self
            .limit
            .checked_sub(count)
            .filter(|_| !self.period.is_zero())?;
        let mut left = log.total;
        log.groups.iter().find_map(|&(at, taken)| {
            left = left.saturating_sub(taken);
            (left <= beside).then(|| {
                self.period
                    .saturating_sub(now.saturating_duration_since(at))
            })
        })
    }
}

impl fmt::Debug for Window {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let log = self.log.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("Window")
            .field("limit", &self.limit)
            .field("period", &self.period)
            .field("requests", &log.total)
            .field("groups", &log.groups.len())
            .finish()
    }
}
