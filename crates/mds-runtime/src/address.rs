//! The address of a live folder: a small server on 127.0.0.1 that only reads. A program
//! that can read the state folder reads a page there as its file holds it, waits until the
//! page changes, and asks for the status of the folder.
//!
//! The path of each request begins with a random part. The part and the port are in one
//! private file of the state folder, and both stay over a restart. A request without the
//! part gets an empty answer, so it learns nothing.
//!
//! A request for a page can give answers, `ask.<name>=<value>`: the publisher then says
//! which page to read, and can make one for these answers alone.
//!
//! One thread takes the connections, and each connection has a thread of its own. Each
//! buffer, list and wait has a limit ([`Limits`]). No lock is held during a call of a
//! socket.
//!
//! No `Debug`, error or log shows the random part, the text of a page or a value.

use std::collections::HashMap;
use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ring::rand::{SecureRandom as _, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::changes::Watching;
use crate::folder::Status;
use crate::notice::utc;
use crate::page::State;
use crate::publisher::{Answered, Guard, Unanswered};
use crate::snapshot::{Asks, PageView, Published, Waited};
use crate::state::{read_private, write_json, FolderLock, LiveFolder, Owner};
use crate::wire::{
    FolderAnswer, KeptText, Kind, PageAnswer, PageStatus, RefusedPage, ShownPage, PROGRAM,
};

/// The most connections that are open at one time.
pub const MAX_CONNECTIONS: usize = 64;
/// The most requests that wait for a change at one time.
pub const MAX_WAITERS: usize = 32;
/// The most bytes of a request.
pub const MAX_REQUEST_BYTES: usize = 8 * 1024;
/// The time for a whole request, all reads together.
pub const HEADER_TIME: Duration = Duration::from_secs(5);
/// The longest wait for a change.
pub const MAX_WAIT: Duration = Duration::from_secs(60);
/// The time for a whole answer to a reader that takes it slowly.
pub const ANSWER_TIME: Duration = Duration::from_secs(10);
/// How long a request with answers and no `wait` waits for the first text of its page.
pub const FIRST_TEXT: Duration = Duration::from_secs(8);
/// The least time that the publisher has to take a request with answers. That is local
/// work, so a `wait` of 0 must not end it before the publisher saw it.
const ASK_TIME: Duration = Duration::from_millis(500);
/// The most answers of one request.
pub const MAX_ASKED: usize = 8;
/// The error of an answer whose page has no text yet.
const NOT_READY: &str = "the answer is not ready";

/// The bytes of the random part, which is written with two signs for each.
const SECRET_BYTES: usize = 32;
/// The private file with the port and the random part.
const FILE: &str = "address.json";
const FILE_VERSION: u32 = 1;
const MAX_FILE_BYTES: u64 = 1024;
/// How often a wait looks whether its reader is still there, and whether a stop came.
const WAIT_SLICE: Duration = Duration::from_millis(250);
/// The pause after a failed accept, for example with too many open files.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);
/// How long, and for how many bytes, a connection is read after its answer. A close with
/// unread bytes can lose the answer.
const LINGER: Duration = Duration::from_secs(1);
const MAX_LINGER_BYTES: usize = 64 * 1024;
/// How long a stop lets the open connections end, before and after it closes them.
const STOP_GRACE: Duration = Duration::from_secs(1);
/// The longest sleep of a connection before it tries again to read or to write.
const LONGEST_PAUSE: Duration = Duration::from_millis(20);
/// The tries, and the time of each, to end the thread that accepts.
const WAKE_TRIES: u32 = 20;
const WAKE_TIME: Duration = Duration::from_millis(100);
/// The one body of a refusal: it keeps a missing page apart from a wrong address.
pub(crate) const NO_SUCH_PAGE: &[u8] = br#"{"error":"no_such_page"}"#;

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The limits of a server. [`Default`] gives the numbers of the program; a test sets them
/// lower.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub connections: usize,
    pub waiters: usize,
    pub request_bytes: usize,
    pub header_time: Duration,
    pub wait: Duration,
    pub answer_time: Duration,
    pub first_text: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connections: MAX_CONNECTIONS,
            waiters: MAX_WAITERS,
            request_bytes: MAX_REQUEST_BYTES,
            header_time: HEADER_TIME,
            wait: MAX_WAIT,
            answer_time: ANSWER_TIME,
            first_text: FIRST_TEXT,
        }
    }
}

/// Why no address was opened.
#[derive(Debug)]
pub struct AddressError(pub(crate) String);

impl fmt::Display for AddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the address of this folder can not be opened: {}",
            self.0
        )
    }
}

impl std::error::Error for AddressError {}

