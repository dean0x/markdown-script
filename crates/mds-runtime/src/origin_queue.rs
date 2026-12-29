//! One queue for each origin of a live folder: one request at a time for each origin, at
//! most [`ORIGINS_AT_ONCE`] origins at a time, and the wait of an origin that asks for it
//! or that fails.
//!
//! The queue holds jobs and times and sends nothing: each time is a parameter. A source
//! that hangs holds its own origin only.
//!
//! `Retry-After` is text of a server. A form that is not one of the two of this module
//! counts as none, and at most [`LONGEST_RETRY_AFTER`] counts.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mds::{Date, Origin};

/// The most origins that send at one time.
pub const ORIGINS_AT_ONCE: usize = 4;
/// The wait after the first fault with no `Retry-After`.
pub const FIRST_WAIT: Duration = Duration::from_secs(5);
/// The longest wait after faults with no `Retry-After`.
pub const LONGEST_WAIT: Duration = Duration::from_secs(15 * 60);
/// The longest time of a `Retry-After` that counts.
pub const LONGEST_RETRY_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// The wait after `faults` faults in a row: [`FIRST_WAIT`], then twice as long each time,
/// at most [`LONGEST_WAIT`].
#[must_use]
pub fn backoff(faults: u32) -> Duration {
    let Some(doublings) = faults.checked_sub(1) else {
        return Duration::ZERO;
    };
    // The longest wait is 180 times the first one, so eight doublings reach it.
    (FIRST_WAIT * (1 << doublings.min(8))).min(LONGEST_WAIT)
}

/// The time that the one `retry-after` header of `headers` asks for at `now`: a count of
/// seconds, or a date of the form `Sun, 06 Nov 1994 08:49:37 GMT`.
#[must_use]
pub fn retry_after(headers: &[(String, Vec<u8>)], now: SystemTime) -> Option<Duration> {
    let mut values = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("retry-after"));
    let (Some((_, value)), None) = (values.next(), values.next()) else {
        return None;
    };
    let text = std::str::from_utf8(value).ok()?.trim_ascii();
    let wait = if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) {
        // Only a count past the largest number fails here.
        Duration::from_secs(text.parse().unwrap_or(u64::MAX))
    } else {
        http_date(text)?.duration_since(now).unwrap_or_default()
    };
    Some(wait.min(LONGEST_RETRY_AFTER))
}

