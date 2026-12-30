//! What a live page is at a given time: its state, its end time, the day of its last good
//! check and its version.
//!
//! Each function is pure: it gets the result of a compile, the values that the compile
//! used and the time. A state holds only what its page shows: a page with no answer holds
//! no text of the old page, only a page that decides has an end time, and only another
//! page has a day.
//!
//! When a page is not sure, it takes the side that a reader can not act on by mistake.

use std::borrow::Cow;
use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mds::{CompiledOutput, Date, MdsError, OnFault, Origin};

use crate::refresh::{Fault, ValueError};
use crate::secrets::Needed;
use crate::text::safe_inline;

/// How long a page that decides is good after the last read of the local files, when
/// they end it ([`local_files_end`]).
const LOCAL_LIFETIME: Duration = Duration::from_secs(10 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// The new days of the pages are spread over this time after midnight.
const DAY_SPREAD_SECONDS: u64 = 60 * 60;
/// The code of a page whose compile panicked.
const PANIC_CODE: &str = "mds::internal";
/// The code of a page whose compile ended the program.
pub(crate) const CRASH_CODE: &str = "mds::live_crash";

/// Whether the last read of the local files ends a page that decides: it read one besides
/// its template, or it has no value and no `today` to end it. Else a long `cache` would
/// keep an old local answer good.
pub(crate) fn local_files_end(read_local: bool, has_values: bool, read_today: bool) -> bool {
    read_local || !has_values && !read_today
}

/// The entry of a value and the origin that it is from.
#[derive(Clone, Debug)]
pub struct Source {
    pub name: String,
    pub origin: Origin,
}

impl Source {
    /// The source as a notice names it, for example `gate (ops.example.com)`: the name
    /// and the origin with no scheme, as one safe line.
    fn label(&self) -> String {
        let origin = self.origin.to_string();
        let host = origin
            .split_once("://")
            .map_or(origin.as_str(), |(_, host)| host);
        safe_label(&format!("{} ({host})", self.name))
    }
}

/// `text` from outside as one line with no Markdown mark and no control character.
pub(crate) fn safe_label(text: &str) -> String {
    mds::safe_line(text).map_or_else(|_| "a value".to_owned(), safe_inline)
}

/// A value that a page used.
#[derive(Clone, Debug)]
pub struct PageValue {
    pub source: Source,
    pub held: Held,
}

/// What the store has for a value.
#[derive(Clone, Debug)]
pub enum Held {
    /// A good answer, with the fields of [`crate::refresh::Given`].
    Answer {
        checked: SystemTime,
        /// `None`: `cache: forever`.
        lifetime: Option<Duration>,
        end: Option<SystemTime>,
        past_end: bool,
        fault: Option<Fault>,
    },
    /// The value was never there.
    Missing {
        error: ValueError,
        /// When it was first not there.
        since: SystemTime,
    },
}

/// One compile of one page and the values that it used.
pub struct Compiled<'a> {
    pub output: &'a CompiledOutput,
    /// [`mds::CompileResult::decides`].
    pub decides: bool,
    /// [`mds::CompileResult::read_today`].
    pub read_today: bool,
    /// The `today` of the compile.
    pub day: Date,
    /// From [`mds::inspect_runtime_header`].
    pub on_fault: Option<OnFault>,
    pub has_ask: bool,
    /// The compile read local data.
    pub read_local: bool,
    /// The last read of the local files.
    pub local_read: SystemTime,
    pub values: &'a [PageValue],
    /// The day that the page shows now.
    pub shown_day: Option<Date>,
}

/// Why a compile gives no live page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// An output of messages is no Markdown page.
    Messages,
    /// A value with no end on a page that decides.
    Forever { source: String },
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Messages => f.write_str(
                "A live page can not have an output of messages. Remove the `@message` blocks.",
            ),
            Self::Forever { source } => write!(
                f,
                "A page that decides can not use `cache: forever`: {source}."
            ),
        }
    }
}

impl std::error::Error for Refused {}

/// The text of a compiled page. Its `Debug` shows no text.
#[derive(Clone, PartialEq, Eq)]
pub struct Body(pub(crate) String);

impl Body {
    #[must_use]
    pub fn text(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Body({} bytes)", self.0.len())
    }
}

/// Why a value gives no new answer. The notice has one fixed text for each.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The value is past its end and no send told why: its source hangs.
    NoAnswerInTime,
    /// The page is past the end that its day or its local files give it.
    NotReadAgain,
    /// The source is asked, and the page has no text of before to show meanwhile.
    NotYet,
    Fault(Fault),
    Error(ValueError),
}

/// The fault that a notice names: the one whose end came first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cause {
    source: String,
    reason: Reason,
    since: SystemTime,
    more: usize,
}

