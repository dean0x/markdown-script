use std::fmt;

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