/// The moment of an HTTP date in its one current form (RFC 9110, `IMF-fixdate`), from the
/// year 1970.
fn http_date(text: &str) -> Option<SystemTime> {
    const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let mut parts = text.split(' ');
    let weekday = parts.next()?.strip_suffix(',')?;
    let (day, month, year) = (parts.next()?, parts.next()?, parts.next()?);
    let (clock, zone) = (parts.next()?, parts.next()?);
    if parts.next().is_some() || zone != "GMT" || !DAYS.contains(&weekday) {
        return None;
    }
    let month = (1..).zip(MONTHS).find(|(_, name)| *name == month)?.0;
    // The core knows the days of each month.
    let year: u64 = number(year, 4)?;
    let day = number(day, 2)?;
    Date::parse(&format!("{year:04}-{month:02}-{day:02}"))?;
    let mut fields = clock.split(':');
    let hour = number(fields.next()?, 2).filter(|&hour| hour < 24)?;
    let minute = number(fields.next()?, 2).filter(|&minute| minute < 60)?;
    let second = number(fields.next()?, 2).filter(|&second| second <= 60)?;
    if fields.next().is_some() || year < 1970 {
        return None;
    }
    let seconds = days_since_1970(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second;
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// The number of exactly `digits` digits.
fn number(text: &str, digits: usize) -> Option<u64> {
    let valid = text.len() == digits && text.bytes().all(|byte| byte.is_ascii_digit());
    valid.then(|| text.parse().ok()).flatten()
}

/// The days from 1970-01-01 to a valid date of the year 1970 or later.
fn days_since_1970(year: u64, month: u64, day: u64) -> u64 {
    // A year that starts in March has its leap day at its end.
    let year = if month <= 2 { year - 1 } else { year };
    let (era, of_era) = (year / 400, year % 400);
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    era * 146_097 + day_of_era - 719_468
}

/// What the answer of a request says about its origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    /// A good answer: the origin starts again with no fault.
    Good,
    /// A fault, with the time of `Retry-After` when the server gave one.
    Fault(Option<Duration>),
    /// A good answer that asks for a wait.
    Asked(Duration),
    /// Nothing about the origin: a fault of one value, or no send.
    Neutral,
}

/// A job that [`OriginQueue::next_job`] gives.
#[derive(Debug)]
pub enum Taken<J> {
    /// Send it now. Call [`OriginQueue::job_done`] for its origin after the send.
    Send(Origin, J),
    /// Do not send it: its origin waits for this time.
    Wait(J, Duration),
}

#[derive(Default)]
struct Waiting {
    until: Option<Instant>,
    faults: u32,
}

/// The jobs that wait for their send, and the state of their origins.
pub struct OriginQueue<J> {
    jobs: VecDeque<(Origin, J)>,
    /// The origins that send now.
    sending: Vec<Origin>,
    origins: HashMap<Origin, Waiting>,
}

impl<J> Default for OriginQueue<J> {
    fn default() -> Self {
        Self {
            jobs: VecDeque::new(),
            sending: Vec::new(),
            origins: HashMap::new(),
        }
    }
}

impl<J> fmt::Debug for OriginQueue<J> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OriginQueue")
            .field("queued", &self.jobs.len())
            .field("sending", &self.sending.len())
            .finish_non_exhaustive()
    }
}

impl<J> OriginQueue<J> {
    /// Add a job of `origin`. The caller bounds the number of jobs.
    pub fn push(&mut self, origin: Origin, job: J) {
        self.jobs.push_back((origin, job));
    }

    /// The oldest job that can leave the queue at `now`, if any.
    pub fn next_job(&mut self, now: Instant) -> Option<Taken<J>> {
        let room = self.sending.len() < ORIGINS_AT_ONCE;
        let (place, wait) = self
            .jobs
            .iter()
            .enumerate()
            .filter(|(_, (origin, _))| !self.sending.contains(origin))
            .map(|(place, (origin, _))| (place, self.wait(origin, now)))
            .find(|(_, wait)| wait.is_some() || room)?;
        let (origin, job) = self.jobs.remove(place)?;
        Some(match wait {
            Some(free_in) => Taken::Wait(job, free_in),
            None => {
                self.sending.push(origin.clone());
                Taken::Send(origin, job)
            }
        })
    }

    /// The send of `origin` ended at `now` with `health`.
    pub fn job_done(&mut self, origin: &Origin, health: Health, now: Instant) {
        self.sending.retain(|sending| sending != origin);
        let wait = match health {
            Health::Good => {
                self.origins.remove(origin);
                return;
            }
            Health::Neutral => return,
            Health::Asked(time) | Health::Fault(Some(time)) => time,
            Health::Fault(None) => {
                let state = self.origins.entry(origin.clone()).or_default();
                state.faults = state.faults.saturating_add(1);
                backoff(state.faults)
            }
        };
        let state = self.origins.entry(origin.clone()).or_default();
        state.until = now.checked_add(wait).max(state.until);
    }

    /// How long `origin` still waits at `now`.
    #[must_use]
    pub fn wait(&self, origin: &Origin, now: Instant) -> Option<Duration> {
        let left = self
            .origins
            .get(origin)?
            .until?
            .checked_duration_since(now)?;
        (!left.is_zero()).then_some(left)
    }

    /// Take each job that is not sent.
    pub fn drain(&mut self) -> Vec<J> {
        self.jobs.drain(..).map(|(_, job)| job).collect()
    }

    /// The jobs that are not sent.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.jobs.len()
    }
}