impl Cause {
    /// `source` is asked from `since` on, and has no answer yet.
    pub(crate) fn not_yet(source: &Source, since: SystemTime) -> Self {
        Self {
            source: source.label(),
            reason: Reason::NotYet,
            since,
            more: 0,
        }
    }

    /// The source, safe for a line of a page.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    #[must_use]
    pub fn reason(&self) -> &Reason {
        &self.reason
    }

    /// Since when the source gives no answer.
    #[must_use]
    pub fn since(&self) -> SystemTime {
        self.since
    }

    /// The other values with a fault.
    #[must_use]
    pub fn more(&self) -> usize {
        self.more
    }
}

/// A template that has an error. It holds no message: a message can hold a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Broken {
    pub code: String,
    /// The line in the template of the page.
    pub line: Option<usize>,
    pub since: SystemTime,
}

impl Broken {
    /// The code of `error`, and its line if the error is in the template `template`: the
    /// module key of the template of the page.
    #[must_use]
    pub fn error(error: &MdsError, template: &str, since: SystemTime) -> Self {
        let error = error.serialize();
        let own = error.file.as_deref() == Some(template);
        Self {
            code: error.code,
            line: error.span.filter(|_| own).and_then(|span| span.line),
            since,
        }
    }

    /// The compile of the template panicked.
    #[must_use]
    pub fn panicked(since: SystemTime) -> Self {
        Self {
            code: PANIC_CODE.to_owned(),
            line: None,
            since,
        }
    }
}

/// How long a page that is current is good.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Good {
    /// A page that decides: not one moment longer.
    Until(SystemTime),
    /// Another page: the day of its last good check.
    Confirmed(Confirmed),
}

/// The day line of a page that does not decide.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirmed {
    pub day: Date,
    /// The page read `today`, so it is old on the next day.
    pub today: bool,
    /// The longest lifetime of its values that have one.
    pub longest: Option<Duration>,
    /// A value of the page is read one time.
    pub once: bool,
}

/// The old text that a stopped page, or a page that waits for a yes, keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    pub body: Body,
    /// The time of the value of a text that is old, with the fault of an old page. A
    /// text of a page that waited for a yes has no fault.
    pub old: Option<(Option<Cause>, SystemTime)>,
}

/// An answer page whose name is not in its list now. Its `Debug` shows no name: the
/// name is a value.
#[derive(Clone, PartialEq, Eq)]
pub struct Left {
    pub question: String,
    pub choice: String,
    pub since: SystemTime,
}

impl fmt::Debug for Left {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Left")
            .field("question", &self.question)
            .field("since", &self.since)
            .finish_non_exhaustive()
    }
}

/// What a live page says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Now {
        body: Body,
        good: Good,
    },
    /// The text of the last good value, which the page says is old.
    Old {
        body: Body,
        cause: Cause,
        /// The last good check of that value.
        from: SystemTime,
        decides: bool,
    },
    NoAnswer {
        cause: Cause,
    },
    /// The request of the page has no yes. A page that had a good text, and that does
    /// not decide, keeps it with the time of its values.
    NeedsYes {
        kept: Option<Kept>,
    },
    /// The run has a list of addresses, and it does not permit the request of the page:
    /// only a new start of the folder can. The text is kept as for [`State::NeedsYes`].
    NeedsStart {
        kept: Option<Kept>,
    },
    /// The yes covers the page, and a secret that it sends is not set for the origin of
    /// its request. It shows no earlier text.
    NeedsSecret {
        needs: Vec<Needed>,
    },
    Broken(Broken),
    Stopped {
        since: SystemTime,
        kept: Option<Kept>,
    },
    /// A page with two questions or more, or with a free answer: its file holds no
    /// answer.
    NeedsAnswers {
        page: String,
        questions: Vec<String>,
        /// The lines of the answer pages that the page had before.
        more: Body,
    },
    Left(Left),
}

