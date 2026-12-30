use std::fmt;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(not(target_arch = "wasm32"))]
const DAY_SECONDS: u64 = 86_400;

/// One day in the proleptic Gregorian calendar, from year 0001 to 9999.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Date {
    year: u16,
    month: u8,
    day: u8,
}

impl Date {
    pub(crate) const TEXT_LEN: usize = 10;
    #[cfg(not(target_arch = "wasm32"))]
    const EPOCH: Self = Self {
        year: 1970,
        month: 1,
        day: 1,
    };

    /// Parse a day in `YYYY-MM-DD` form. Return `None` for an invalid day.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let [y1, y2, y3, y4, b'-', m1, m2, b'-', d1, d2] = *text.as_bytes() else {
            return None;
        };
        let year = u16::from(pair(y1, y2)?) * 100 + u16::from(pair(y3, y4)?);
        let month = pair(m1, m2)?;
        let day = pair(d1, d2)?;
        if year == 0 || day == 0 || day > month_length(year, month)? {
            return None;
        }
        Some(Self { year, month, day })
    }

    /// The UTC day of `time`; `None` before 1970 or after the year 9999.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[must_use]
    pub fn of_time(time: SystemTime) -> Option<Self> {
        let since = time.duration_since(UNIX_EPOCH).ok()?.as_secs() / DAY_SECONDS;
        let ordinal = i32::try_from(since)
            .ok()?
            .checked_add(Self::EPOCH.ordinal())?;
        let new_year = |year| Self {
            year,
            month: 1,
            day: 1,
        };
        // A year has at most 366 days, so the first guess is never too late.
        let guess = u16::try_from(1970 + since / 366).ok()?.min(9999);
        let year = (guess..=9999)
            .take_while(|&year| new_year(year).ordinal() <= ordinal)
            .last()?;
        let mut rest = ordinal - new_year(year).ordinal();
        for month in 1..=12 {
            let length = month_length(year, month)?;
            if rest < i32::from(length) {
                let day = u8::try_from(rest + 1).ok()?;
                return Some(Self { year, month, day });
            }
            rest -= i32::from(length);
        }
        None
    }

    /// The moment at which the day starts, 00:00:00 UTC; `None` before 1970.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[must_use]
    pub fn start(self) -> Option<SystemTime> {
        let days = u64::try_from(self.ordinal() - Self::EPOCH.ordinal()).ok()?;
        UNIX_EPOCH.checked_add(Duration::from_secs(days.checked_mul(DAY_SECONDS)?))
    }

    /// Count days before this date. The greatest result fits in an `i32`.
    pub(crate) fn ordinal(self) -> i32 {
        const BEFORE_MONTH: [i32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
        let y = i32::from(self.year) - 1;
        365 * y + y / 4 - y / 100
            + y / 400
            + BEFORE_MONTH[usize::from(self.month - 1)]
            + i32::from(self.month > 2 && leap_year(self.year))
            + i32::from(self.day)
            - 1
    }

    /// Validate the timestamp before dropping its time. RFC 3339 permits lowercase
    /// `t` and `z`, and second 60 at the end of a UTC month.
    pub(crate) fn from_text(text: &str) -> Result<Self, &'static str> {
        const FORMAT: &str =
            "date() requires a valid YYYY-MM-DD date or an RFC 3339 timestamp with Z.";
        let (day, tail) = text.split_at_checked(Self::TEXT_LEN).ok_or(FORMAT)?;
        let date = Self::parse(day).ok_or(FORMAT)?;
        if tail.is_empty() {
            return Ok(date);
        }
        let [b'T' | b't', h1, h2, b':', m1, m2, b':', s1, s2, ref rest @ ..] = *tail.as_bytes()
        else {
            return Err(FORMAT);
        };
        let hour = pair(h1, h2).ok_or(FORMAT)?;
        let minute = pair(m1, m2).ok_or(FORMAT)?;
        let second = pair(s1, s2).ok_or(FORMAT)?;
        if hour > 23
            || minute > 59
            || second > 60
            || (second == 60
                && !(hour == 23
                    && minute == 59
                    && month_length(date.year, date.month) == Some(date.day)))
        {
            return Err(FORMAT);
        }
        let zone = if let [b'.', first, digits @ ..] = rest {
            if !first.is_ascii_digit() {
                return Err(FORMAT);
            }
            &digits[digits
                .iter()
                .position(|b| !b.is_ascii_digit())
                .unwrap_or(digits.len())..]
        } else {
            rest
        };
        match *zone {
            [b'Z' | b'z'] => Ok(date),
            [b'+' | b'-', h1, h2, b':', m1, m2]
                if pair(h1, h2).is_some_and(|h| h <= 23)
                    && pair(m1, m2).is_some_and(|m| m <= 59) =>
            {
                Err("date() accepts only Z for the UTC offset. Convert the timestamp to UTC first.")
            }
            _ => Err(FORMAT),
        }
    }
}

fn pair(tens: u8, ones: u8) -> Option<u8> {
    (tens.is_ascii_digit() && ones.is_ascii_digit()).then(|| (tens - b'0') * 10 + ones - b'0')
}

fn leap_year(year: u16) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn month_length(year: u16, month: u8) -> Option<u8> {
    match month {
        2 => Some(28 + u8::from(leap_year(year))),
        4 | 6 | 9 | 11 => Some(30),
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        _ => None,
    }
}

impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::Date;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn day(text: &str) -> Date {
        Date::parse(text).unwrap()
    }

    #[test]
    fn a_moment_has_its_utc_day_and_a_day_has_its_start() {
        for (seconds, text) in [
            (0, "1970-01-01"),
            (951_782_400, "2000-02-29"),
            (951_868_800, "2000-03-01"),
            (1_798_416_000, "2026-12-28"),
            (1_830_297_599, "2027-12-31"),
            (253_402_214_400, "9999-12-31"),
        ] {
            assert_eq!(Date::of_time(at(seconds)), Some(day(text)), "{text}");
            let start = seconds - seconds % 86_400;
            assert_eq!(day(text).start(), Some(at(start)), "{text}");
        }
    }

    #[test]
    fn a_moment_outside_the_calendar_has_no_day() {
        assert_eq!(Date::of_time(UNIX_EPOCH - Duration::from_secs(1)), None);
        assert_eq!(Date::of_time(at(253_402_300_800)), None);
        assert_eq!(day("1969-12-31").start(), None);
    }

    /// Each day of 401 years starts one day after the day before it.
    #[test]
    fn the_days_follow_each_other() {
        let mut before = day("1970-01-01");
        for n in 1..146_462u64 {
            let next = Date::of_time(at(n * 86_400)).unwrap();
            assert!(next > before, "{n}");
            assert_eq!(next.start(), Some(at(n * 86_400)), "{n}");
            assert_eq!(Date::of_time(at(n * 86_400 - 1)), Some(before), "{n}");
            before = next;
        }
    }
}
