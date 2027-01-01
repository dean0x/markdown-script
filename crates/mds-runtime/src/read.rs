//! What a read of a live page gives, [`Reading`] or [`ReadError`], and the read that asks
//! only the program that holds the live folder, as `mds read` does.
//!
//! It only reads. It makes nothing on disk, it starts no program, and it asks the program
//! through [`crate::client`]. No `Debug` shows the text of a page or an answer.

use std::ffi::OsString;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::answers::parts_of;
use crate::client::{self, AskError, AskLimits, Kind, ShownPage, PROGRAM};
use crate::folder::TEMPLATES;
use crate::notice::utc;
use crate::page::State;
use crate::question::Question;
use crate::refresh::{Clock, SystemClock};
use crate::state::{LiveFolder, StateError, StateFolder};

/// The longest wait for the first text of a page.
pub const FIRST_READ: Duration = Duration::from_secs(30);
/// The pause before the next request, when a request ended with no text.
const PAUSE: Duration = Duration::from_millis(100);
/// The most folders above a path that are looked at.
pub(crate) const MAX_FOLDERS_ABOVE: usize = 512;

/// The limits of one read. [`Default`] gives the numbers of the program.
#[derive(Clone, Copy, Debug)]
pub struct ReadLimits {
    pub first_text: Duration,
    pub ask: AskLimits,
}

impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            first_text: FIRST_READ,
            ask: AskLimits::default(),
        }
    }
}

/// How current the text of a page is.
///
/// ```no_run
/// use mds_runtime::Freshness;
///
/// # fn main() -> Result<(), mds_runtime::ReadError> {
/// let reading = mds_runtime::read("notes/deploy.md", &[])?;
/// if reading.state == Freshness::Old {
///     println!("the page shows values from before");
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Freshness {
    Now,
    /// The page shows values from before, and its text says so.
    Old,
}

/// The text of a page that can be used.
///
/// ```no_run
/// # fn main() -> Result<(), mds_runtime::ReadError> {
/// let reading = mds_runtime::read("notes/deploy.md", &[])?;
/// println!("{}", reading.text);
/// # Ok(())
/// # }
/// ```
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Reading {
    pub text: String,
    pub state: Freshness,
    /// Until when the text is good, as `2026-12-28T12:05:00Z`.
    pub end: Option<String>,
    pub version: String,
}

impl fmt::Debug for Reading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reading")
            .field("state", &self.state)
            .field("end", &self.end)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// Why a read gives no text to use. `text` is the short text of the page that says why,
/// and `version` is that of the state that the page shows: give it to
/// [`Engine::wait`](crate::Engine::wait) as `seen` to wait for the next one.
///
/// ```no_run
/// use mds_runtime::ReadError;
///
/// match mds_runtime::read("notes/deploy.md", &[]) {
///     Ok(reading) => println!("{}", reading.text),
///     Err(ReadError::NeedsYes { .. }) => println!("a person must give a yes"),
///     Err(error) => println!("{error}"),
/// }
/// ```
#[non_exhaustive]
pub enum ReadError {
    /// The page has no answer now, or its first text did not come in time.
    NoAnswer {
        text: Option<String>,
        version: Option<String>,
    },
    /// The owner of the computer gave no yes for what the page sends.
    NeedsYes { text: String, version: String },
    /// The run of the folder has a list of addresses, and it does not permit the page.
    NeedsStart {
        /// Why, with the addresses that a new start must name.
        why: Option<String>,
        text: String,
        version: String,
    },
    /// The yes covers the page, and a secret that it sends is not set for the origin of
    /// its request. Only a person can set it.
    NeedsSecret {
        /// The command that the person runs.
        why: Option<String>,
        text: String,
        version: String,
    },
    /// A question of the page has no answer, or a wrong one.
    NeedsValue {
        /// The first heading of the template, as its source has it, else the name of the
        /// page.
        title: String,
        /// Each question of the page.
        questions: Vec<Question>,
        /// Which answer is missing, wrong or not known.
        why: Option<String>,
        /// The page of the list, when the page that was read is an answer that left it:
        /// the question is answered there.
        list: Option<String>,
        text: String,
        version: String,
    },
    /// The template has an error.
    Template {
        /// The error, as the status gives it.
        why: Option<String>,
        text: String,
        version: String,
    },
    /// The folder has no page of this name.
    NoSuchPage,
    /// The path is in no live folder.
    NotInLiveFolder,
    /// No program runs for the folder, or it stops now.
    NoProgram {
        text: Option<String>,
        version: Option<String>,
    },
    /// A program holds the folder, and it gives no answer that can be used.
    Silent {
        why: &'static str,
        /// The version of the program, when it is known.
        program: Option<String>,
    },
    /// More than 8 answers, a name of none or a name two times.
    BadAnswers,
    /// The request with these answers is larger than the program takes.
    AnswersTooLarge,
    /// The program has no place for one more reader that waits.
    TooManyReaders,
    /// The folder or its state can not be used; the text says why.
    State(String),
    /// The engine is closed.
    Closed,
    /// The process is a fork of the one that opened the engine, and the threads of the
    /// engine are not in it.
    Forked,
}