// ── The address file ────────────────────────────────────────────────────────

/// The private file of the address. It has no `Debug`: it holds the random part.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AddressFile {
    version: u32,
    pub(crate) port: u16,
    pub(crate) secret: String,
    /// The run that wrote the file: its process, and when it took the folder.
    pid: u32,
    started: u64,
}

fn is_secret(text: &str) -> bool {
    text.len() == 2 * SECRET_BYTES && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl AddressFile {
    /// Whether the run `owner` wrote the file. An older file can name a port that another
    /// program has now.
    pub(crate) fn is_of(&self, owner: &Owner) -> bool {
        (self.pid, self.started) == (owner.pid, owner.started)
    }
}

/// The address file of `folder`; `None` when there is none that can be trusted.
pub(crate) fn read_file(folder: &LiveFolder) -> Option<AddressFile> {
    let bytes = read_private(&folder.state_file(FILE), MAX_FILE_BYTES)?;
    serde_json::from_slice::<AddressFile>(&bytes)
        .ok()
        .filter(|file| file.version == FILE_VERSION && file.port != 0 && is_secret(&file.secret))
}

fn bind(port: u16) -> std::io::Result<TcpListener> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port))
}

fn fresh_secret() -> Result<String, AddressError> {
    let mut bytes = [0; SECRET_BYTES];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| AddressError("the system gives no random number".to_owned()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

// ── Before the accept ───────────────────────────────────────────────────────

/// An address that is open and takes no connection yet.
pub struct Address {
    listener: TcpListener,
    port: u16,
    secret: String,
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Address")
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

type AskPublisher =
    dyn Fn(&str, &[(String, String)], Instant) -> Result<Answered, Unanswered> + Send + Sync;

/// What a server reads.
pub struct Sources {
    pub published: Arc<Published>,
    /// The data of the status of the folder.
    pub status: Box<dyn Fn() -> Status + Send + Sync>,
    /// Ask the publisher what a reader of a page with answers reads, until a moment
    /// ([`crate::publisher::Publisher::ask_answer`]).
    pub answers: Box<AskPublisher>,
    /// The catch of the host around each connection, which has the page name ``.
    pub guard: Arc<dyn Guard>,
}

impl Address {
    /// Open the address of `folder`, which the caller owns: the port and the
    /// random part of the last run, or new ones when the port is taken or the file can
    /// not be trusted. The file is written before this returns.
    ///
    /// # Errors
    ///
    /// [`AddressError`].
    pub fn open(folder: &LiveFolder, _own: &FolderLock) -> Result<Self, AddressError> {
        let owner = folder
            .recorded_owner()
            .ok_or_else(|| AddressError("the owner of the folder is not known".to_owned()))?;
        let last = read_file(folder)
            .and_then(|file| bind(file.port).ok().map(|listener| (listener, file.secret)));
        let failed = |_| AddressError("no port of 127.0.0.1 can be used".to_owned());
        let (listener, secret) = match last {
            Some(last) => last,
            None => (bind(0).map_err(failed)?, fresh_secret()?),
        };
        let port = listener.local_addr().map_err(failed)?.port();
        let file = AddressFile {
            version: FILE_VERSION,
            port,
            secret,
            pid: owner.pid,
            started: owner.started,
        };
        write_json(&folder.state_file(FILE), &file, MAX_FILE_BYTES)
            .map_err(|error| AddressError(error.to_string()))?;
        Ok(Self {
            listener,
            port,
            secret: file.secret,
        })
    }

    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Take connections, until [`Server::stop`].
    ///
    /// # Errors
    ///
    /// [`AddressError`]: the thread does not start.
    pub fn serve(self, sources: Sources, limits: Limits) -> Result<Server, AddressError> {
        let shared = Arc::new(Shared {
            port: self.port,
            secret: self.secret,
            sources,
            limits,
            stopping: AtomicBool::new(false),
            waiting: AtomicUsize::new(0),
            cut: AtomicBool::new(false),
            open: Mutex::default(),
            closed: Condvar::new(),
        });
        let (over, ended) = channel::<()>();
        let (listener, serving) = (self.listener, Arc::clone(&shared));
        let thread = thread::Builder::new()
            .name("mds-address".to_owned())
            .spawn(move || {
                // Its drop says that the listener is closed.
                let _over = over;
                let mut threads = Vec::new();
                accept_loop(
                    || listener.accept().map(|(stream, _)| stream),
                    &serving.stopping,
                    || thread::sleep(ACCEPT_PAUSE),
                    |stream| {
                        threads.retain(|thread: &JoinHandle<()>| !thread.is_finished());
                        threads.extend(seat(&serving, stream));
                    },
                );
                threads
            })
            .map_err(|_| AddressError("a thread does not start".to_owned()))?;
        Ok(Server {
            shared,
            accept: Mutex::new(Some(Accepting { thread, ended })),
        })
    }
}

/// Give each connection of `accept` to `give`, until `stopping` is set and one more call
/// of `accept` returns. A failed call is followed by `pause`, so none makes a busy loop.
fn accept_loop(
    mut accept: impl FnMut() -> std::io::Result<TcpStream>,
    stopping: &AtomicBool,
    mut pause: impl FnMut(),
    mut give: impl FnMut(TcpStream),
) {
    // Each pass waits in `accept` or in `pause`, and the stop ends the loop.
    while !stopping.load(Ordering::SeqCst) {
        match accept() {
            Ok(stream) if !stopping.load(Ordering::SeqCst) => give(stream),
            Ok(_) => break,
            Err(_) => pause(),
        }
    }
}

// ── The server ──────────────────────────────────────────────────────────────

struct Shared {
    port: u16,
    secret: String,
    sources: Sources,
    limits: Limits,
    stopping: AtomicBool,
    waiting: AtomicUsize,
    /// The connections of the stop that waited long enough: each of them ends now.
    cut: AtomicBool,
    /// The open connections.
    open: Mutex<usize>,
    closed: Condvar,
}

/// The place of one connection; its drop frees it, also after a panic.
struct Slot {
    shared: Arc<Shared>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        *held(&self.shared.open) -= 1;
        self.shared.closed.notify_all();
    }
}

/// Serve `stream` on a thread of its own, if there is a place for it; else it is closed.
fn seat(shared: &Arc<Shared>, stream: TcpStream) -> Option<JoinHandle<()>> {
    {
        let mut open = held(&shared.open);
        if *open >= shared.limits.connections {
            return None;
        }
        *open += 1;
    }
    let slot = Slot {
        shared: Arc::clone(shared),
    };
    // A thread that does not start drops the slot and the stream.
    thread::Builder::new()
        .name("mds-reader".to_owned())
        .spawn(move || {
            let mut stream = Some(stream);
            slot.shared.sources.guard.run("", &mut || {
                if let Some(stream) = stream.take() {
                    connection(&slot.shared, stream);
                }
            });
            drop(stream);
        })
        .ok()
}

struct Accepting {
    thread: JoinHandle<Vec<JoinHandle<()>>>,
    /// Closed when the thread ends.
    ended: Receiver<()>,
}

/// How many connections and waits a server has now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Load {
    pub connections: usize,
    pub waiting: usize,
}

/// A server that takes connections.
pub struct Server {
    shared: Arc<Shared>,
    accept: Mutex<Option<Accepting>>,
}

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("port", &self.shared.port)
            .finish_non_exhaustive()
    }
}