impl State {
    /// The version of the page: its kind of state and its text. A new end time, day or
    /// notice keeps it.
    #[must_use]
    pub fn version(&self) -> String {
        fn text(body: &Body) -> Cow<'_, [u8]> {
            Cow::Borrowed(body.text().as_bytes())
        }
        fn kept_text(kept: &Option<Kept>) -> Cow<'_, [u8]> {
            kept.as_ref()
                .map_or_else(Cow::default, |kept| text(&kept.body))
        }
        let (kind, content) = match self {
            Self::Now { body, .. } => (1, text(body)),
            Self::Old { body, .. } => (2, text(body)),
            Self::NoAnswer { .. } => (3, Cow::default()),
            Self::NeedsYes { kept } => (4, kept_text(kept)),
            Self::Broken(_) => (5, Cow::default()),
            Self::Stopped { kept, .. } => (6, kept_text(kept)),
            Self::NeedsAnswers {
                questions, more, ..
            } => (
                7,
                Cow::Owned(format!("{}\0{}", questions.join(","), more.text()).into_bytes()),
            ),
            Self::Left(left) => (
                8,
                Cow::Owned(format!("{}\0{}", left.question, left.choice).into_bytes()),
            ),
            Self::NeedsStart { kept } => (9, kept_text(kept)),
            Self::NeedsSecret { needs } => (10, Cow::Owned(Needed::why_all(needs).into_bytes())),
        };
        mds::sha256_hex(&[b"mds page 1\0", &[kind], &content])
    }

    /// The version of a text whose end is over. It is that of no state and of no text,
    /// so the next good text is a new version, also when it is the same text.
    #[must_use]
    pub(crate) fn ended_version() -> String {
        mds::sha256_hex(&[b"mds page 1\0", &[0]])
    }

    /// The page with `lines` below its text. A page that shows no text stays.
    #[must_use]
    pub(crate) fn with_lines(mut self, lines: &str) -> Self {
        if let Self::Now { body, .. }
        | Self::Old { body, .. }
        | Self::NeedsAnswers { more: body, .. } = &mut self
        {
            if !body.0.is_empty() {
                if !body.0.ends_with('\n') {
                    body.0.push('\n');
                }
                body.0.push('\n');
            }
            body.0.push_str(lines);
        }
        self
    }

    /// The page after the engine stopped at `since`. A page that decides keeps no text.
    #[must_use]
    pub fn stopped(self, since: SystemTime) -> Self {
        let kept = match self {
            Self::Now {
                body,
                good: Good::Confirmed(_),
            } => Some(Kept { body, old: None }),
            Self::Old {
                body,
                cause,
                from,
                decides: false,
            } => Some(Kept {
                body,
                old: Some((Some(cause), from)),
            }),
            Self::NeedsYes { kept } | Self::NeedsStart { kept } => kept,
            stopped @ Self::Stopped { .. } => return stopped,
            _ => None,
        };
        Self::Stopped { since, kept }
    }
}

/// A value of a page that is past its end, or that was never there.
struct Failed {
    cause: Cause,
    /// The last good check; `None` for a value that was never there.
    from: Option<SystemTime>,
}

pub(crate) fn has_ended(end: Option<SystemTime>, past_end: bool, now: SystemTime) -> bool {
    past_end || end.is_some_and(|end| now >= end)
}