impl ReadError {
    /// The code of the error, which each binding gives too: `mds::needs_value`, for
    /// example. The specification lists the codes under "Error Codes".
    ///
    /// ```
    /// use mds_runtime::ReadError;
    ///
    /// assert_eq!(ReadError::NoSuchPage.code(), "mds::no_such_page");
    /// ```
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoAnswer { .. } | Self::NoProgram { .. } => "mds::no_answer",
            Self::NeedsYes { .. } | Self::NeedsStart { .. } | Self::NeedsSecret { .. } => {
                "mds::needs_yes"
            }
            Self::NeedsValue { .. } => "mds::needs_value",
            Self::Template { .. } => "mds::live_template",
            Self::NoSuchPage => "mds::no_such_page",
            Self::NotInLiveFolder => "mds::not_live_folder",
            Self::Silent { program, .. } => match program {
                Some(other) if other != PROGRAM => "mds::program_version",
                _ => "mds::program_silent",
            },
            Self::BadAnswers => "mds::invalid_options",
            Self::AnswersTooLarge => "mds::resource_limit",
            Self::TooManyReaders => "mds::too_many_readers",
            Self::State(_) => "mds::live_state",
            Self::Closed => "mds::engine_closed",
            Self::Forked => "mds::engine_forked",
        }
    }

    /// The version of the state that the page shows, when the error is one of a state.
    #[must_use]
    pub fn version(&self) -> Option<&str> {
        match self {
            Self::NoAnswer { version, .. } | Self::NoProgram { version, .. } => version.as_deref(),
            Self::NeedsYes { version, .. }
            | Self::NeedsStart { version, .. }
            | Self::NeedsSecret { version, .. }
            | Self::NeedsValue { version, .. }
            | Self::Template { version, .. } => Some(version),
            _ => None,
        }
    }

    /// The short text of the page that says why.
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::NoAnswer { text, .. } | Self::NoProgram { text, .. } => text.as_deref(),
            Self::NeedsYes { text, .. }
            | Self::NeedsStart { text, .. }
            | Self::NeedsSecret { text, .. }
            | Self::NeedsValue { text, .. }
            | Self::Template { text, .. } => Some(text),
            _ => None,
        }
    }
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoAnswer { .. } => f.write_str("the page has no answer now"),
            Self::NeedsYes { .. } => f.write_str("the page needs a yes"),
            Self::NeedsStart { .. } => f.write_str("the page needs a new start of its folder"),
            Self::NeedsSecret { .. } => f.write_str("the page needs a secret"),
            Self::NeedsValue { questions, why, .. } => {
                let names = questions.iter().map(|question| question.name.as_str());
                let names = names.collect::<Vec<_>>().join(", ");
                write!(f, "the page needs a value for: {names}")?;
                why.as_ref().map_or(Ok(()), |why| write!(f, " ({why})"))
            }
            Self::Template { .. } => f.write_str("the template of the page has an error"),
            Self::NoSuchPage => AskError::NoSuchPage.fmt(f),
            Self::NotInLiveFolder => f.write_str("the path is not in a live folder"),
            Self::NoProgram { .. } => AskError::NoProgram.fmt(f),
            Self::Silent { why, program } => {
                AskError::NoAnswer { why, program: None }.fmt(f)?;
                match program {
                    Some(other) if other != PROGRAM => write!(
                        f,
                        " (the program has version {other}, and this library has version \
                         {PROGRAM})"
                    ),
                    _ => Ok(()),
                }
            }
            Self::BadAnswers => AskError::BadAnswers.fmt(f),
            Self::AnswersTooLarge => AskError::AnswersTooLarge.fmt(f),
            Self::TooManyReaders => AskError::TooManyReaders.fmt(f),
            Self::State(why) => f.write_str(why),
            Self::Closed => f.write_str("the engine is closed"),
            Self::Forked => f.write_str(
                "this process is a fork of the one that opened the engine: open an engine in \
                 this process",
            ),
        }
    }
}

