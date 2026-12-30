//! A client of the address of a live folder ([`crate::address`]).
//!
//! It asks only while a program holds the folder, and only the address that this program
//! wrote: an old address file can name a port that another program has now, and that
//! program must not get the random part. Each step has a limit of time, and the answer
//! has a limit of size. No redirect is followed.
//!
//! No error shows the random part or a byte of an answer.

use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::address::{
    read_file, AddressFile, FIRST_TEXT, MAX_ASKED, MAX_REQUEST_BYTES, MAX_WAIT, NO_SUCH_PAGE,
};
use crate::publish::MAX_LOOK_BYTES;
use crate::state::{LiveFolder, StateError};
pub use crate::wire::{
    FolderAnswer, KeptText, Kind, PageAnswer, PageStatus, RefusedPage, ShownPage, PROGRAM,
};

/// The time to connect, and to send the request.
pub const STEP_TIME: Duration = Duration::from_secs(2);
/// The time for the whole answer, without the time of a wait.
pub const READ_TIME: Duration = Duration::from_secs(10);
/// The time for an answer, beside its wait, of a call that waits in slices: a program
/// that does not answer holds such a call for a short time only.
pub(crate) const SLICE_ANSWER: Duration = Duration::from_secs(2);
/// The most bytes of an answer: each byte of the largest page file can take six in JSON,
/// and the rest of the answer fits beside it.
pub const MAX_ANSWER_BYTES: u64 = 6 * MAX_LOOK_BYTES + 1024 * 1024;
const MAX_HEAD_BYTES: usize = 8 * 1024;
const MAX_VERSION_BYTES: usize = 64;

/// The limits of one call.
#[derive(Clone, Copy, Debug)]
pub struct AskLimits {
    pub connect: Duration,
    pub write: Duration,
    /// The time of the whole call. A wait gets its own time on top.
    pub read: Duration,
    pub answer_bytes: u64,
}

impl Default for AskLimits {
    fn default() -> Self {
        Self {
            connect: STEP_TIME,
            write: STEP_TIME,
            read: READ_TIME,
            answer_bytes: MAX_ANSWER_BYTES,
        }
    }
}

/// Why a call has no result.
#[derive(Debug)]
pub enum AskError {
    /// No program holds the folder.
    NoProgram,
    /// A program holds the folder, and it gives no answer that can be used.
    NoAnswer {
        why: &'static str,
        /// The version of the program, when an answer of another form gave it.
        program: Option<String>,
    },
    /// The folder has no page of this name.
    NoSuchPage,
    /// The program has no place for one more reader that waits.
    TooManyReaders,
    /// More than 8 answers, a name of none or a name two times.
    BadAnswers,
    /// The request with these answers is larger than the server takes.
    AnswersTooLarge,
    /// The state folder can not be read.
    State(StateError),
}