impl Server {
    #[must_use]
    pub fn load(&self) -> Load {
        Load {
            connections: *held(&self.shared.open),
            waiting: self.shared.waiting.load(Ordering::SeqCst),
        }
    }

    /// Take no new connection, end each wait, and end the threads. A connection that does
    /// not end in [`STOP_GRACE`] is closed. A second call changes nothing.
    pub fn stop(&self) {
        let Some(accept) = held(&self.accept).take() else {
            return;
        };
        self.shared.stopping.store(true, Ordering::SeqCst);
        let own = SocketAddr::from((Ipv4Addr::LOCALHOST, self.shared.port));
        let mut threads = Vec::new();
        for _ in 0..WAKE_TRIES {
            // The thread waits in `accept`: one more connection lets it see the stop.
            drop(TcpStream::connect_timeout(&own, WAKE_TIME));
            if accept.ended.recv_timeout(WAKE_TIME)
                != Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            {
                threads = accept.thread.join().unwrap_or_default();
                break;
            }
        }
        if !self.all_closed() {
            self.shared.cut.store(true, Ordering::SeqCst);
            let _ = self.all_closed();
        }
        let done = *held(&self.shared.open) == 0;
        // A thread that is not done after the two waits is left to end on its own.
        for thread in threads {
            if done || thread.is_finished() {
                let _ = thread.join();
            }
        }
    }