impl fmt::Debug for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ReadError::")?;
        let kind = match self {
            Self::NoAnswer { .. } => "NoAnswer",
            Self::NeedsYes { .. } => "NeedsYes",
            Self::NeedsStart { .. } => "NeedsStart",
            Self::NeedsSecret { .. } => "NeedsSecret",
            Self::NeedsValue { .. } => "NeedsValue",
            Self::Template { .. } => "Template",
            Self::NoSuchPage => "NoSuchPage",
            Self::NotInLiveFolder => "NotInLiveFolder",
            Self::NoProgram { .. } => "NoProgram",
            Self::Silent { .. } => "Silent",
            Self::BadAnswers => "BadAnswers",
            Self::AnswersTooLarge => "AnswersTooLarge",
            Self::TooManyReaders => "TooManyReaders",
            Self::State(_) => "State",
            Self::Closed => "Closed",
            Self::Forked => "Forked",
        };
        write!(f, "{kind}({self})")
    }
}

impl std::error::Error for ReadError {}

impl From<AskError> for ReadError {
    fn from(error: AskError) -> Self {
        match error {
            AskError::NoProgram => Self::NoProgram {
                text: None,
                version: None,
            },
            AskError::NoAnswer { why, program } => Self::Silent { why, program },
            AskError::NoSuchPage => Self::NoSuchPage,
            AskError::TooManyReaders => Self::TooManyReaders,
            AskError::BadAnswers => Self::BadAnswers,
            AskError::AnswersTooLarge => Self::AnswersTooLarge,
            AskError::State(error) => Self::State(error.to_string()),
        }
    }
}

/// The page of `path` from the program that holds its live folder, with `answers`, each
/// the name of a question and its value. `path` is a template
/// (`<live folder>/_templates/ops/deploy.mds`) or a page file
/// (`<live folder>/ops/deploy.md`), which can be missing: both give the page `ops/deploy`.
///
/// # Errors
///
/// [`ReadError`]; [`ReadError::NoProgram`] when no program holds the folder.
pub fn read_program(path: &Path, answers: &[(&str, &str)]) -> Result<Reading, ReadError> {
    let var = |name: &str| std::env::var_os(name);
    let limits = ReadLimits::default();
    read_from(var, &SystemClock, path, answers, &limits)
}

/// [`read_program`] with the variables of `var`, which give the state folder, the clock of
/// the reader and `limits`.
///
/// # Errors
///
/// [`ReadError`].
pub fn read_from(
    var: impl FnMut(&str) -> Option<OsString>,
    clock: &dyn Clock,
    path: &Path,
    answers: &[(&str, &str)],
    limits: &ReadLimits,
) -> Result<Reading, ReadError> {
    let path = std::path::absolute(path).map_err(|_| ReadError::NotInLiveFolder)?;
    let state = StateFolder::look(var)
        .map_err(|error| state_error(&error))?
        .ok_or(ReadError::NotInLiveFolder)?;
    let (folder, below) = live_folder(&state, &path)?;
    let name = page_name(&below).ok_or(ReadError::NoSuchPage)?;
    let (shown, why) = first_text(&folder, &name, answers, limits)?;
    reading(&name, shown, why, clock.wall())
}

/// One request for the page `name` of `folder`, for a program that serves readers: at
/// most `wait` for the first text, or for a version other than `seen`. `name` is the page
/// as its folder names it, such as `ops/deploy`. `None` when the page has no text yet.
///
/// # Errors
///
/// [`ReadError`].
#[doc(hidden)]
pub fn ask_reading(
    folder: &LiveFolder,
    name: &str,
    answers: &[(&str, &str)],
    seen: Option<&str>,
    wait: Duration,
) -> Result<Option<Reading>, ReadError> {
    let limits = AskLimits {
        read: client::SLICE_ANSWER,
        ..AskLimits::default()
    };
    let answer = client::ask_page(folder, name, answers, seen, Some(wait), &limits)?;
    let now = SystemClock.wall();
    let shown = answer.shown;
    shown
        .map(|shown| reading(name, shown, answer.error, now))
        .transpose()
}

/// The recorded live folder that holds `path`, for a message about a read that failed.
/// `var` gives the state folder. Nothing is made.
#[must_use]
pub fn holding_folder(
    var: impl FnMut(&str) -> Option<OsString>,
    path: &Path,
) -> Option<LiveFolder> {
    let path = std::path::absolute(path).ok()?;
    let state = StateFolder::look(var).ok()??;
    let (folder, _) = live_folder(&state, &path).ok()?;
    Some(folder)
}

/// The live folder that holds `path`, and `path` below it: the nearest recorded folder
/// that a program holds, else the nearest recorded one. A link to a folder is the folder;
/// below it, `path` is taken as written, as the folder follows no link.
pub(crate) fn live_folder(
    state: &StateFolder,
    path: &Path,
) -> Result<(LiveFolder, PathBuf), ReadError> {
    let mut idle = None;
    for above in path.ancestors().skip(1).take(MAX_FOLDERS_ABOVE) {
        let recorded = state.recorded(above).map_err(|error| state_error(&error))?;
        let Some(folder) = recorded else {
            continue;
        };
        let Ok(below) = path.strip_prefix(above) else {
            continue;
        };
        let owner = folder.owner_now().map_err(|error| state_error(&error))?;
        if owner.is_some() {
            return Ok((folder, below.to_owned()));
        }
        idle.get_or_insert((folder, below.to_owned()));
    }
    idle.ok_or(ReadError::NotInLiveFolder)
}

