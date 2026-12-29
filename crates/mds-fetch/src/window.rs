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
        let age = |at: Instant| now.saturating_duration_since(at);
        // Each group leaves one time.
        while let Some(&(at, taken)) = log.groups.front() {
            if age(at) < self.period {
                break;
            }
            log.groups.pop_front();
            log.total = log.total.saturating_sub(taken);
        }
        if count == 0 {
            return Ok(());
        }
        // The most requests that can stay in the window beside this count. A window with
        // no period would forget each request at once, so it has no room.
        let Some(room) = self
            .limit
            .checked_sub(count)
            .filter(|_| !self.period.is_zero())
        else {
            return Err(ReserveRefused { free_in: None });
        };
        if log.total <= room {
            log.groups.push_back((now, count));
            log.total += count;
            return Ok(());
        }
        // The wait for the last of the oldest groups that must leave.
        let mut left = log.total;
        let free_in = log.groups.iter().find_map(|&(at, taken)| {
            left = left.saturating_sub(taken);
            (left <= room).then(|| self.period.saturating_sub(age(at)))
        });
        Err(ReserveRefused { free_in })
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