    /// Wait at most [`STOP_GRACE`] until no connection is open.
    fn all_closed(&self) -> bool {
        let open = held(&self.shared.open);
        let (open, _) = self
            .shared
            .closed
            .wait_timeout_while(open, STOP_GRACE, |open| *open > 0)
            .unwrap_or_else(PoisonError::into_inner);
        *open == 0
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

// ── One connection ──────────────────────────────────────────────────────────

/// What was read of a request.
enum Head {
    /// Up to the empty line that ends it.
    Whole(Vec<u8>),
    /// No end within the limit of bytes.
    TooLarge(Vec<u8>),
    /// The client closed, or its time ended.
    Gone,
}

/// The most bytes of one write.
const WRITE_BYTES: usize = 16 * 1024;

/// The code of the system for "no memory for the network now". It has no `ErrorKind`.
#[cfg(unix)]
const NO_MEMORY: i32 = libc::ENOBUFS;
/// `WSAENOBUFS`.
#[cfg(windows)]
const NO_MEMORY: i32 = 10055;

/// Do `io` on a connection that does not block until it is done, its time ends, or the
/// stop cuts the connection. No call waits in the system: on Windows a shutdown does not
/// end a call that waits on another thread.
fn within<T>(
    deadline: Instant,
    cut: &AtomicBool,
    mut io: impl FnMut() -> std::io::Result<T>,
) -> Option<T> {
    let mut pause = Duration::from_millis(1);
    // Each pass ends, sleeps or is interrupted, and the deadline ends the loop.
    while !cut.load(Ordering::SeqCst) && Instant::now() < deadline {
        match io() {
            Ok(done) => return Some(done),
            Err(error)
                if error.kind() == ErrorKind::WouldBlock
                    || error.raw_os_error() == Some(NO_MEMORY) =>
            {
                thread::sleep(pause);
                pause = (pause * 2).min(LONGEST_PAUSE);
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    None
}

fn read_head(stream: &mut TcpStream, limits: &Limits, cut: &AtomicBool) -> Head {
    let deadline = Instant::now() + limits.header_time;
    let mut head = Vec::new();
    let mut chunk = [0; 1024];
    // Each pass reads a byte or ends, so the limit of bytes ends the loop.
    loop {
        if let Some(end) = head.windows(4).position(|four| four == b"\r\n\r\n") {
            head.truncate(end);
            return Head::Whole(head);
        }
        let room = limits.request_bytes.saturating_sub(head.len());
        if room == 0 {
            return Head::TooLarge(head);
        }
        let room = room.min(chunk.len());
        // The time is for all reads together.
        match within(deadline, cut, || stream.read(&mut chunk[..room])) {
            Some(0) | None => return Head::Gone,
            Some(read) => head.extend_from_slice(&chunk[..read]),
        }
    }
}

/// What a request asks for.
enum Route {
    Page {
        name: String,
        /// Each the name of a question and its value.
        answers: Vec<(String, String)>,
        seen: Option<String>,
        /// `None`: the request names no wait.
        wait: Option<Duration>,
    },
    Status,
}

/// Why a request gets no answer.
enum Refused {
    /// It does not name the random part.
    Stranger,
    Bad,
    Forbidden,
    Method,
    NoRoute,
}

/// Whether the two are the same, in a time that does not tell how far.
fn same(a: &[u8], b: &[u8]) -> bool {
    let differ = a
        .iter()
        .zip(b)
        .fold(0, |differ, (a, b)| std::hint::black_box(differ | (a ^ b)));
    a.len() == b.len() && differ == 0
}

/// What follows the random part in the target of the first line of `head`; `None` when
/// the line does not name it.
fn after_secret<'a>(head: &'a [u8], secret: &str) -> Option<&'a [u8]> {
    let line = head.split(|&b| b == b'\r' || b == b'\n').next()?;
    let target = line.split(|&b| b == b' ').nth(1)?.strip_prefix(b"/")?;
    let end = target
        .iter()
        .position(|&b| b == b'/' || b == b'?')
        .unwrap_or(target.len());
    let (named, rest) = target.split_at(end);
    same(named, secret.as_bytes()).then_some(rest)
}

/// Check the headers of `head`, whose target names the random part.
fn check_headers(head: &[u8], port: u16) -> Result<bool, Refused> {
    let text = std::str::from_utf8(head).map_err(|_| Refused::Bad)?;
    let mut lines = text.split("\r\n");
    let mut first = lines.next().ok_or(Refused::Bad)?.split(' ');
    let (method, target, version) = match (first.next(), first.next(), first.next()) {
        (Some(method), Some(target), Some(version)) if first.next().is_none() => {
            (method, target, version)
        }
        _ => return Err(Refused::Bad),
    };
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") || !target.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(Refused::Bad);
    }
    let (mut hosts, mut lengths) = (Vec::new(), Vec::new());
    let (mut foreign, mut chunked) = (false, false);
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(Refused::Bad)?;
        let token = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
        let plain = |b: u8| b == b'\t' || !b.is_ascii_control();
        if name.is_empty() || !name.bytes().all(token) || !value.bytes().all(plain) {
            return Err(Refused::Bad);
        }
        let value = value.trim_matches([' ', '\t']);
        let name = name.to_ascii_lowercase();
        match name.as_str() {
            "host" => hosts.push(value),
            "content-length" => lengths.push(value),
            "transfer-encoding" => chunked = true,
            "origin" => foreign = true,
            _ => foreign |= name.starts_with("sec-fetch-"),
        }
    }
    // A request has no body.
    if chunked || lengths.len() > 1 || lengths.iter().any(|length| *length != "0") {
        return Err(Refused::Bad);
    }
    let [host] = hosts[..] else {
        return Err(Refused::Bad);
    };
    if host != format!("127.0.0.1:{port}") || foreign {
        return Err(Refused::Forbidden);
    }
    match method {
        "GET" => Ok(false),
        "HEAD" => Ok(true),
        _ => Err(Refused::Method),
    }
}

/// `text` with each `%XX` as its byte, which together are UTF-8.
fn decoded(text: &str) -> Result<String, Refused> {
    let mut bytes = text.bytes();
    let mut plain = Vec::with_capacity(text.len());
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            plain.push(byte);
            continue;
        }
        let mut digit = || {
            bytes
                .next()
                .and_then(|b| char::from(b).to_digit(16))
                .ok_or(Refused::Bad)
        };
        let (high, low) = (digit()?, digit()?);
        plain.push(u8::try_from(high * 16 + low).map_err(|_| Refused::Bad)?);
    }
    String::from_utf8(plain).map_err(|_| Refused::Bad)
}