impl fmt::Display for AskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoProgram => f.write_str("no program runs for this folder"),
            Self::NoAnswer { why, .. } => {
                write!(f, "the program of this folder does not answer: {why}")
            }
            Self::NoSuchPage => f.write_str("the folder has no page of this name"),
            Self::TooManyReaders => f.write_str("too many readers wait for this folder"),
            Self::BadAnswers => write!(
                f,
                "give at most {MAX_ASKED} answers, each with a name, and each name one time"
            ),
            Self::AnswersTooLarge => f.write_str("the answers are too large for one request"),
            Self::State(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for AskError {}

fn silent(why: &'static str) -> AskError {
    AskError::NoAnswer { why, program: None }
}

/// The page `name` of `folder`, as its program shows it now.
///
/// # Errors
///
/// [`AskError`].
pub fn page(folder: &LiveFolder, name: &str, limits: &AskLimits) -> Result<PageAnswer, AskError> {
    wait_page(folder, name, None, Duration::ZERO, limits)
}

/// The page `name`, after at most `wait` for a version other than `seen`; `seen` is
/// `None` for a reader that saw no text. A wait has at most [`MAX_WAIT`], in whole
/// seconds. The answer can have the seen version still.
///
/// # Errors
///
/// [`AskError`].
pub fn wait_page(
    folder: &LiveFolder,
    name: &str,
    seen: Option<&str>,
    wait: Duration,
    limits: &AskLimits,
) -> Result<PageAnswer, AskError> {
    ask_page(folder, name, &[], seen, Some(wait), limits)
}

/// Whether `answers` are at most [`MAX_ASKED`], each with a name, and each name one time.
pub(crate) fn good_answers(answers: &[(&str, &str)]) -> bool {
    // The count first: the names of many answers are not compared.
    if answers.len() > MAX_ASKED {
        return false;
    }
    let twice = |at: usize, name: &str| answers[..at].iter().any(|(known, _)| *known == name);
    answers
        .iter()
        .enumerate()
        .all(|(at, (name, _))| !name.is_empty() && !twice(at, name))
}

/// [`wait_page`] for the page with `answers`, each the name of a question and its value.
/// The program can make the page for these answers alone. A `wait` is then the longest
/// time for the first text too, also a `wait` of zero; with `None`, the program waits for it
/// for up to [`FIRST_TEXT`].
///
/// # Errors
///
/// [`AskError`]; no error shows an answer.
pub fn ask_page(
    folder: &LiveFolder,
    name: &str,
    answers: &[(&str, &str)],
    seen: Option<&str>,
    wait: Option<Duration>,
    limits: &AskLimits,
) -> Result<PageAnswer, AskError> {
    if !good_answers(answers) {
        return Err(AskError::BadAnswers);
    }
    let named = wait.map(|wait| wait.min(MAX_WAIT));
    let wait = named.unwrap_or_default();
    let mut query: Vec<String> = answers
        .iter()
        .map(|(name, value)| format!("ask.{}={}", encoded(name), encoded(value)))
        .collect();
    if let Some(wait) = named {
        let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
        query.push(format!("wait={seconds}"));
        if let Some(seen) = seen.filter(|_| !wait.is_zero()) {
            query.push(format!("seen={}", encoded(seen)));
        }
    }
    let mut path = format!("/page/{}", encoded(name));
    if !query.is_empty() {
        path = format!("{path}?{}", query.join("&"));
    }
    let longest = match named {
        None if !answers.is_empty() => FIRST_TEXT,
        _ => wait,
    };
    let answer: PageAnswer = ask(folder, &path, longest, limits)?;
    if answer.page != name || !is_right(&answer) {
        return Err(silent("its answer is not right"));
    }
    Ok(answer)
}

/// The status of `folder`.
///
/// # Errors
///
/// [`AskError`].
pub fn status(folder: &LiveFolder, limits: &AskLimits) -> Result<FolderAnswer, AskError> {
    let answer: FolderAnswer = ask(folder, "/status", Duration::ZERO, limits)?;
    let ends = answer.pages.iter().filter_map(|page| page.end.as_deref());
    let mut times = ends.chain(answer.kept.iter().map(|kept| kept.at.as_str()));
    if !is_version(&answer.program) || !times.all(is_time) {
        return Err(silent("its answer is not right"));
    }
    Ok(answer)
}

/// `text` with each byte but the plain ones as `%XX`.
fn encoded(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A version of a program as text that is safe to show.
fn is_version(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_VERSION_BYTES
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
}

/// A time as `2026-12-28T12:05:00Z`; a year after 9999 has more digits.
fn is_time(text: &str) -> bool {
    text.len() >= 20
        && text.len() <= 32
        && text.ends_with('Z')
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || b"-:TZ".contains(&b))
}

/// Whether the values of `answer` have the forms that the server writes.
fn is_right(answer: &PageAnswer) -> bool {
    let shown = answer.shown.as_ref().is_none_or(|shown| {
        shown.version.len() == 64
            && shown.version.bytes().all(|b| b.is_ascii_hexdigit())
            && shown.end.as_deref().is_none_or(is_time)
            && (shown.questions.is_empty() && shown.title.is_none()
                || matches!(shown.state, Kind::NeedsValue | Kind::Left))
    });
    is_version(&answer.program) && shown
}

/// The address of the program that holds `folder` now.
fn address_now(folder: &LiveFolder) -> Result<AddressFile, AskError> {
    let owner = folder
        .owner_now()
        .map_err(AskError::State)?
        .ok_or(AskError::NoProgram)?;
    read_file(folder)
        .filter(|file| file.is_of(&owner))
        .ok_or_else(|| silent("it has no address yet"))
}

/// Ask the program of `folder` for `path`. An address that changed since the look is
/// read and asked one time more.
fn ask<T: DeserializeOwned>(
    folder: &LiveFolder,
    path: &str,
    wait: Duration,
    limits: &AskLimits,
) -> Result<T, AskError> {
    // One end for the whole call, also when it asks a second time.
    let deadline = Instant::now() + limits.read + wait;
    let file = address_now(folder)?;
    let first = call(&file, path, deadline, limits);
    if !matches!(first, Err(AskError::NoAnswer { .. })) {
        return first;
    }
    let next = address_now(folder)?;
    if next == file {
        return first;
    }
    call(&next, path, deadline, limits)
}

/// The version of a program, read from an answer of each form.
#[derive(Deserialize)]
struct Named {
    program: String,
}

/// One request to the address of `file`, and its answer.
fn call<T: DeserializeOwned>(
    file: &AddressFile,
    path: &str,
    deadline: Instant,
    limits: &AskLimits,
) -> Result<T, AskError> {
    let request = format!(
        "GET /{}{path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        file.secret, file.port
    );
    // Only answers make a request so large, and the server takes no part of it.
    if request.len() > MAX_REQUEST_BYTES {
        return Err(AskError::AnswersTooLarge);
    }
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, file.port));
    let left = |step: Duration| step.min(deadline.saturating_duration_since(Instant::now()));
    let mut stream = TcpStream::connect_timeout(&address, left(limits.connect))
        .map_err(|_| silent("it takes no connection"))?;
    stream
        .set_write_timeout(Some(left(limits.write)))
        .and_then(|()| stream.write_all(request.as_bytes()))
        .map_err(|_| silent("it does not take the request"))?;
    let (status, body) = read_answer(&mut stream, deadline, limits)?;
    match status {
        200 => serde_json::from_slice(&body).map_err(|_| AskError::NoAnswer {
            why: "its answer has another form",
            program: serde_json::from_slice::<Named>(&body)
                .ok()
                .map(|named| named.program)
                .filter(|program| is_version(program)),
        }),
        404 if body == NO_SUCH_PAGE => Err(AskError::NoSuchPage),
        503 => Err(AskError::TooManyReaders),
        _ => Err(silent("it refused the request")),
    }
}