impl Compiled<'_> {
    /// What the page says at `now`.
    ///
    /// # Errors
    ///
    /// [`Refused`].
    pub fn state(&self, now: SystemTime) -> Result<State, Refused> {
        let CompiledOutput::Markdown(text) = self.output else {
            return Err(Refused::Messages);
        };
        if self.decides {
            self.refuse_forever()?;
        }

        let mut failed = self.failed(now);
        failed.sort_by(|a, b| {
            (a.cause.since, &a.cause.source).cmp(&(b.cause.since, &b.cause.source))
        });
        let never_there = failed.iter().any(|value| value.from.is_none());
        let more = failed.len().saturating_sub(1);
        let first = failed.into_iter().next().map(|mut first| {
            first.cause.more = more;
            first
        });
        let not_read_again = self.not_read_again(now);
        let body = || Body(text.clone());

        Ok(match first {
            Some(Failed {
                cause,
                from: Some(from),
            }) if not_read_again.is_none() && !never_there && self.keeps_old() => State::Old {
                body: body(),
                cause,
                from,
                decides: self.decides,
            },
            Some(Failed { cause, from }) if never_there || from.is_some() && !self.keeps_old() => {
                State::NoAnswer { cause }
            }
            first => match not_read_again {
                Some(late) => State::NoAnswer {
                    cause: first.map_or(late, |first| first.cause),
                },
                None => State::Now {
                    body: body(),
                    good: self.good(now),
                },
            },
        })
    }

    /// Whether the page may get the day of `now`: it is current, does not decide, has no
    /// value with a fault and has each value inside its lifetime. A page that read
    /// `today` needs a new compile for it.
    #[must_use]
    pub fn may_get_new_day(&self, now: SystemTime) -> bool {
        !self.decides && self.healthy(now) && matches!(self.output, CompiledOutput::Markdown(_))
    }

    /// Each value is there, has no fault and is inside its lifetime.
    fn healthy(&self, now: SystemTime) -> bool {
        self.values.iter().all(|value| match &value.held {
            Held::Answer {
                end,
                past_end,
                fault,
                ..
            } => fault.is_none() && !has_ended(*end, *past_end, now),
            Held::Missing { .. } => false,
        })
    }

    fn refuse_forever(&self) -> Result<(), Refused> {
        let forever = self
            .values
            .iter()
            .find(|value| matches!(value.held, Held::Answer { end: None, .. }));
        match forever {
            Some(value) => Err(Refused::Forever {
                source: value.source.label(),
            }),
            None => Ok(()),
        }
    }

    /// The values that are past their end or were never there. A fault of a value inside
    /// its lifetime is not one.
    fn failed(&self, now: SystemTime) -> Vec<Failed> {
        let failed = |value: &PageValue, reason, since, from| Failed {
            cause: Cause {
                source: value.source.label(),
                reason,
                since,
                more: 0,
            },
            from,
        };
        self.values
            .iter()
            .filter_map(|value| match &value.held {
                Held::Answer {
                    checked,
                    end,
                    past_end,
                    fault,
                    ..
                } => has_ended(*end, *past_end, now).then(|| {
                    let reason = fault.map_or(Reason::NoAnswerInTime, Reason::Fault);
                    // A clock that was set back ends a value before its end.
                    let since = end.map_or(now, |end| end.min(now));
                    failed(value, reason, since, Some(*checked))
                }),
                Held::Missing { error, since } => {
                    let reason = match error {
                        ValueError::Fault { fault, .. } => Reason::Fault(*fault),
                        other => Reason::Error(other.clone()),
                    };
                    Some(failed(value, reason, *since, None))
                }
            })
            .collect()
    }

    /// The rule of a value at its end: the old text, or no answer.
    fn keeps_old(&self) -> bool {
        if self.has_ask {
            return false;
        }
        match self.on_fault {
            None => !self.decides,
            Some(rule) => rule == OnFault::Old,
        }
    }

    /// The end that the day and the local files give a page that decides, with the source
    /// that a notice names.
    fn own_ends(&self) -> impl Iterator<Item = (SystemTime, &'static str)> {
        // A time that can not be is a time that is past.
        let midnight = (self.decides && self.read_today).then(|| {
            let next = self.day.start().and_then(|start| start.checked_add(DAY));
            (next.unwrap_or(UNIX_EPOCH), "today")
        });
        let local_files =
            local_files_end(self.read_local, !self.values.is_empty(), self.read_today);
        let local = (self.decides && local_files).then(|| {
            let end = self.local_read.checked_add(LOCAL_LIFETIME);
            (end.unwrap_or(UNIX_EPOCH), "local files")
        });
        midnight.into_iter().chain(local)
    }

    /// The cause of a page that was not made again before its own end.
    fn not_read_again(&self, now: SystemTime) -> Option<Cause> {
        let (end, source) = self.own_ends().min()?;
        (now >= end).then(|| Cause {
            source: source.to_owned(),
            reason: Reason::NotReadAgain,
            since: end,
            more: 0,
        })
    }

    /// How long the current page is good.
    fn good(&self, now: SystemTime) -> Good {
        if self.decides {
            let values = self.values.iter().filter_map(|value| match value.held {
                Held::Answer { end, .. } => end,
                Held::Missing { .. } => None,
            });
            let end = values.chain(self.own_ends().map(|(end, _)| end)).min();
            return Good::Until(end.unwrap_or(UNIX_EPOCH));
        }
        let lifetimes = self.values.iter().filter_map(|value| match value.held {
            Held::Answer { lifetime, .. } => Some(lifetime),
            Held::Missing { .. } => None,
        });
        Good::Confirmed(Confirmed {
            day: self.confirmed_day(now),
            today: self.read_today,
            longest: lifetimes.clone().flatten().max(),
            once: lifetimes.clone().any(|lifetime| lifetime.is_none()),
        })
    }

    /// The day of the last good check.
    fn confirmed_day(&self, now: SystemTime) -> Date {
        if self.healthy(now) {
            // The text of a page that read `today` is from the day of its compile.
            let today = Date::of_time(now).filter(|_| !self.read_today);
            return today.unwrap_or(self.day);
        }
        // A page with a fault gets no new day.
        self.shown_day.unwrap_or_else(|| {
            let checks = self.values.iter().filter_map(|value| match value.held {
                Held::Answer {
                    checked,
                    fault: Some(_),
                    ..
                } => Date::of_time(checked),
                _ => None,
            });
            checks.fold(self.day, Date::min)
        })
    }
}

/// The moment of `day` at which the page `page` gets that day: in the first hour, and
/// always the same for one name. `None` before 1970.
#[must_use]
pub fn new_day_at(day: Date, page: &str) -> Option<SystemTime> {
    let digest = mds::sha256_hex(&[b"mds day 1\0", page.as_bytes()]);
    let number = digest
        .get(..8)
        .and_then(|hex| u64::from_str_radix(hex, 16).ok())
        .unwrap_or_default();
    day.start()?
        .checked_add(Duration::from_secs(number % DAY_SPREAD_SECONDS))
}