/// The route of `after`: what follows the random part.
fn route(after: &[u8], limits: &Limits) -> Result<Route, Refused> {
    let after = std::str::from_utf8(after).map_err(|_| Refused::Bad)?;
    let (path, query) = after.split_once('?').unwrap_or((after, ""));
    let (mut seen, mut wait) = (None, None);
    let mut answers: Vec<(String, String)> = Vec::new();
    // The request limit bounds the pairs.
    for pair in query.split('&').filter(|_| !query.is_empty()) {
        match pair.split_once('=') {
            Some((key, value)) if key.starts_with("ask.") => {
                let name = decoded(&key["ask.".len()..])?;
                let twice = answers.iter().any(|(known, _)| *known == name);
                if name.is_empty() || twice || answers.len() >= MAX_ASKED {
                    return Err(Refused::Bad);
                }
                answers.push((name, decoded(value)?));
            }
            Some(("seen", value)) if seen.is_none() => seen = Some(decoded(value)?),
            Some(("wait", value))
                if wait.is_none() && value.bytes().all(|b| b.is_ascii_digit()) =>
            {
                wait = Some(value.parse::<u64>().map_err(|_| Refused::Bad)?);
            }
            _ => return Err(Refused::Bad),
        }
    }
    if path == "/status" {
        return match (seen, wait) {
            (None, None) if answers.is_empty() => Ok(Route::Status),
            _ => Err(Refused::Bad),
        };
    }
    let name = path
        .strip_prefix("/page/")
        .filter(|name| !name.is_empty() && !name.contains('/'))
        .ok_or(Refused::NoRoute)?;
    Ok(Route::Page {
        name: decoded(name)?,
        answers,
        seen,
        wait: wait.map(|seconds| Duration::from_secs(seconds).min(limits.wait)),
    })
}

struct Answer {
    status: &'static str,
    body: Vec<u8>,
}

impl Answer {
    fn empty(status: &'static str) -> Self {
        Self {
            status,
            body: Vec::new(),
        }
    }

    fn json(value: &impl Serialize) -> Option<Self> {
        Some(Self {
            status: "200 OK",
            body: serde_json::to_vec(value).ok()?,
        })
    }

    fn no_such_page() -> Self {
        Self {
            status: "404 Not Found",
            body: NO_SUCH_PAGE.to_vec(),
        }
    }

    fn head(&self) -> String {
        let kind = if self.body.is_empty() {
            ""
        } else {
            "Content-Type: application/json\r\n"
        };
        let allow = if self.status.starts_with("405") {
            "Allow: GET, HEAD\r\n"
        } else {
            ""
        };
        format!(
            "HTTP/1.1 {}\r\nConnection: close\r\nCache-Control: no-store\r\n\
             X-Content-Type-Options: nosniff\r\n{kind}{allow}Content-Length: {}\r\n\r\n",
            self.status,
            self.body.len()
        )
    }
}

impl From<Refused> for Answer {
    fn from(refused: Refused) -> Self {
        match refused {
            // The same empty answer for each fault, so a stranger learns nothing.
            Refused::Stranger => Self::empty("404 Not Found"),
            Refused::Bad => Self::empty("400 Bad Request"),
            Refused::Forbidden => Self::empty("403 Forbidden"),
            Refused::Method => Self::empty("405 Method Not Allowed"),
            Refused::NoRoute => Self::no_such_page(),
        }
    }
}