/// Read some bytes before `deadline` onto `into`. `false`: the other side closed.
fn read_some(
    stream: &mut TcpStream,
    into: &mut Vec<u8>,
    deadline: Instant,
) -> Result<bool, AskError> {
    let mut chunk = [0; 16 * 1024];
    let left = deadline.saturating_duration_since(Instant::now());
    let late = || silent("no answer in time");
    if left.is_zero() || stream.set_read_timeout(Some(left)).is_err() {
        return Err(late());
    }
    match stream.read(&mut chunk) {
        Ok(read) => {
            into.extend_from_slice(&chunk[..read]);
            Ok(read > 0)
        }
        Err(error) if error.kind() == ErrorKind::Interrupted => Ok(true),
        Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            Err(late())
        }
        Err(_) => Err(silent("the connection broke")),
    }
}

/// The status code and the body of the answer, which has exactly the length that its
/// head states.
fn read_answer(
    stream: &mut TcpStream,
    deadline: Instant,
    limits: &AskLimits,
) -> Result<(u16, Vec<u8>), AskError> {
    let damaged = || silent("its answer is damaged");
    let stopped = || silent("its answer stops in the middle");
    let mut got = Vec::new();
    // Each pass reads a byte or ends, so the limit of the head ends the loop.
    let end = loop {
        if let Some(end) = got.windows(4).position(|four| four == b"\r\n\r\n") {
            break end;
        }
        if got.len() > MAX_HEAD_BYTES {
            return Err(damaged());
        }
        if !read_some(stream, &mut got, deadline)? {
            return Err(stopped());
        }
    };
    let head = std::str::from_utf8(&got[..end]).map_err(|_| damaged())?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.strip_prefix("HTTP/1.1 "))
        .and_then(|line| line.split(' ').next()?.parse::<u16>().ok())
        .ok_or_else(damaged)?;
    let mut lengths = lines
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map(|(_, value)| value.trim().parse::<u64>().ok());
    let length = match (lengths.next(), lengths.next()) {
        (Some(Some(length)), None) => length,
        _ => return Err(damaged()),
    };
    if length > limits.answer_bytes {
        return Err(silent("its answer is too large"));
    }
    let length = usize::try_from(length).map_err(|_| silent("its answer is too large"))?;
    let mut body = got.split_off(end + 4);
    // Each pass reads a byte or ends, so the length ends the loop.
    while body.len() < length {
        if !read_some(stream, &mut body, deadline)? {
            return Err(stopped());
        }
    }
    if body.len() > length {
        return Err(damaged());
    }
    Ok((status, body))
}