/// The state folder or a live folder that can not be used.
pub(crate) fn state_error(error: &StateError) -> ReadError {
    ReadError::State(error.to_string())
}

/// The name of the page whose template or page file is at `below` of its live folder.
pub(crate) fn page_name(below: &Path) -> Option<String> {
    let mut parts = below
        .components()
        .map(|part| match part {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let extension = if parts.first() == Some(&TEMPLATES) {
        parts.remove(0);
        ".mds"
    } else {
        ".md"
    };
    let file = parts.pop()?.strip_suffix(extension)?;
    parts.push(file);
    (!file.is_empty()).then(|| parts.join("/"))
}

/// The first text of the page `name` and why it is not current, in requests of the client,
/// at most [`ReadLimits::first_text`] after the first one.
fn first_text(
    folder: &LiveFolder,
    name: &str,
    answers: &[(&str, &str)],
    limits: &ReadLimits,
) -> Result<(ShownPage, Option<String>), ReadError> {
    let end = Instant::now() + limits.first_text;
    let mut left = limits.first_text;
    // Each pass takes a pause at least, so the time ends the loop.
    loop {
        let answer = client::ask_page(folder, name, answers, None, Some(left), &limits.ask)?;
        if let Some(shown) = answer.shown {
            return Ok((shown, answer.error));
        }
        thread::sleep(PAUSE.min(end.saturating_duration_since(Instant::now())));
        left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ReadError::NoAnswer {
                text: None,
                version: None,
            });
        }
    }
}

/// What the text of the page `name` is to a reader at `now`; `why` says why it is not
/// current.
pub(crate) fn reading(
    name: &str,
    shown: ShownPage,
    why: Option<String>,
    now: SystemTime,
) -> Result<Reading, ReadError> {
    let state = match shown.state {
        Kind::Now if shown.end.as_deref().is_some_and(|end| is_over(end, now)) => {
            // Its text says that it is good, so no byte of it is given.
            return Err(ReadError::NoAnswer {
                text: None,
                version: Some(State::ended_version()),
            });
        }
        Kind::Now => Freshness::Now,
        Kind::Old => Freshness::Old,
        kind => return Err(no_text(kind, name, shown, why)),
    };
    Ok(Reading {
        text: shown.text,
        state,
        end: shown.end,
        version: shown.version,
    })
}

/// The error of a page of the kind `kind`, which gives no answer.
fn no_text(kind: Kind, name: &str, shown: ShownPage, why: Option<String>) -> ReadError {
    let (text, version) = (shown.text, shown.version);
    let (title, questions) = (shown.title, shown.questions);
    match kind {
        Kind::NeedsYes => ReadError::NeedsYes { text, version },
        Kind::NeedsStart => ReadError::NeedsStart { why, text, version },
        Kind::NeedsSecret => ReadError::NeedsSecret { why, text, version },
        Kind::NeedsValue => ReadError::NeedsValue {
            title: title.unwrap_or_else(|| name.to_owned()),
            questions,
            why,
            list: None,
            text,
            version,
        },
        // Its name left its list: another value of the question is needed.
        Kind::Left => {
            let parts = name
                .rsplit_once('/')
                .and_then(|(list, _)| Some((list, parts_of(list, name)?.0)));
            let list = parts.map(|(list, _)| list.to_owned());
            let questions = match parts {
                Some((_, question)) if questions.is_empty() => vec![Question::name_only(question)],
                _ => questions,
            };
            ReadError::NeedsValue {
                title: title
                    .or_else(|| list.clone())
                    .unwrap_or_else(|| name.to_owned()),
                questions,
                why: None,
                list,
                text,
                version,
            }
        }
        Kind::Error => ReadError::Template { why, text, version },
        Kind::Stopped => ReadError::NoProgram {
            text: Some(text),
            version: Some(version),
        },
        Kind::Now | Kind::Old | Kind::NoAnswer => ReadError::NoAnswer {
            text: Some(text),
            version: Some(version),
        },
    }
}

/// Whether the end `end` is over at `now`. Both have the form of [`utc`], in which a later
/// time is longer or sorts after.
fn is_over(end: &str, now: SystemTime) -> bool {
    let now = utc(now);
    (now.len(), now.as_str()) >= (end.len(), end)
}