/// Read one request, answer it and close.
fn connection(shared: &Shared, mut stream: TcpStream) {
    // The head and the body are two writes.
    let _ = stream.set_nodelay(true);
    if stream.set_nonblocking(true).is_err() {
        return;
    }
    let (answer, head_only) = match read_head(&mut stream, &shared.limits, &shared.cut) {
        Head::Gone => return,
        Head::TooLarge(head) => match after_secret(&head, &shared.secret) {
            Some(_) => (Answer::empty("431 Request Header Fields Too Large"), false),
            None => (Refused::Stranger.into(), false),
        },
        Head::Whole(head) => {
            let head_only = head.starts_with(b"HEAD ");
            let asked = after_secret(&head, &shared.secret)
                .ok_or(Refused::Stranger)
                .and_then(|after| {
                    check_headers(&head, shared.port)?;
                    route(after, &shared.limits)
                });
            let answer = match asked {
                Ok(Route::Status) => Answer::json(&folder_answer(shared)),
                Ok(Route::Page {
                    name,
                    answers,
                    seen,
                    wait,
                }) => {
                    let seen = seen.as_deref();
                    if answers.is_empty() {
                        page_answer(shared, &mut stream, &name, seen, wait.unwrap_or_default())
                    } else {
                        answered_page(shared, &mut stream, &name, &answers, seen, wait)
                    }
                }
                Err(refused) => Some(refused.into()),
            };
            match answer {
                Some(answer) => (answer, head_only),
                None => return,
            }
        }
    };
    let deadline = Instant::now() + shared.limits.answer_time;
    let body: &[u8] = if head_only { &[] } else { &answer.body };
    let cut = &shared.cut;
    if send(&mut stream, answer.head().as_bytes(), deadline, cut)
        && send(&mut stream, body, deadline, cut)
    {
        linger(&mut stream, cut);
    }
}

/// Write `bytes` before `deadline`. `false`: the reader did not take them.
///
/// A system with no memory for the network can refuse a write of which it took a part, and
/// it does not say so. A small write makes that rare. The repeated bytes then push the end
/// of the JSON out of the stated length, so no reader takes such an answer for a whole one.
fn send(stream: &mut impl Write, mut bytes: &[u8], deadline: Instant, cut: &AtomicBool) -> bool {
    // Each pass writes a byte or ends.
    while !bytes.is_empty() {
        let next = &bytes[..bytes.len().min(WRITE_BYTES)];
        match within(deadline, cut, || stream.write(next)) {
            Some(0) | None => return false,
            Some(written) => bytes = &bytes[written..],
        }
    }
    true
}

/// End the answer, and read what the client still sends, for a short time.
fn linger(stream: &mut TcpStream, cut: &AtomicBool) {
    let _ = stream.shutdown(Shutdown::Write);
    let deadline = Instant::now() + LINGER;
    let mut scratch = [0; 1024];
    let mut dropped = 0;
    // Each pass reads a byte or ends.
    while dropped < MAX_LINGER_BYTES {
        match within(deadline, cut, || stream.read(&mut scratch)) {
            Some(0) | None => return,
            Some(read) => dropped += read,
        }
    }
}

/// Whether the client of a wait closed its side. What it sends after its request is
/// dropped, at most [`MAX_LINGER_BYTES`] in all.
fn gone(stream: &mut TcpStream, dropped: &mut usize) -> bool {
    match stream.read(&mut [0; 1024]) {
        Ok(0) => true,
        Ok(read) => {
            *dropped += read;
            *dropped > MAX_LINGER_BYTES
        }
        Err(error) => !matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted),
    }
}

/// A place among the waiting requests; its drop frees it.
struct Place<'a>(&'a AtomicUsize);

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn place(shared: &Shared) -> Option<Place<'_>> {
    let taken = shared.waiting.fetch_add(1, Ordering::SeqCst);
    // Made before the check: a request with no place gives its count back.
    let place = Place(&shared.waiting);
    (taken < shared.limits.waiters).then_some(place)
}

/// The answer for the page `name`, after at most `wait` for another version than `seen`.
/// `None`: the client went away.
fn page_answer(
    shared: &Shared,
    stream: &mut TcpStream,
    name: &str,
    seen: Option<&str>,
    wait: Duration,
) -> Option<Answer> {
    let published = listed(shared);
    let now = || page_now(published, name);
    let other = |waited| match waited {
        Waited::Changed(view) => Answer::json(&of_view(&view)),
        Waited::Gone => Some(Answer::no_such_page()),
        Waited::Same | Waited::Ended => now(),
    };
    if wait.is_zero() {
        return now();
    }
    // A request that does not wait needs no place.
    match published.wait(name, seen, Instant::now()) {
        Waited::Same => {}
        waited => return other(waited),
    }
    let Some(_place) = place(shared) else {
        return Some(Answer::empty("503 Service Unavailable"));
    };
    let deadline = Instant::now() + wait;
    let waited = wait_until(shared, stream, deadline, |slice| {
        published.wait(name, seen, slice)
    })?;
    other(waited)
}

/// The snapshot switch, after the first list of pages: before it no page is known to be
/// missing.
fn listed(shared: &Shared) -> &Published {
    let published = &shared.sources.published;
    if published.snapshot().revision() == 0 {
        let _ = published.wait_listed(Instant::now() + shared.limits.header_time);
    }
    published
}

/// The page `name` as it is now.
fn page_now(published: &Published, name: &str) -> Option<Answer> {
    match published.snapshot().page(name) {
        Some(view) => Answer::json(&of_view(view)),
        None => Some(Answer::no_such_page()),
    }
}

/// Wait with `wait_for` while it says "no change", at most until `deadline` or the stop of
/// the server. `None`: the client went away.
fn wait_until(
    shared: &Shared,
    stream: &mut TcpStream,
    deadline: Instant,
    wait_for: impl Fn(Instant) -> Waited,
) -> Option<Waited> {
    let mut dropped = 0;
    // Each pass waits a slice, and the deadline ends the loop.
    loop {
        let slice = deadline.min(Instant::now() + WAIT_SLICE);
        match wait_for(slice) {
            Waited::Same if slice < deadline && !shared.stopping.load(Ordering::SeqCst) => {
                if gone(stream, &mut dropped) {
                    return None;
                }
            }
            waited => return Some(waited),
        }
    }
}

/// The answer for the page `name` with `answers`: the page itself, the page of that answer
/// or an answer on demand. No text yet is no change. A `wait` that the request names is the
/// longest time for the first text too; with none, that time is [`Limits::first_text`].
/// `None`: the client went away.
fn answered_page(
    shared: &Shared,
    stream: &mut TcpStream,
    name: &str,
    answers: &[(String, String)],
    seen: Option<&str>,
    wait: Option<Duration>,
) -> Option<Answer> {
    let published = listed(shared);
    if published.snapshot().page(name).is_none() {
        return Some(Answer::no_such_page());
    }
    // The place is taken before the publisher is asked, so of the answers on demand one
    // always has no reader and can go.
    let Some(_place) = place(shared) else {
        return Some(Answer::empty("503 Service Unavailable"));
    };
    let start = Instant::now();
    let first = start + wait.unwrap_or(shared.limits.first_text);
    let wait = wait.unwrap_or_default();
    let asked_by = first.max(start + ASK_TIME);
    let answered = match (shared.sources.answers)(name, answers, asked_by) {
        Ok(answered) => answered,
        Err(Unanswered::NoSuchPage) => return Some(Answer::no_such_page()),
        Err(Unanswered::NoPlace) => return Some(Answer::empty("503 Service Unavailable")),
        // The page says that the program stopped.
        Err(Unanswered::Stopped) => return page_now(published, name),
        Err(Unanswered::Silent) => {
            return Answer::json(&PageAnswer {
                program: PROGRAM.to_owned(),
                page: name.to_owned(),
                shown: None,
                error: Some(NOT_READY.to_owned()),
            })
        }
    };
    let text = wait_until(shared, stream, first, |slice| {
        published.wait_answer(&answered, None, slice)
    })?;
    // A reader that saw this text waits for the next one.
    if matches!(&text, Waited::Changed(view) if !wait.is_zero() && view.version() == seen) {
        wait_until(shared, stream, start + wait, |slice| {
            published.wait_answer(&answered, seen, slice)
        })?;
    }
    let snapshot = published.snapshot();
    let Some(view) = snapshot.answered(&answered) else {
        return Some(Answer::no_such_page());
    };
    let mut answer = of_view(view);
    name.clone_into(&mut answer.page);
    if answer.shown.is_none() {
        answer.error.get_or_insert_with(|| NOT_READY.to_owned());
    }
    Answer::json(&answer)
}

pub(crate) fn of_view(view: &PageView) -> PageAnswer {
    let shown = view.shown.as_ref().map(|shown| {
        let state = Kind::of(&shown.state);
        let asks = view.asks.as_deref();
        let asks = asks.filter(|_| matches!(state, Kind::NeedsValue | Kind::Left));
        ShownPage {
            state,
            version: shown.version.clone(),
            revision: shown.revision,
            end: shown.end.map(utc),
            text: shown.text.to_string(),
            title: asks.map(|asks| asks.title.clone()),
            questions: asks.map(|asks| asks.questions.clone()).unwrap_or_default(),
        }
    });
    PageAnswer {
        program: PROGRAM.to_owned(),
        page: view.name.clone(),
        shown,
        error: view.error.clone(),
    }
}

/// The names of the questions of a page that no line of its template uses.
fn no_use(asks: Option<&Asks>) -> Vec<String> {
    let questions = asks.map_or(&[][..], |asks| asks.questions.as_slice());
    let unused = questions.iter().filter(|question| question.uses.is_empty());
    unused.map(|question| question.name.clone()).collect()
}

fn folder_answer(shared: &Shared) -> FolderAnswer {
    let status = (shared.sources.status)();
    let snapshot = shared.sources.published.snapshot();
    // The pages of answers are not named here: their names are values. Those with an
    // error are counted for the page of their list.
    let mut answer_errors: HashMap<&str, usize> = HashMap::new();
    for view in snapshot.pages() {
        let broken = view
            .shown
            .as_ref()
            .is_some_and(|shown| matches!(shown.state, State::Broken(_)));
        if let Some(list) = view.of_list.as_deref().filter(|_| broken) {
            *answer_errors.entry(list).or_default() += 1;
        }
    }
    let pages = status
        .pages
        .into_iter()
        .map(|spec| {
            let view = snapshot.page(&spec.name);
            let shown = view.and_then(|view| view.shown.as_ref());
            PageStatus {
                state: shown.map(|shown| Kind::of(&shown.state)),
                end: shown.and_then(|shown| shown.end).map(utc),
                error: view.and_then(|view| view.error.clone()),
                answer_errors: answer_errors
                    .get(spec.name.as_str())
                    .map_or(0, |count| *count),
                no_use: no_use(view.and_then(|view| view.asks.as_deref())),
                page: spec.name,
                template: spec.template,
            }
        })
        .collect();
    FolderAnswer {
        program: PROGRAM.to_owned(),
        revision: snapshot.revision(),
        pages,
        refused: status
            .refused
            .into_iter()
            .map(|(name, why)| RefusedPage { name, why })
            .collect(),
        limit: status.limit,
        kept: status
            .kept
            .into_iter()
            .map(|kept| KeptText {
                page: kept.page,
                file: Some(kept.file).filter(|file| serde_json::to_value(file).is_ok()),
                at: utc(kept.at),
                bytes: kept.bytes,
            })
            .collect(),
        add_to_ignore: status.add_to_ignore,
        faults: status.faults,
        watching_off: match status.watching {
            Watching::On => None,
            Watching::Off(why) => Some(why),
        },
        gone: status.gone,
        allow_net: status.allow_net,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A connection that takes at most `most` bytes of a write, and gives `error` for each
    /// second write.
    struct Busy {
        taken: Vec<u8>,
        calls: usize,
        most: usize,
        error: i32,
    }

    impl Write for Busy {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            if self.calls % 2 == 1 {
                return Err(std::io::Error::from_raw_os_error(self.error));
            }
            let taken = bytes.len().min(self.most);
            self.taken.extend_from_slice(&bytes[..taken]);
            Ok(taken)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_system_with_no_memory_for_the_network_only_delays_an_answer() {
        let body: Vec<u8> = (0..=250).cycle().take(40_000).collect();
        let sent = |error, time| {
            let mut busy = Busy {
                taken: Vec::new(),
                calls: 0,
                most: 10_000,
                error,
            };
            let deadline = Instant::now() + time;
            let whole = send(&mut busy, &body, deadline, &AtomicBool::new(false));
            (whole, busy.taken == body)
        };

        assert_eq!(sent(NO_MEMORY, Duration::from_secs(10)), (true, true));
        // The controls: the time still ends it, and another error ends it at once.
        assert_eq!(sent(NO_MEMORY, Duration::ZERO), (false, false));
        assert_eq!(sent(9, Duration::from_secs(10)), (false, false));
    }

    #[test]
    fn each_failed_accept_is_followed_by_a_pause() {
        let stopping = AtomicBool::new(false);
        let (mut calls, mut pauses) = (0, 0);

        accept_loop(
            || {
                calls += 1;
                // The third failure comes with the stop.
                stopping.store(calls == 3, Ordering::SeqCst);
                Err(std::io::Error::other("too many open files"))
            },
            &stopping,
            || pauses += 1,
            |_| panic!("a failed accept gave a connection"),
        );

        assert_eq!((calls, pauses), (3, 3));
    }
}
