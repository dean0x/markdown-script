//! The one thread of a live folder that makes its pages current.
//!
//! All changes go through its queue: a value, files, the time, the yes, the list of
//! pages, the end of a compile and the stop. It takes all changes that wait as one new
//! revision, and it never waits for a source or for a compile. A page is the unit: a
//! page that waits for a value keeps its text and its end, and the others go on.
//!
//! Compiles run in [`MAX_COMPILES_OF_FOLDER`] threads of the folder, at most
//! [`MAX_COMPILES`] at one time in the program ([`Permits`]), so one folder can not
//! take all of them.
//!
//! The order of a publish: make the text, drop a result that is older than the newest
//! one of its page or that read a file that changed during its rounds, give the text to
//! the writer, switch the snapshot, wake the waiters.
//! A writer that can not take a page yet answers "later": the page shows what its file
//! has, and the writer says when it can take it.
//! A page with one question has a page for each answer and a list page (`family`):
//! those are shown together at the end of a round. A reader can ask for a page with its
//! answers, which is made on demand and written to no file (`demand`).
//!
//! A template with an error keeps its last good page for one second: a person or an
//! agent often saves a file in two steps.
//!
//! A bad page harms no other one. A panic, caught by the [`Guard`] of the host, breaks
//! that page only. A compile that ends the whole program leaves a note on disk, so the
//! next start does not make the same compile again.
//!
//! Locks: those of the job queue, of the permits, of the notes, of the snapshot switch,
//! of the files ([`crate::snapshot`]) and of the values. No thread holds two of them at
//! one time, and none is held during a compile or a send. The lock of the values is held
//! while a value file is written or removed, with no sync, and while the yes is read; no
//! other one is held during a write. The pages belong to the publisher thread alone and
//! have no lock.
//!
//! No error and no `Debug` shows the text of a page or a value.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use mds::{
    CompileResult, CompiledOutput, Date, DeclaredCache, EntrySends, MdsError, OnFault, Request,
    RequestId, RuntimeHeader,
};
use mds_fetch::Driver;

use crate::history::{History, UsedValue};
use crate::jobs::{entry_of, Finished, Jobs, Round, Work};
use crate::notes::{Earlier, Hashed, Notes};
use crate::notice::page_text;
use crate::page::{
    has_ended, local_files_end, new_day_at, Body, Broken, Cause, Compiled, Good, Held,
    Kept as OldText, PageValue, Refused, Source, State, CRASH_CODE,
};
use crate::policy::folder_policy;
use crate::question::asks_of;
use crate::refresh::{
    same, Change, Clock, Form, Given, Holding, Mark, Outcome, StartError, ValueError, Values,
};
use crate::secrets::Needed;
use crate::snapshot::{Asks, Files, PageView, Published, Shown, Sights, Snapshot, Watched};
use crate::state::LiveFolder;
use crate::store::is_demand;
use crate::text::safe_inline;
use crate::trust::{self, Check, Grant, OnDisk};

mod demand;
mod family;

use self::demand::{Demand, Shelf, Wanted};
use self::family::{AnswerOf, Asked, Family, Listing};

pub use self::demand::{Answered, Unanswered, LEASE_AFTER, MAX_ON_DEMAND, MAX_QUEUED_REQUESTS};
pub use crate::jobs::{Guard, Permits, MAX_COMPILES, MAX_COMPILES_OF_FOLDER, MAX_DEMAND_COMPILES};

/// The error of a page whose compile ended the program.
const CRASHED: &str = "The program stopped while it made this page. The page waits until its \
                       template or a file that it reads changes.";
/// The most values that one page asks for in its rounds.
const MAX_ANSWERS: usize = 128;
/// The most changes that one revision takes from the queue.
const MAX_BATCH: usize = 4096;
/// The longest sleep of the publisher: a computer that slept shows it at its next wake.
const NAP: Duration = Duration::from_secs(1);
const SHORTEST_NAP: Duration = Duration::from_millis(10);
/// A check older than this is made again before a page that decides shows it beside a
/// value that changed.
const CHECK_AGE: Duration = Duration::from_secs(10);
/// The end that the local files give a page, and when they are read again: 80 percent
/// of it.
const LOCAL_LIFETIME: Duration = Duration::from_secs(10 * 60);
const LOCAL_AGAIN: Duration = Duration::from_secs(8 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// The first try after a write that the writer refused, or after a compile that could not
/// start, and the longest wait.
const FIRST_RETRY: Duration = Duration::from_secs(5);
const LONGEST_RETRY: Duration = Duration::from_secs(5 * 60);
/// The next try of a page that the writer takes later, if it says nothing.
const LATER_AGAIN: Duration = Duration::from_secs(30);
/// The longest wait of a stop for the pages that the writer takes later.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// How long a good page stays when its template gets an error.
const ERROR_HOLD: Duration = Duration::from_secs(1);

/// Why the writer did not take a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteRefused {
    /// The text is one line for status.
    Failed(String),
    /// The writer can not take the page yet, and it says when it can: no error.
    Later,
}

/// What a writer calls with the names of the pages that it answered later and can take
/// now.
pub type Ready = Box<dyn Fn(Vec<String>) + Send + Sync>;

/// Who writes the files of the live folder. Each call comes from the publisher thread.
pub trait PageWriter: Send + Sync + 'static {
    /// Make `text` the file of the page `page`.
    ///
    /// # Errors
    ///
    /// [`WriteRefused`]; the file then stays, and the publisher tries again later.
    fn write(&self, page: &str, text: &str) -> Result<(), WriteRefused>;

    /// Whether the folder holds a file of the page that this program wrote, also in an
    /// earlier run.
    fn holds(&self, page: &str) -> bool;

    /// Whether a reader can take the file at the name of the page for a live page, also
    /// one that this program has no record of: a stop that does not write it names it. A
    /// file of a person never said that it is current.
    fn shows_a_live_page(&self, page: &str) -> bool {
        self.holds(page)
    }

    /// Keep, for a later run, the text that the page shows when it has to wait for a
    /// yes, with the time of its values; `None` forgets it. It needs no sync: a crash or
    /// a kill can lose it, and it must never give a part of it.
    fn set_last_text(&self, _page: &str, _text: Option<(&str, SystemTime)>) {}

    /// The text that an earlier run kept for the page.
    fn last_text(&self, _page: &str) -> Option<(String, SystemTime)> {
        None
    }

    /// The names of the answer pages of the page `page` that the folder holds, also from
    /// an earlier run. Only answer pages: not another page whose name is below `page`.
    fn answers_of(&self, page: &str) -> Vec<String>;

    /// The folder has the page no more.
    ///
    /// # Errors
    ///
    /// [`WriteRefused`].
    fn remove(&self, page: &str) -> Result<(), WriteRefused>;

    /// Called once at the start: the writer keeps `ready` for the pages that it answers
    /// later.
    fn on_ready(&self, _ready: Ready) {}

    /// Wait, at most `limit`, while the writer still looks at one of `pages`, which it
    /// answered later.
    fn await_later(&self, _pages: &[String], _limit: Duration) {}
}

/// Which way the clock of the computer jumped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jump {
    /// Also after a sleep.
    Forward,
    Back,
}

/// One page of the folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageSpec {
    pub name: String,
    /// The path of the template below the live folder, with `/`.
    pub template: String,
}

/// What the publisher takes from its host.
pub struct Host {
    pub clock: Arc<dyn Clock>,
    pub writer: Arc<dyn PageWriter>,
    pub guard: Arc<dyn Guard>,
    pub permits: Arc<Permits>,
    /// The port of this program, which is never a source.
    pub own_port: u16,
}

// ── The pages ───────────────────────────────────────────────────────────────

enum Event {
    Pages(Vec<PageSpec>),
    Files(Vec<PathBuf>),
    Grant(Box<Grant>),
    /// Look at the secrets that the pages send.
    Secrets,
    WriteAgain(Vec<String>),
    Wake,
    Pause(bool),
    Recheck(Jump),
    Landed(RequestId, Result<Outcome, ValueError>),
    Compiled(Box<Finished>),
    Settle(Sender<()>),
    Ask(Box<Wanted>),
    /// A reader of an answer on demand left, at this moment of the monotonic clock.
    Released(String, Instant),
    Stop(Sender<Stopped>),
}

/// What a stop did: the pages that got no stop text, and whether one page got it.
struct Stopped {
    not_written: Vec<String>,
    told: bool,
}

impl From<Finished> for Event {
    fn from(finished: Finished) -> Self {
        Self::Compiled(Box::new(finished))
    }
}

/// A value of the last compile, as the compile got it.
struct Used {
    id: RequestId,
    source: Source,
    given: Given,
    /// The source gave another value before the end of this one, so it is not late: at
    /// that end the text waits for the sources of the new text.
    replaced: bool,
}

/// The last good compile of a page.
struct Kept {
    result: Box<CompileResult>,
    header: RuntimeHeader,
    day: Date,
    local_read: SystemTime,
    used: Vec<Used>,
    /// The local files are read again for a new compile.
    read_again: bool,
}

impl Kept {
    /// The last read of the local files ends this page, so they are read again before.
    fn ends_with_its_files(&self) -> bool {
        self.result.decides
            && local_files_end(
                read_local(&self.result),
                !self.used.is_empty(),
                self.result.read_today,
            )
    }
}

/// Whether the compile read local data besides its template.
fn read_local(result: &CompileResult) -> bool {
    !result.dependencies.is_empty()
        || !result.pages.is_empty()
        || !result.dependency_dirs.is_empty()
}

/// A value that the page needs and that is not there.
struct Absent {
    id: RequestId,
    source: Source,
    error: ValueError,
    since: SystemTime,
}

/// What the state of a page is made from.
enum Basis {
    Nothing,
    Compiled(Box<Kept>),
    Missing(Vec<Absent>, RuntimeHeader),
    /// A page that needs a yes or answers, has an error, or whose name left its list.
    Fixed(State),
    /// A page with one question: the list of its answer pages.
    List(Box<Listing>),
}

impl Basis {
    /// The values that the text was made of.
    fn used(&self) -> &[Used] {
        match self {
            Self::Compiled(kept) => &kept.used,
            Self::List(listing) => &listing.used,
            Self::Nothing | Self::Missing(..) | Self::Fixed(_) => &[],
        }
    }
}

/// Another value of a page that decides changed, so its next text shows no older value
/// beside it.
struct Recheck {
    /// A value that was checked before this moment is checked again first.
    before: SystemTime,
    /// But not the values that changed: their answer is the new one, also when its request
    /// started long ago.
    changed: HashSet<RequestId>,
}

/// The rounds of one compile.
struct Drive {
    revision: u64,
    files: Files,
    day: Date,
    header: RuntimeHeader,
    /// The requests of the last round.
    requests: Vec<Request>,
    /// The declared `cache` of each request of all rounds.
    caches: HashMap<RequestId, DeclaredCache>,
    values: HashMap<RequestId, (Source, Given)>,
    /// The values whose send this page waits for.
    waiting: HashSet<RequestId>,
    /// The older values that this drive checked again, each one at most one time.
    rechecked: HashSet<RequestId>,
    /// The paths that changed since the drive started: what a round that still runs reads
    /// is known at its end.
    changed: BTreeSet<PathBuf>,
}

impl Drive {
    /// The sources that the drive waits for, each one time.
    fn waited(&self) -> Vec<Source> {
        let mut sources: Vec<Source> = Vec::new();
        let requests = self.requests.iter();
        for request in requests.filter(|request| self.waiting.contains(&request.id())) {
            let source = source_of(request);
            if !sources.iter().any(|known| same_source(known, &source)) {
                sources.push(source);
            }
        }
        sources
    }
}

/// An error that the page does not say yet: its last good text stays until `at`.
struct Unsaid {
    at: SystemTime,
    state: State,
    error: String,
}

/// The compiles of a page that could not start, in a row. A compile that starts ends it.
struct Unstarted {
    /// The next try; `None` once a compile is queued.
    at: Option<SystemTime>,
    /// The wait before that try.
    delay: Duration,
    error: String,
}

struct Retry {
    at: SystemTime,
    /// The wait after the last failed write; zero when none failed.
    delay: Duration,
}

struct Page {
    template: String,
    /// A new compile is due.
    dirty: bool,
    /// Its compile ended the program: it is not made until one of these files changes.
    blocked: Option<Vec<Hashed>>,
    /// It can be the page whose compile ended the program, so it is compiled alone.
    suspect: bool,
    /// The files that the last good compile read.
    read: Vec<String>,
    /// What the last round read or looked for, in each state of the page.
    sights: Sights,
    /// The last round could not read a file, or passed a limit: a file that the page did
    /// not read can be the cause.
    any_change_helps: bool,
    /// The revision of the newest result.
    landed: u64,
    drive: Option<Drive>,
    /// The values that the next compile checks again before its text.
    recheck: Option<Recheck>,
    basis: Basis,
    /// What the page says now, written or not.
    state: Option<State>,
    /// For a page with questions: what a reader that must answer is told.
    asks: Option<Arc<Asks>>,
    shown: Option<Shown>,
    /// Of a page with no file that can never have a text: what its readers get.
    no_file: Option<Shown>,
    /// A secret opened a value of the shown text.
    opened_shown: bool,
    error: Option<String>,
    unsaid: Option<Unsaid>,
    unstarted: Option<Unstarted>,
    refused: Option<String>,
    retry: Option<Retry>,
    /// The file is to be written, also with the shown text.
    unwritten: bool,
    /// The writer answered the last write with "later".
    later: bool,
    /// When the state can change with no word from anywhere.
    next: Option<SystemTime>,
    sends: Vec<EntrySends>,
    /// A secret opens a value of the page ([`Grant::secret_page`]): of its text nothing
    /// is kept, and of its errors only the code and the line are said.
    secret: bool,
    /// The text that the page shows when it has to wait for a yes, with the time of its
    /// values.
    last: Option<(Body, SystemTime)>,
    /// The time of that text as the writer has it for a later run.
    saved: Option<SystemTime>,
    /// The writer can have a text of the page on the disk, also one of an earlier run.
    may_be_kept: bool,
    /// Since when each value was not there.
    missing: HashMap<RequestId, SystemTime>,
    /// The values that the last compile got when it ended with an error: a new answer
    /// of one can make the page good again.
    failed_with: HashSet<RequestId>,
    /// The values that this run checked before the first text.
    checked: HashSet<RequestId>,
    /// The page is the page of one answer.
    answer: Option<AnswerOf>,
    /// The page has a list, or had one and its answer pages are still there.
    family: Option<Family>,
    /// The page is an answer on demand.
    demand: Option<Demand>,
    /// The template had a question at its last compile; `None` before the first one.
    has_ask: Option<bool>,
    /// The page is compiled. Without it, it is only listed until a reader asks for it.
    awake: bool,
}

impl Page {
    fn new(template: String) -> Self {
        Self {
            template,
            dirty: true,
            blocked: None,
            suspect: false,
            read: Vec::new(),
            sights: Sights::default(),
            any_change_helps: false,
            landed: 0,
            drive: None,
            recheck: None,
            basis: Basis::Nothing,
            state: None,
            asks: None,
            shown: None,
            no_file: None,
            opened_shown: false,
            error: None,
            unsaid: None,
            unstarted: None,
            refused: None,
            retry: None,
            unwritten: false,
            later: false,
            next: None,
            sends: Vec::new(),
            secret: false,
            last: None,
            saved: None,
            may_be_kept: true,
            missing: HashMap::new(),
            failed_with: HashSet::new(),
            checked: HashSet::new(),
            answer: None,
            family: None,
            demand: None,
            has_ask: None,
            awake: true,
        }
    }

    /// The answers that its compile gets.
    fn answers(&self) -> Vec<(String, String)> {
        match (&self.demand, &self.answer) {
            (Some(demand), _) => demand.answers.clone(),
            (None, answer) => answer.iter().map(AnswerOf::answer).collect(),
        }
    }

    /// The name under which a reader knows the page with the key `key`.
    fn name_of<'a>(&'a self, key: &'a str) -> &'a str {
        self.demand.as_ref().map_or(key, |demand| &demand.of)
    }

    fn view(&self, name: &str) -> PageView {
        PageView {
            name: name.to_owned(),
            shown: self.shown.clone(),
            no_file: self.no_file.clone(),
            // An error that the page had stays before the fault of a compile.
            error: self
                .refused
                .clone()
                .or_else(|| self.error.clone())
                .or_else(|| Some(self.unstarted.as_ref()?.error.clone())),
            of_list: self.answer.as_ref().map(|answer| answer.list.clone()),
            asks: self.asks.clone(),
        }
    }

    /// Take whether the page is a secret page. When it starts to be one, the text that it
    /// kept goes, here and with its writer. When it stops to be one, all that it was made
    /// of goes: the page keeps a text again from now on, and no text that a secret opened
    /// may be it. `true`: it stops, so it has a new state to say.
    fn take_secret(
        &mut self,
        secret: bool,
        name: &str,
        now: SystemTime,
        writer: &dyn PageWriter,
    ) -> bool {
        let stops = self.secret && !secret;
        if secret && !self.secret {
            (self.last, self.saved, self.may_be_kept) = (None, None, false);
            writer.set_last_text(name, None);
        }
        if stops {
            // Until a result lands, the page says that its source has no answer yet.
            let source = self.sends.first().map(|sends| Source {
                name: sends.entry.clone(),
                origin: sends.origin.clone(),
            });
            self.basis = source.map_or(Basis::Nothing, |source| {
                let cause = Cause::not_yet(&source, now);
                Basis::Fixed(State::NoAnswer { cause })
            });
            (self.state, self.asks) = (None, None);
            self.failed_with.clear();
            self.missing.clear();
        }
        self.secret = secret;
        stops
    }

    /// Give the readers `state` although the file does not take it now: when their text
    /// is one that a secret opened and the page is no secret page any more, or when the
    /// state holds no value and the page is a secret page or their text was so opened.
    /// That text leaves them at once. The file is still to be written. `true`: they have
    /// another text now.
    fn withdraw(&mut self, state: &State, text: &str, revision: u64) -> bool {
        let holds_a_value = matches!(state, State::Now { .. } | State::Old { .. });
        // A new value of a secret page waits for the file, as each other value does.
        let waits = holds_a_value && (self.secret || !self.opened_shown);
        let theirs = self.shown.as_ref();
        if waits
            || !(self.secret || self.opened_shown)
            || theirs.is_some_and(|shown| *shown.text == *text)
        {
            return false;
        }
        self.shown = Some(Shown {
            text: text.into(),
            version: state.version(),
            end: end_of(state),
            state: state.clone(),
            revision,
        });
        self.opened_shown = false;
        // The file holds another text than the readers have.
        self.unwritten = true;
        true
    }

    /// Drop the rounds of the page and make it again: no result of an older round counts.
    fn start_again(&mut self, revision: u64) {
        (self.drive, self.dirty, self.landed) = (None, true, revision);
    }

    /// Whether a change of `changed` can give the page of the template at `entry` another
    /// result.
    fn sees<'a>(&self, entry: &Path, changed: impl IntoIterator<Item = &'a PathBuf>) -> bool {
        changed
            .into_iter()
            .any(|path| entry.starts_with(path) || self.sights.sees(path))
    }

    /// The last result of the page is a page with no error.
    fn is_good(&self) -> bool {
        matches!(self.basis, Basis::Compiled(_) | Basis::List(_))
    }

    /// The values `changed` of a page that decides have a new answer at `now`.
    fn check_others(&mut self, changed: &[RequestId], now: SystemTime) {
        let Some(before) = now.checked_sub(CHECK_AGE) else {
            return;
        };
        let mut all = self.recheck.take().map_or_else(HashSet::new, |r| r.changed);
        all.extend(changed);
        self.recheck = Some(Recheck {
            before,
            changed: all,
        });
    }

    /// Take the result of `revision` as the newest one.
    fn take_result(&mut self, revision: u64) {
        self.drive.take_if(|drive| drive.revision == revision);
        self.recheck = None;
        self.checked.clear();
        self.failed_with.clear();
        self.unsaid = None;
        self.landed = revision;
    }

    /// An answer page and a list page stop as each page that decides.
    fn of_a_list(&self) -> bool {
        self.answer.is_some() || self.family.is_some()
    }

    fn decides(&self) -> bool {
        self.of_a_list()
            || matches!(&self.basis, Basis::Compiled(kept) if kept.result.decides)
            || self.shown.as_ref().is_some_and(|shown| shown.end.is_some())
    }

    /// The day that the written text shows.
    fn shown_day(&self) -> Option<Date> {
        match &self.shown.as_ref()?.state {
            State::Now {
                good: Good::Confirmed(confirmed),
                ..
            } => Some(confirmed.day),
            _ => None,
        }
    }
}

/// The policy and the yes that compiles work under now.
struct Rights {
    mark: Mark,
    driver: Arc<Driver>,
    grant: Arc<Grant>,
}

fn permit(values: &Values, grant: Grant, own_port: u16) -> Result<Rights, StartError> {
    let grant = grant.with_secrets(values.folder());
    let policy =
        folder_policy(&grant, own_port).map_err(|refused| StartError::Policy(refused.0))?;
    let rights = values
        .permit(grant.clone(), policy)
        .map_err(StartError::Sender)?;
    Ok(Rights {
        mark: rights.mark,
        driver: Arc::new(rights.driver),
        grant: Arc::new(grant),
    })
}

/// A grant of one run with no origin: it permits nothing, and it does not change.
fn no_grant() -> Option<Grant> {
    Grant::for_run(&[], &[]).ok()
}

struct Core {
    folder: Arc<LiveFolder>,
    values: Values,
    host: Host,
    rights: Rights,
    files: Files,
    revision: u64,
    /// The revision of the newest change of files.
    changed_at: u64,
    day: Option<Date>,
    /// The first list of pages came.
    listed: bool,
    pages: BTreeMap<String, Page>,
    views: BTreeMap<String, Arc<PageView>>,
    published: Arc<Published>,
    jobs: Arc<Jobs>,
    notes: Arc<Notes>,
    /// The records of changes; `None` for a reader that writes nothing.
    history: Option<History>,
    /// What earlier runs say about pages that are not listed yet.
    earlier: HashMap<String, Earlier>,
    /// The list pages that this round makes.
    relist: BTreeSet<String>,
    /// The pages whose show waits for the end of the round.
    unshown: BTreeSet<String>,
    shelf: Shelf,
    /// The pages changed since the files last learned them.
    relive: bool,
    /// The rounds that are queued or run.
    outstanding: usize,
    settles: Vec<Sender<()>>,
    /// The values know of another yes than the publisher.
    stale: bool,
    /// The folder is not there: no compile, no send and no write.
    paused: bool,
    /// The values need more requests than the folder may send, for the status.
    too_many: Arc<AtomicBool>,
    /// Only the pages that readers ask for are compiled, and a page with a question gets
    /// no page for each answer.
    asked_only: bool,
}

impl Core {
    fn now(&self) -> SystemTime {
        self.host.clock.wall()
    }

    /// `None`: a clock before 1970 or after 9999, and then no page is compiled.
    fn today(&self) -> Option<Date> {
        Date::of_time(self.now())
    }

    /// Take changes until the stop.
    fn work(mut self, events: &Receiver<Event>) {
        let mut nap = NAP;
        loop {
            let first = match events.recv_timeout(nap) {
                Ok(event) => Some(event),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            self.revision += 1;
            let more = events.try_iter().take(MAX_BATCH);
            for event in first.into_iter().chain(more) {
                if let Event::Stop(reply) = event {
                    let stopped = self.stop();
                    // The caller of the stop waits for no drop of the values.
                    let _ = reply.send(stopped);
                    return;
                }
                self.apply(event);
            }
            let mut next_due = None;
            if !self.paused {
                next_due = self.timers();
                if std::mem::take(&mut self.stale) {
                    self.take_grant_again();
                }
                self.dispatch();
                self.flush();
            }
            // After the lists of this round; a new answer is compiled at once.
            if self.resolve() && !self.paused {
                self.dispatch();
                self.flush();
            }
            if self.outstanding == 0 {
                for settle in self.settles.drain(..) {
                    let _ = settle.send(());
                }
            }
            nap = if self.paused { NAP } else { self.nap(next_due) };
        }
    }

    fn apply(&mut self, event: Event) {
        match event {
            Event::Pages(pages) => self.list(pages),
            Event::Files(changed) => self.changed_files(&changed),
            Event::Grant(grant) => self.regrant(*grant),
            Event::Secrets => {
                if self.rights.grant.look_secrets(&self.folder) == OnDisk::Other {
                    self.regrant((*self.rights.grant).clone());
                }
            }
            Event::WriteAgain(names) => {
                for name in &names {
                    self.write_again(name);
                }
            }
            Event::Wake | Event::Stop(_) => {}
            Event::Pause(paused) => self.pause(paused),
            Event::Recheck(jump) => self.recheck(jump),
            Event::Landed(id, result) => self.landed(id, &result),
            Event::Compiled(finished) => self.compiled(*finished),
            Event::Settle(reply) => self.settles.push(reply),
            Event::Ask(wanted) => self.want(*wanted),
            Event::Released(key, at) => self.released(&key, at),
        }
    }

    /// Stop all work on the pages, or go on: each page is then made again.
    fn pause(&mut self, paused: bool) {
        self.paused = paused;
        if !paused {
            self.read_all_again();
        }
    }

    /// The clock of the computer jumped, or it slept: each page is made again from the
    /// files. After a jump forward the timers ask for the values that are due. A clock
    /// that went back says nothing of the age of a value, so each one is checked.
    fn recheck(&mut self, jump: Jump) {
        if jump == Jump::Back {
            for id in self.values.named_ids() {
                self.start_refresh(id);
            }
        }
        self.read_all_again();
    }

    /// Ask for a new value of `id`. A send that can not go now is tried by a later turn.
    fn start_refresh(&mut self, id: RequestId) {
        if matches!(
            self.values.start_refresh(self.rights.mark, id),
            Err(ValueError::Stale)
        ) {
            self.stale = true;
        }
    }

    /// Make each page again, from the files as they are now.
    fn read_all_again(&mut self) {
        self.files = self.files.forgotten();
        for page in self.pages.values_mut() {
            page.drive = None;
            page.unsaid = None;
            page.checked.clear();
            page.dirty = true;
            page.landed = self.revision;
        }
    }

    fn list(&mut self, mut specs: Vec<PageSpec>) {
        self.listed = true;
        self.relive = true;
        // No page takes the key of an answer on demand.
        specs.retain(|spec| !is_demand(&spec.name));
        let names: HashSet<&str> = specs.iter().map(|spec| spec.name.as_str()).collect();
        for name in self.gone(&names) {
            self.remove_page(&name);
        }
        let (mut crashed, mut new) = (Vec::new(), Vec::new());
        for spec in specs {
            if !self.pages.contains_key(&spec.name) {
                // A page that comes back takes no result of the one that left.
                let kept = self.host.writer.last_text(&spec.name);
                let page = Page {
                    landed: self.revision,
                    saved: kept.as_ref().map(|(_, from)| *from),
                    last: kept.map(|(text, from)| (Body(text), from)),
                    awake: !self.asked_only,
                    ..Page::new(spec.template.clone())
                };
                self.pages.insert(spec.name.clone(), page);
                new.push(spec.name.clone());
            }
            let Some(page) = self.pages.get_mut(&spec.name) else {
                continue;
            };
            let moved = page.template != spec.template;
            if moved {
                if page.blocked.take().is_some() {
                    self.notes.release(&spec.name);
                }
                page.template.clone_from(&spec.template);
                // No result of the old template comes back.
                (page.drive, page.dirty, page.landed) = (None, true, self.revision);
                (page.unsaid, page.has_ask) = (None, None);
                self.retemplate(&spec.name, &spec.template);
            }
            if self.adopt_note(&spec.name) {
                crashed.push(spec.name.clone());
            }
            self.keep_view(&spec.name);
        }
        // After all pages are there: an answer page never takes the name of one.
        for name in new {
            self.adopt_written(&name);
        }
        // A name of an answer page can be free or taken now.
        for name in self.lists() {
            self.sync_family(&name);
            self.relist.insert(name);
        }
        self.switch();
        for name in crashed {
            self.render(&name);
        }
    }

    /// Take what the notes of earlier runs say about the page `name`. `true`: its
    /// compile ended the program, and it says so.
    fn adopt_note(&mut self, name: &str) -> bool {
        let earlier = self.earlier.remove(name);
        let now = self.now();
        let Some(page) = self.pages.get_mut(name) else {
            return false;
        };
        match earlier {
            Some(Earlier::Blocked(files)) => {
                // Noted before the look, so that a later change of one shows.
                let watched = self.files.watched();
                for (file, _) in &files {
                    watched.note_now(&self.folder.path().join(file));
                }
                let same = files.iter().any(|(file, _)| *file == page.template);
                if same && !self.notes.changed(&files) {
                    page.blocked = Some(files);
                    page.basis = Basis::Fixed(fixed(CRASH_CODE, now));
                    page.error = Some(CRASHED.to_owned());
                    return true;
                }
                self.notes.release(name);
            }
            Some(Earlier::Suspect(files)) => {
                page.suspect = true;
                page.read = files
                    .into_iter()
                    .map(|(file, _)| file)
                    .filter(|file| *file != page.template)
                    .collect();
            }
            None => {}
        }
        false
    }

    /// Make the pages again that can see the change. The rounds of a page go on until
    /// one of them read a changed file: a result that did is never shown.
    fn changed_files(&mut self, changed: &[PathBuf]) {
        self.files = self.files.without(changed);
        self.changed_at = self.revision;
        for (name, page) in &mut self.pages {
            if let Some(answer) = &mut page.answer {
                answer.asked_again = false;
            }
            if let Some(files) = &page.blocked {
                if self.notes.changed(files) {
                    (page.blocked, page.dirty) = (None, true);
                    self.notes.release(name);
                }
                continue;
            }
            // A compile that could not start read nothing, and one that could not read a
            // file or passed a limit can end well after a change of any file.
            page.dirty |= page.unstarted.is_some() || page.drive.is_none() && page.any_change_helps;
            let entry = entry_of(self.folder.path(), &page.template);
            let seen = page.sees(&entry, changed);
            match &mut page.drive {
                // A page that has had no round is due already.
                None => page.dirty |= seen,
                // A round of the drive is back, and it read a changed file.
                Some(drive) if seen && !drive.requests.is_empty() => {
                    page.start_again(self.revision);
                }
                // The first round did not start: nothing is read yet, and the round of
                // the new files takes its place.
                Some(drive) if drive.requests.is_empty() && self.jobs.is_waiting(name) => {
                    page.dirty = true;
                }
                Some(drive) => drive.changed.extend(changed.iter().cloned()),
            }
        }
    }

    /// Work under the stored yes of now. A folder that is not there, or a yes that can
    /// not be read now, waits for a later turn.
    fn take_grant_again(&mut self) {
        if self.folder.identity_now().as_deref() != Some(self.folder.identity()) {
            return;
        }
        // A run keeps its list; only its secrets can be other now.
        if self.rights.grant.has_run_list() {
            return self.regrant((*self.rights.grant).clone());
        }
        if let Ok(grant) = Grant::read(&self.folder) {
            self.regrant(grant);
        }
    }

    /// Work under `grant` from now on. A page that it does not cover says so at once.
    fn regrant(&mut self, grant: Grant) {
        let port = self.host.own_port;
        let rights = permit(&self.values, grant, port).or_else(|refused| {
            // Such a yes permits nothing.
            permit(&self.values, no_grant().ok_or(refused)?, port)
        });
        // With no new rights the old mark stays, and each value is stale.
        let Ok(rights) = rights else { return };
        self.rights = rights;
        let now = self.now();
        let names: Vec<String> = self.pages.keys().cloned().collect();
        for name in names {
            let Some(page) = self.pages.get_mut(&name) else {
                continue;
            };
            // A name that left shows no value, so no yes is for it.
            if page
                .answer
                .as_ref()
                .is_some_and(|answer| answer.left.is_some())
            {
                continue;
            }
            page.drive = None;
            page.unsaid = None;
            page.checked.clear();
            page.dirty = true;
            page.landed = self.revision;
            let secret = self.rights.grant.secret_page(&page.sends);
            let stops = page.take_secret(secret, &name, now, &*self.host.writer);
            let verdict = match self.rights.grant.check(&page.sends, port) {
                Check::Allowed => match self.rights.grant.missing_secrets(&page.sends) {
                    Some(needed) if !needed.is_empty() => needs_secret(needed),
                    _ => {
                        if stops {
                            self.render(&name);
                        }
                        continue;
                    }
                },
                Check::Needs(needs) => uncovered(&self.rights.grant, &needs),
                Check::Refused(refused) => not_sendable(&refused, now),
            };
            (page.basis, page.error) = (Basis::Fixed(verdict.0), Some(verdict.1));
            self.render(&name);
        }
    }

    /// Queue the next compile of each page that is due for one.
    fn dispatch(&mut self) {
        // Before the first compile that could read the file of a new page.
        if std::mem::take(&mut self.relive) {
            let files = self.pages.iter().filter(|(_, page)| page.demand.is_none());
            self.files.set_live(files.map(|(name, _)| name));
        }
        let Some(day) = self.today() else { return };
        let mut due: Vec<(&String, &mut Page)> = self
            .pages
            .iter_mut()
            .filter(|(_, page)| page.awake && page.dirty && page.blocked.is_none())
            .filter(|(_, page)| {
                page.answer
                    .as_ref()
                    .is_none_or(|answer| answer.left.is_none())
            })
            .collect();
        // A suspect is queued before the others, which then wait for it.
        due.sort_by_key(|(_, page)| !page.suspect);
        // A page whose compile could not start is made with the files of this moment.
        if due.iter().any(|(_, page)| page.unstarted.is_some()) {
            self.files = self.files.forgotten();
        }
        for (name, page) in due {
            page.dirty = false;
            if let Some(unstarted) = &mut page.unstarted {
                unstarted.at = None;
            }
            let drive = Drive {
                revision: self.revision,
                files: self.files.clone(),
                day,
                header: RuntimeHeader::default(),
                requests: Vec::new(),
                caches: HashMap::new(),
                values: HashMap::new(),
                waiting: HashSet::new(),
                rechecked: HashSet::new(),
                changed: BTreeSet::new(),
            };
            let work = work_of(
                name,
                page,
                &drive,
                &self.rights,
                &self.folder,
                self.host.own_port,
            );
            page.drive = Some(drive);
            if self.jobs.push(work) {
                self.outstanding += 1;
            }
        }
    }

    /// Ask for the values of the last round of `name`, and go on when all are there.
    fn ask(&mut self, name: &str) {
        let now = self.now();
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        let Some(drive) = page.drive.as_mut() else {
            return;
        };
        drive.waiting.clear();
        let mut absent = Vec::new();
        for request in &drive.requests {
            let id = request.id();
            if drive.values.contains_key(&id) {
                continue;
            }
            let source = source_of(request);
            match self.values.ask(self.rights.mark, name, request) {
                Ok(Ok(given)) => {
                    // The first text waits for a check of a value past its end.
                    let unchecked = !matches!(page.basis, Basis::Compiled(_))
                        && given.past_end
                        && given.fault.is_none()
                        && page.checked.insert(id);
                    // A page that decides never shows one new value beside older ones.
                    let older = page.recheck.as_ref().is_some_and(|recheck| {
                        given.checked < recheck.before && !recheck.changed.contains(&id)
                    }) && drive.rechecked.insert(id);
                    // A value that can not be sent now keeps the end that it has.
                    if (unchecked || older)
                        && self.values.start_refresh(self.rights.mark, id).is_ok()
                    {
                        drive.waiting.insert(id);
                        continue;
                    }
                    page.missing.remove(&id);
                    drive.values.insert(id, (source, given));
                }
                Ok(Err(_pending)) => {
                    drive.waiting.insert(id);
                }
                Err(ValueError::Stale) => {
                    self.stale = true;
                    return;
                }
                Err(error) => match kept_value(&self.values, self.rights.mark, &page.basis, id) {
                    Some(given) => {
                        page.missing.remove(&id);
                        drive.values.insert(id, (source, given));
                    }
                    None => absent.push(Absent {
                        id,
                        source,
                        error,
                        since: *page.missing.entry(id).or_insert(now),
                    }),
                },
            }
        }
        if !drive.waiting.is_empty() {
            // An end that passed before this request names its source from now on.
            if page.basis.used().iter().any(|used| used.replaced) {
                self.render(name);
            }
            return;
        }
        let (revision, header) = (drive.revision, drive.header);
        if !absent.is_empty() {
            let error = absent
                .iter()
                .map(|value| {
                    let source = safe_inline(&value.source.name);
                    format!("{source}: {}", value.error)
                })
                .collect::<Vec<_>>()
                .join("; ");
            self.land(name, revision, Basis::Missing(absent, header), Some(error));
        } else if drive.values.len() > MAX_ANSWERS {
            let broken = fixed("mds::resource_limit", now);
            let error = "the page asks for too many values".to_owned();
            self.land(name, revision, Basis::Fixed(broken), Some(error));
        } else if let Some(drive) = &page.drive {
            let work = work_of(
                name,
                page,
                drive,
                &self.rights,
                &self.folder,
                self.host.own_port,
            );
            if self.jobs.push(work) {
                self.outstanding += 1;
            }
        }
    }

    fn compiled(&mut self, finished: Finished) {
        self.outstanding = self.outstanding.saturating_sub(1);
        let now = self.now();
        let Finished {
            page: name,
            revision,
            mark,
            files,
            day,
            values,
            template,
            header,
            outline,
            list_entry,
            mut sights,
            sends,
            round,
        } = finished;
        let name = name.as_str();
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        // A page that compiles, or that has another fault, asks no question now.
        if matches!(round, Round::Done(_))
            || matches!(&round, Round::Failed(error) if !matches!(error, MdsError::Ask { .. }))
        {
            page.asks = None;
        }
        // A compile that is over did not end the program.
        if page.suspect && matches!(round, Round::Done(_) | Round::Failed(_) | Round::Panicked) {
            page.suspect = false;
            self.notes.release(name);
        }
        // A result of an old yes, or older than the newest result of the page.
        if mark != self.rights.mark || revision < page.landed {
            return;
        }
        let current = page
            .drive
            .as_ref()
            .is_some_and(|drive| drive.revision == revision);
        if let Round::Unstarted(why) = &round {
            // A newer compile of the page is on its way, and it says more.
            if current {
                self.not_started(name, revision, why);
            }
            return;
        }
        // A compile that started ends the row of those that could not.
        page.unstarted = None;
        // Of a round that a newer one replaced, no changed paths are kept.
        if !current && self.changed_at > revision {
            return;
        }
        let read: Vec<String> = sights.read.iter().cloned().collect();
        if let Round::Done(result) = &round {
            sights.add_result(result);
        }
        page.sights = sights;
        page.any_change_helps = matches!(
            round,
            Round::Failed(MdsError::Io { .. } | MdsError::ResourceLimit { .. })
        );
        // A file that the round read changed since its drive started: the result can mix
        // an old file with a new one, so the page is made again.
        let entry = entry_of(self.folder.path(), &page.template);
        let drive = page.drive.as_ref().filter(|_| current);
        if drive.is_some_and(|drive| page.sees(&entry, &drive.changed)) {
            return page.start_again(self.revision);
        }
        // A compile that panicked read no header.
        if !matches!(round, Round::Panicked) {
            page.has_ask = Some(header.has_ask);
        }
        if let Some(sends) = sends {
            let secret = self.rights.grant.secret_page(&sends);
            page.sends = sends;
            if page.take_secret(secret, name, now, &*self.host.writer) {
                self.render(name);
            }
        }
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        let (state, error) = match round {
            Round::Missing(requests) => {
                if let Some(drive) = page.drive.as_mut().filter(|_| current) {
                    drive.header = header;
                    let caches = requests
                        .iter()
                        .map(|request| (request.id(), request.declared_cache()));
                    drive.caches.extend(caches);
                    drive.requests = requests;
                    self.ask(name);
                }
                return;
            }
            Round::Done(result) => {
                return self.done(Done {
                    page: name.to_owned(),
                    revision,
                    files,
                    day,
                    values,
                    template,
                    header,
                    result,
                })
            }
            Round::NeedsYes(needs) => {
                if !may_wait_with_text(header) {
                    self.set_text(name, None);
                }
                // A page that waits asks for none of its earlier values.
                if let Err(ValueError::Stale) = self.values.set_uses(mark, name, &[]) {
                    self.stale = true;
                }
                uncovered(&self.rights.grant, &needs)
            }
            Round::NeedsSecret(needed) => {
                // A page that waits asks for none of its earlier values.
                if let Err(ValueError::Stale) = self.values.set_uses(mark, name, &[]) {
                    self.stale = true;
                }
                needs_secret(needed)
            }
            Round::Refused(refused) => not_sendable(&refused, now),
            Round::Failed(ref error @ MdsError::Ask { ref questions, .. })
                if page.demand.is_some() && !questions.is_empty() =>
            {
                let failed_with = values.into_keys().collect();
                return self.not_answered(name, revision, error, questions, &outline, failed_with);
            }
            Round::Failed(MdsError::Ask { questions, .. })
                if page.answer.is_none() && !questions.is_empty() =>
            {
                // A newer compile of the page is on its way.
                if let Some(drive) = page.drive.take_if(|_| current) {
                    page.asks = Some(asks_of(name, &questions, &outline));
                    self.asked(Asked {
                        name: name.to_owned(),
                        revision,
                        files,
                        day,
                        values,
                        caches: drive.caches,
                        read_local: read.iter().any(|key| *key != template),
                        read,
                        list_entry,
                        questions,
                    });
                }
                return;
            }
            Round::Failed(error)
                if matches!(error, MdsError::Ask { .. }) && self.answer_refused(name) =>
            {
                return;
            }
            Round::Failed(error) => {
                let Some(page) = self.pages.get_mut(name) else {
                    return;
                };
                // An answer that came while the compile ran is not in its error.
                page.dirty |= values.iter().any(|(&id, (_, given))| {
                    has_changed(&self.values, self.rights.mark, id, given)
                });
                let broken = Broken::error(&error, &template, now);
                // The message of an error can hold an answer: of a secret page only the
                // code and the line are said, and of an answer on demand only the code.
                let said = if page.secret {
                    let line = broken.line.map(|line| format!(", line {line}"));
                    let line = line.unwrap_or_default();
                    format!("the template has an error: {}{line}", broken.code)
                } else if page.demand.is_some() {
                    format!("the template has an error: {}", broken.code)
                } else {
                    safe_inline(&error)
                };
                let state = State::Broken(broken);
                let failed_with = values.into_keys().collect();
                return self.failed(name, revision, state, said, failed_with);
            }
            Round::Panicked => (
                State::Broken(Broken::panicked(now)),
                "the program could not make this page: an internal error".to_owned(),
            ),
            // Handled above: it says nothing of the page.
            Round::Unstarted(_) => return,
        };
        self.land(name, revision, Basis::Fixed(state), Some(error));
    }

    /// No compile of the page could be made. The page keeps its text, its state and its
    /// error, and is tried again after a wait.
    fn not_started(&mut self, name: &str, revision: u64, why: &str) {
        let now = self.now();
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        page.drive = None;
        // No older compile that ends later is the newest result of the page.
        page.landed = revision;
        let last = page
            .unstarted
            .as_ref()
            .map_or(Duration::ZERO, |row| row.delay);
        let delay = next_wait(last);
        page.unstarted = Some(Unstarted {
            at: after(now, delay),
            delay,
            error: format!("{}; mds tries again", safe_inline(why)),
        });
        self.show(name);
    }

    /// Make an error of the template the newest result of the page. A good page keeps
    /// its text for [`ERROR_HOLD`] after the first error.
    fn failed(
        &mut self,
        name: &str,
        revision: u64,
        state: State,
        error: String,
        failed_with: HashSet<RequestId>,
    ) {
        let now = self.now();
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        let at = match &page.unsaid {
            Some(unsaid) => Some(unsaid.at),
            None if page.is_good() => after(now, ERROR_HOLD),
            None => None,
        };
        if let Some(at) = at.filter(|at| *at > now) {
            page.take_result(revision);
            page.unsaid = Some(Unsaid { at, state, error });
        } else {
            self.land(name, revision, Basis::Fixed(state), Some(error));
        }
        if let Some(page) = self.pages.get_mut(name) {
            page.failed_with = failed_with;
        }
    }

    /// The page says its error now, if that is due.
    fn say_error(&mut self, name: &str, now: SystemTime) {
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        if let Some(unsaid) = page.unsaid.take_if(|unsaid| unsaid.at <= now) {
            (page.basis, page.error) = (Basis::Fixed(unsaid.state), Some(unsaid.error));
        }
    }

    /// Keep a compile that is complete.
    fn done(&mut self, done: Done) {
        let now = self.now();
        let name = done.page.as_str();
        match self
            .values
            .set_uses(self.rights.mark, name, &done.result.used_requests)
        {
            Ok(()) => {}
            Err(ValueError::Stale) => {
                self.stale = true;
                return;
            }
            // Its request was forgotten: a new compile names it again.
            Err(ValueError::NotNamed) => {
                if let Some(page) = self.pages.get_mut(name) {
                    (page.drive, page.dirty) = (None, true);
                }
                return;
            }
            Err(error) => {
                let broken = Basis::Fixed(fixed("mds::resource_limit", now));
                return self.land(name, done.revision, broken, Some(safe_inline(&error)));
            }
        }
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        let used: Option<Vec<Used>> = done
            .result
            .used_requests
            .iter()
            .map(|used| {
                let (source, given) = done.values.get(&used.id)?;
                Some(Used {
                    id: used.id,
                    source: source.clone(),
                    given: given.clone(),
                    replaced: false,
                })
            })
            .collect();
        page.read = done.result.dependencies.clone();
        // The template is good again, also if its text waits for a check.
        page.unsaid = None;
        // A compile that read a value it did not get is made again.
        let Some(mut used) = used else {
            page.dirty = true;
            return;
        };
        let changed: Vec<RequestId> = used
            .iter()
            .filter(|used| has_changed(&self.values, self.rights.mark, used.id, &used.given))
            .map(|used| used.id)
            .collect();
        for used in used.iter_mut().filter(|used| changed.contains(&used.id)) {
            used.replaced = used.given.end.is_some_and(|end| now < end);
        }
        let files = std::iter::once(&done.template).chain(&done.result.dependencies);
        let local_read = files
            .clone()
            .filter_map(|key| done.files.read_at(key))
            .min()
            .unwrap_or(now);
        let kept = Kept {
            header: done.header,
            day: done.day,
            local_read,
            used,
            read_again: false,
            result: done.result,
        };
        // A page that decides never shows one new value beside older ones.
        if kept.result.decides && !changed.is_empty() {
            page.drive = None;
            page.dirty = true;
            page.check_others(&changed, now);
            return;
        }
        // A value or the day of `today` changed while the compile ran.
        page.dirty |=
            !changed.is_empty() || kept.result.read_today && Date::of_time(now) != Some(kept.day);
        match &mut page.answer {
            Some(answer) => answer.asked_again = false,
            None => self.no_list(name),
        }
        self.land(name, done.revision, Basis::Compiled(Box::new(kept)), None);
    }

    /// Make `basis` the newest result of the page, and publish it.
    fn land(&mut self, name: &str, revision: u64, basis: Basis, error: Option<String>) {
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        page.take_result(revision);
        page.basis = basis;
        page.error = error;
        self.render(name);
    }

    fn landed(&mut self, id: RequestId, result: &Result<Outcome, ValueError>) {
        // A send of an old yes says nothing about the values of now.
        if matches!(result, Err(ValueError::Stale | ValueError::Stopped)) {
            // The yes or a secret on the disk is another one: take it now.
            if matches!(result, Err(ValueError::Stale))
                && self.rights.grant.look(&self.folder) == OnDisk::Other
            {
                self.stale = true;
            }
            return;
        }
        let new = matches!(
            result,
            Ok(Outcome {
                change: Change::Changed,
                ..
            })
        );
        let now = self.now();
        let names: Vec<String> = self.pages.keys().cloned().collect();
        for name in names {
            let Some(page) = self.pages.get_mut(&name) else {
                continue;
            };
            page.dirty |= new && page.failed_with.contains(&id);
            if let Some(answer) = &mut page.answer {
                answer.asked_again = false;
            }
            let waited = page
                .drive
                .as_mut()
                .is_some_and(|drive| drive.waiting.remove(&id) && drive.waiting.is_empty());
            // The newest check of the value on the page is kept: when another value comes,
            // the text stays as it is until the page is made again.
            let used = match &mut page.basis {
                Basis::Compiled(kept) => kept.used.iter_mut(),
                Basis::List(listing) => listing.used.iter_mut(),
                _ => [].iter_mut(),
            };
            for used in used.filter(|used| used.id == id) {
                if let Some(given) = same_value(&self.values, self.rights.mark, used) {
                    (used.given, used.replaced) = (given, false);
                } else if has_changed(&self.values, self.rights.mark, id, &used.given) {
                    used.replaced |= used.given.end.is_some_and(|end| now < end);
                }
            }
            let mut decided = false;
            let uses = match &page.basis {
                Basis::Missing(absent, _) => {
                    let missing = absent.iter().any(|value| value.id == id);
                    page.dirty |= missing;
                    false
                }
                Basis::Compiled(kept) => match kept.used.iter().find(|used| used.id == id) {
                    Some(used) => {
                        let other =
                            new && has_changed(&self.values, self.rights.mark, id, &used.given);
                        if other {
                            page.dirty = true;
                            page.drive = None;
                            decided = kept.result.decides;
                        }
                        true
                    }
                    None => false,
                },
                Basis::List(listing) => match listing.used.iter().find(|used| used.id == id) {
                    Some(used) => {
                        if new && has_changed(&self.values, self.rights.mark, id, &used.given) {
                            (page.dirty, page.drive) = (true, None);
                        }
                        true
                    }
                    None => false,
                },
                Basis::Nothing | Basis::Fixed(_) => false,
            };
            if decided {
                page.check_others(&[id], now);
            }
            if waited {
                self.ask(&name);
            }
            if uses {
                self.render(&name);
            }
        }
    }

    /// The value that the text of a page shows, with the end that its newest check
    /// gives it.
    fn shows(&self, used: &Used) -> Given {
        let form = used.given.form;
        match self.values.peek(self.rights.mark, used.id, form) {
            Ok(Some(given)) if same(&given.response, &used.given.response) => given,
            // The page can not read the stored status: its text keeps its value, and
            // says why it gets no new one.
            Err(ValueError::Fault { fault, .. }) => Given {
                fault: Some(fault),
                ..used.given.clone()
            },
            // Another value is not on the page yet, so the old end stays.
            _ => used.given.clone(),
        }
    }

    /// The values of the text that `used` made, as the page judges them at `now`. At the
    /// end of a value that its source replaced in time, the sources that the new text
    /// waits for are the ones with no answer, and not that source.
    fn judged(&self, page: &Page, used: &[Used], now: SystemTime) -> Vec<PageValue> {
        let values: Vec<(bool, PageValue)> = used
            .iter()
            .map(|used| {
                let value = page_value(used.source.clone(), &self.shows(used));
                (used.replaced, value)
            })
            .collect();
        let waited = page.drive.as_ref().map(Drive::waited).unwrap_or_default();
        let overtaken =
            |(replaced, value): &(bool, PageValue)| *replaced && is_past_end(value, now);
        let first = values
            .iter()
            .filter(|value| overtaken(value))
            .filter_map(|(_, value)| match value.held {
                Held::Answer { end, .. } => Some((end, value.held.clone())),
                Held::Missing { .. } => None,
            })
            .min_by_key(|(end, _)| *end);
        let Some((_, held)) = first.filter(|_| !waited.is_empty()) else {
            return values.into_iter().map(|(_, value)| value).collect();
        };
        let mut judged: Vec<PageValue> = values
            .into_iter()
            .filter(|value| !overtaken(value))
            .map(|(_, value)| value)
            .collect();
        for source in waited {
            // A source with an end of its own that passed is named for that one.
            let late = judged
                .iter()
                .any(|value| is_past_end(value, now) && same_source(&value.source, &source));
            if !late {
                judged.push(PageValue {
                    source,
                    held: held.clone(),
                });
            }
        }
        judged
    }

    /// What the page says at `now`, from what it is made of.
    fn state_of(&self, name: &str, now: SystemTime) -> Option<Result<State, Refused>> {
        let today = self.today()?;
        let page = self.pages.get(name)?;
        let shown_day = page.shown_day();
        let state = match &page.basis {
            Basis::Nothing => return None,
            Basis::List(listing) => return Some(self.list_state(name, page, listing, now)),
            Basis::Fixed(State::NeedsYes { .. }) => Ok(State::NeedsYes {
                kept: waiting_text(page),
            }),
            Basis::Fixed(State::NeedsStart { .. }) => Ok(State::NeedsStart {
                kept: waiting_text(page),
            }),
            Basis::Fixed(state) => Ok(state.clone()),
            Basis::Missing(absent, header) => {
                let values: Vec<PageValue> = absent
                    .iter()
                    .map(|value| PageValue {
                        source: value.source.clone(),
                        held: Held::Missing {
                            error: value.error.clone(),
                            since: value.since,
                        },
                    })
                    .collect();
                // A value that was never there gives no answer, whatever the text is.
                Compiled {
                    output: &CompiledOutput::Markdown(String::new()),
                    decides: true,
                    read_today: false,
                    day: today,
                    on_fault: header.on_fault,
                    has_ask: header.has_ask,
                    read_local: false,
                    local_read: now,
                    values: &values,
                    shown_day,
                }
                .state(now)
            }
            Basis::Compiled(kept) => {
                let values = self.judged(page, &kept.used, now);
                Compiled {
                    output: &kept.result.output,
                    decides: kept.result.decides,
                    read_today: kept.result.read_today,
                    day: kept.day,
                    on_fault: kept.header.on_fault,
                    has_ask: kept.header.has_ask,
                    read_local: read_local(&kept.result),
                    local_read: kept.local_read,
                    values: &values,
                    shown_day,
                }
                .state(now)
            }
        };
        Some(state.map(|state| self.with_left(name, state)))
    }

    /// Note the text that the page keeps when it has to wait for a person: the text that
    /// a stop would keep, of a template that does not ask for no answer.
    fn note_text(&mut self, name: &str, now: SystemTime) {
        let Some(page) = self.pages.get(name) else {
            return;
        };
        match page.state {
            Some(State::NeedsYes { .. } | State::NeedsStart { .. }) => {
                return self.save_newer_text(name)
            }
            // A page that stopped shows the text of before.
            Some(State::Stopped { .. }) | None => return,
            _ => {}
        }
        let text = self.text_to_keep(page, now);
        self.set_text(name, text);
    }

    fn text_to_keep(&self, page: &Page, now: SystemTime) -> Option<(Body, SystemTime)> {
        let Basis::Compiled(kept) = &page.basis else {
            return None;
        };
        if page.demand.is_some() || page.of_a_list() || !may_wait_with_text(kept.header) {
            return None;
        }
        let State::Stopped {
            kept: Some(text), ..
        } = page.state.clone()?.stopped(now)
        else {
            return None;
        };
        let from = match text.old {
            Some((_, from)) => from,
            None => {
                let checks = kept.used.iter().map(|used| self.shows(used).checked);
                checks.min().unwrap_or(kept.local_read)
            }
        };
        Some((text.body, from))
    }

    /// Take the text that the page keeps. Only a page that sends something can come to
    /// wait for a yes with no change of its template, so only its text goes to the writer
    /// at each change. The text of another page goes there when the page starts to wait,
    /// or at a stop; the writer forgets an older one now, so that it can not come back.
    fn set_text(&mut self, name: &str, text: Option<(Body, SystemTime)>) {
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        let text = text.filter(|_| !page.secret);
        let other = page.last.as_ref().map(|(body, _)| body) != text.as_ref().map(|(body, _)| body);
        page.last = text;
        if page.sends.is_empty() {
            if other {
                page.saved = None;
                if std::mem::take(&mut page.may_be_kept) {
                    self.host.writer.set_last_text(name, None);
                }
            }
        // A new time of the same text is saved only when the page waits or stops. A text
        // that did not change can be new to the writer: the page had no address before.
        } else if other || page.saved.is_none() && page.last.is_some() {
            self.save_text(name);
        }
    }

    /// Give the writer the text of the page for a later run.
    fn save_text(&mut self, name: &str) {
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        page.saved = page.last.as_ref().map(|(_, from)| *from);
        page.may_be_kept = page.last.is_some();
        let text = page.last.as_ref().map(|(body, from)| (body.text(), *from));
        self.host.writer.set_last_text(name, text);
    }

    fn save_newer_text(&mut self, name: &str) {
        let newer = self
            .pages
            .get(name)
            .is_some_and(|page| page.saved != page.last.as_ref().map(|(_, from)| *from));
        if newer {
            self.save_text(name);
        }
    }

    /// Say what the page says now, and write it. A page with answer pages does so at
    /// the end of the round, after them.
    fn render(&mut self, name: &str) {
        if self
            .pages
            .get(name)
            .is_some_and(|page| page.family.is_some())
        {
            self.relist.insert(name.to_owned());
        } else {
            self.render_now(name);
        }
    }

    fn render_now(&mut self, name: &str) {
        let now = self.now();
        let state = self.state_of(name, now);
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        let Some(state) = state else { return };
        let revision = self.revision;
        page.no_file = None;
        let state = match state {
            Ok(state) => state,
            Err(refused) => {
                page.error = Some(safe_inline(&refused));
                let broken = fixed(
                    match refused {
                        Refused::Messages => "mds::live_messages",
                        Refused::Forever { .. } => "mds::live_forever",
                    },
                    now,
                );
                // A page that was never written gets no file. An answer on demand has
                // none, and says why.
                if page.shown.is_none() && page.demand.is_none() && !self.host.writer.holds(name) {
                    page.no_file = Some(Shown {
                        text: page_text(&broken, &page.template).into(),
                        version: broken.version(),
                        end: None,
                        state: broken,
                        revision,
                    });
                    (page.state, page.next, page.retry) = (None, None, None);
                    return self.show(name);
                }
                broken
            }
        };
        let state = keep_since(page.state.as_ref(), state);
        let behind = page.unstarted.is_some();
        let state = keep_day(page.shown.as_ref(), state, page.name_of(name), now, behind);
        page.state = Some(state);
        self.note_text(name, now);
        let next = self
            .pages
            .get(name)
            .and_then(|page| self.next_change(name, page, now));
        if let Some(page) = self.pages.get_mut(name) {
            page.next = next;
        }
        self.write(name);
    }

    /// Write the page now, whatever its file held and however long its next try was to
    /// wait.
    fn write_again(&mut self, name: &str) {
        let now = self.now();
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        page.unwritten = true;
        if let Some(retry) = &mut page.retry {
            retry.at = now;
        }
        self.write(name);
    }

    /// Give the text of the page to the writer, and then show it.
    fn write(&mut self, name: &str) {
        let (now, revision) = (self.now(), self.revision);
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        if self.paused {
            page.unwritten = true;
        }
        let Some(state) = page.state.clone() else {
            return;
        };
        let text = page_text(&state, &page.template);
        if self.paused {
            if page.withdraw(&state, &text, revision) {
                self.show(name);
            }
            return;
        }
        if page.retry.as_ref().is_some_and(|retry| retry.at > now) {
            page.withdraw(&state, &text, revision);
            return self.show(name);
        }
        let mut new_text = false;
        let on_demand = page.demand.is_some();
        let same_text = page
            .shown
            .as_ref()
            .is_some_and(|shown| *shown.text == *text);
        if same_text && !page.unwritten {
            page.retry = None;
            page.refused = None;
        } else {
            // An answer on demand is in no file.
            let written = if on_demand {
                Ok(())
            } else {
                self.host.writer.write(name, &text)
            };
            match written {
                Ok(()) => {
                    // A text that is written again is shown as it was.
                    if !same_text {
                        new_text = true;
                        page.opened_shown =
                            page.secret && matches!(state, State::Now { .. } | State::Old { .. });
                        page.shown = Some(Shown {
                            text: text.into(),
                            version: state.version(),
                            end: end_of(&state),
                            state,
                            revision,
                        });
                    }
                    (page.retry, page.refused) = (None, None);
                    (page.unwritten, page.later) = (false, false);
                }
                // No error, and the wait after a failure does not grow.
                Err(WriteRefused::Later) => {
                    page.later = true;
                    let delay = page
                        .retry
                        .as_ref()
                        .map_or(Duration::ZERO, |retry| retry.delay);
                    page.retry = now.checked_add(LATER_AGAIN).map(|at| Retry { at, delay });
                    page.withdraw(&state, &text, revision);
                }
                Err(WriteRefused::Failed(why)) => {
                    page.later = false;
                    let delay = next_wait(
                        page.retry
                            .as_ref()
                            .map_or(Duration::ZERO, |retry| retry.delay),
                    );
                    page.retry = now.checked_add(delay).map(|at| Retry { at, delay });
                    page.refused = Some(format!("the page was not written: {}", safe_inline(why)));
                    page.withdraw(&state, &text, revision);
                }
            }
        }
        self.show(name);
        if new_text {
            self.record_changes(name, now);
        }
    }

    /// Record what the new text of the file of the page changed. An answer on demand is
    /// in no file, so it has no record.
    fn record_changes(&mut self, name: &str, now: SystemTime) {
        let (Some(history), Some(page)) = (&mut self.history, self.pages.get(name)) else {
            return;
        };
        if page.demand.is_some() {
            return;
        }
        let Basis::Compiled(kept) = &page.basis else {
            return;
        };
        let Some(State::Now { body, .. } | State::Old { body, .. }) = &page.state else {
            return;
        };
        let mut used = Vec::with_capacity(kept.used.len());
        for value in &kept.used {
            let entry = &value.source.name;
            let holding = self.values.holding(value.id, &value.given.response);
            // The page is made again with the newer value, and that text has the change.
            if holding == Holding::Replaced {
                return;
            }
            used.push(UsedValue {
                entry,
                origin: &value.source.origin,
                id: value.id,
                form: value.given.form,
                response: &value.given.response,
                open: holding == Holding::File
                    && !self.rights.grant.opened_by_secret(&page.sends, entry),
            });
        }
        history.take_text(name, body.text(), page.secret, &used, now);
    }

    /// Switch the snapshot to the page as it is now, and wake the waiters.
    fn show(&mut self, name: &str) {
        let Some(page) = self.pages.get(name) else {
            return;
        };
        if let Some(answer) = &page.answer {
            self.relist.insert(answer.list.clone());
        }
        // An answer page and its line are seen in one snapshot.
        if page.of_a_list() || !self.unshown.is_empty() {
            self.unshown.insert(name.to_owned());
            return;
        }
        self.keep_view(name);
        self.switch();
    }

    fn switch(&self) {
        // Before the first list a waiter does not know that its page is not there.
        if self.listed {
            let (pages, answers) = (self.views.clone(), self.shelf.views.clone());
            self.published
                .switch(Snapshot::of(self.revision, self.day, pages, answers));
        }
    }

    /// All that is due by the clock. Returns when the next value is due: the values are
    /// asked one time in each turn, also for the sleep after it. A send that starts in
    /// between is for a value that is due already, so it does not change that moment.
    fn timers(&mut self) -> Option<SystemTime> {
        // The yes can go with no word, and the values then know no page any more.
        self.stale |= !self.values.holds_mark(self.rights.mark);
        let now = self.now();
        let today = self.today()?;
        if self.day != Some(today) {
            let first = self.day.replace(today).is_none();
            for page in self.pages.values_mut() {
                // A text of `today` is wrong from midnight on.
                page.dirty |= matches!(
                    &page.basis,
                    Basis::Compiled(kept) if !first && kept.result.read_today
                );
            }
            self.switch();
        }
        let values = self.values.due();
        for id in values.now {
            self.start_refresh(id);
        }
        let too_many = self.values.needs_too_many();
        self.too_many.store(too_many, Ordering::Relaxed);
        self.expire(now);
        self.expire_demands();
        let due: Vec<String> = self
            .pages
            .iter()
            .filter(|(_, page)| {
                page.next.is_some_and(|at| at <= now)
                    || page.retry.as_ref().is_some_and(|retry| retry.at <= now)
                    || page.unsaid.as_ref().is_some_and(|unsaid| unsaid.at <= now)
                    || page
                        .unstarted
                        .as_ref()
                        .is_some_and(|row| row.at.is_some_and(|at| at <= now))
            })
            .map(|(name, _)| name.clone())
            .collect();
        for name in due {
            self.say_error(&name, now);
            self.try_again(&name, now);
            self.read_again(&name, now);
            self.render(&name);
        }
        values.next
    }

    /// Queue the compile of a page that could not start one, when its wait is over.
    fn try_again(&mut self, name: &str, now: SystemTime) {
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        if let Some(row) = &mut page.unstarted {
            if row.at.take_if(|at| *at <= now).is_some() {
                page.dirty = true;
            }
        }
    }

    /// Queue the compile of a page whose local files are read again by the clock.
    fn read_again(&mut self, name: &str, now: SystemTime) {
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        let due = |local_read| after(local_read, LOCAL_AGAIN).is_some_and(|at| at <= now);
        match &mut page.basis {
            Basis::Compiled(kept)
                if kept.ends_with_its_files() && !kept.read_again && due(kept.local_read) =>
            {
                kept.read_again = true;
            }
            Basis::List(list)
                if list.ends_with_its_files() && !list.read_again && due(list.local_read) =>
            {
                list.read_again = true;
            }
            _ => return,
        }
        self.files = self.files.without(&page.sights.paths());
        page.dirty = true;
    }

    /// The first moment after `now` at which the state of the page can change by the
    /// clock.
    fn next_change(&self, name: &str, page: &Page, now: SystemTime) -> Option<SystemTime> {
        if let Some(left) = page.answer.as_ref().and_then(|answer| answer.left) {
            return Some(left.until).filter(|at| *at > now);
        }
        let (used, local) = match &page.basis {
            Basis::Compiled(kept) => (
                &kept.used,
                kept.ends_with_its_files()
                    .then_some((kept.local_read, kept.read_again)),
            ),
            Basis::List(list) => (
                &list.used,
                list.ends_with_its_files()
                    .then_some((list.local_read, list.read_again)),
            ),
            _ => return None,
        };
        let mut moments: Vec<SystemTime> = used
            .iter()
            .filter_map(|used| self.shows(used).end)
            .collect();
        if let Some(State::Now {
            good: Good::Until(end),
            ..
        }) = &page.state
        {
            moments.push(*end);
        }
        if let Some((local_read, read_again)) = local {
            moments.extend(after(local_read, LOCAL_LIFETIME));
            if !read_again {
                moments.extend(after(local_read, LOCAL_AGAIN));
            }
        }
        if matches!(&page.basis, Basis::Compiled(kept) if !kept.result.decides) {
            let today = Date::of_time(now)?;
            let tomorrow = today.start().and_then(|start| start.checked_add(DAY))?;
            moments.extend(new_day_at(today, page.name_of(name)));
            moments.extend(new_day_at(Date::of_time(tomorrow)?, page.name_of(name)));
        }
        moments.into_iter().filter(|at| *at > now).min()
    }

    /// How long the publisher may sleep, with the next value that is due.
    fn nap(&self, next_due: Option<SystemTime>) -> Duration {
        let now = self.now();
        let pages = self.pages.values().flat_map(|page| {
            let retry = page.retry.as_ref().map(|retry| retry.at);
            let unsaid = page.unsaid.as_ref().map(|unsaid| unsaid.at);
            let start = page.unstarted.as_ref().and_then(|row| row.at);
            page.next
                .into_iter()
                .chain(retry)
                .chain(unsaid)
                .chain(start)
        });
        let by_wall = pages.chain(next_due).min().map_or(NAP, |at| {
            at.duration_since(now)
                .unwrap_or_default()
                .clamp(SHORTEST_NAP, NAP)
        });
        self.next_expiry().map_or(by_wall, |at| {
            let left = at.saturating_duration_since(self.host.clock.mono());
            by_wall.min(left.max(SHORTEST_NAP))
        })
    }

    /// Write the stop texts, those of the pages that decide first, and end. The pages
    /// that the writer takes later get a second try after one wait of at most
    /// [`STOP_WAIT`]; a paused folder takes none, so it waits for none.
    fn stop(&mut self) -> Stopped {
        self.jobs.stop();
        self.notes.end_all();
        self.host.permits.wake();
        self.values.stop();
        // Each reader that waits for a list hears of the stop.
        self.shelf.wanted.clear();
        let since = self.now();
        let mut order: Vec<(bool, String)> = self
            .pages
            .iter()
            .map(|(name, page)| (!page.decides(), name.clone()))
            .collect();
        order.sort();
        let mut refused = Vec::new();
        let mut told = false;
        for (_, name) in order {
            self.save_newer_text(&name);
            let Some(page) = self.pages.get_mut(&name) else {
                continue;
            };
            // A page with no file of any run gets none now. An answer on demand has a
            // reader.
            if page.shown.is_none() && page.demand.is_none() && !self.host.writer.holds(&name) {
                // A page of an earlier run with no record can still say that it is
                // current.
                if self.host.writer.shows_a_live_page(&name) {
                    refused.push(name);
                }
                continue;
            }
            let in_a_file = page.demand.is_none();
            // Of a file of an earlier run that was not checked, no text stays.
            let state = page
                .state
                .take()
                .map_or(State::Stopped { since, kept: None }, |state| {
                    state.stopped(since)
                });
            page.state = Some(match state {
                State::Stopped { since, .. } if page.secret => State::Stopped { since, kept: None },
                state => state,
            });
            page.retry = None;
            self.write(&name);
            if self.is_not_written(&name) {
                refused.push(name);
            } else {
                told |= in_a_file;
            }
        }
        let waiting: Vec<String> = refused
            .iter()
            .filter(|name| !self.paused && self.pages.get(*name).is_some_and(|page| page.later))
            .cloned()
            .collect();
        if !waiting.is_empty() {
            self.host.writer.await_later(&waiting, STOP_WAIT);
            for name in &waiting {
                self.write_again(name);
                told |= !self.is_not_written(name);
            }
            refused.retain(|name| !waiting.contains(name) || self.is_not_written(name));
        }
        // A moved or removed folder took its files along, so no look says what they hold.
        // Else a page with no file, and one with a file of a person, is not named.
        refused.retain(|name| self.paused || self.host.writer.shows_a_live_page(name));
        self.relist.clear();
        self.show_held();
        self.published.end();
        Stopped {
            not_written: refused,
            told,
        }
    }

    /// Whether the writer did not take the last text of the page. An answer on demand is
    /// in no file.
    fn is_not_written(&self, name: &str) -> bool {
        self.pages
            .get(name)
            .is_some_and(|page| page.demand.is_none() && (page.retry.is_some() || page.unwritten))
    }
}

/// A compile that is complete, with what it was made from.
struct Done {
    page: String,
    revision: u64,
    files: Files,
    day: Date,
    values: HashMap<RequestId, (Source, Given)>,
    template: String,
    header: RuntimeHeader,
    result: Box<CompileResult>,
}

/// The next round of the page with the key `name`.
fn work_of(
    name: &str,
    page: &Page,
    drive: &Drive,
    rights: &Rights,
    folder: &LiveFolder,
    own_port: u16,
) -> Work {
    let mut read = vec![page.template.clone()];
    read.extend_from_slice(&page.read);
    Work {
        page: name.to_owned(),
        revision: drive.revision,
        mark: rights.mark,
        read,
        alone: page.suspect,
        entry: entry_of(folder.path(), &page.template),
        files: drive.files.clone(),
        driver: Arc::clone(&rights.driver),
        grant: Arc::clone(&rights.grant),
        own_port,
        day: drive.day,
        values: drive.values.clone(),
        answers: page.answers(),
        of: page.demand.as_ref().map(|demand| demand.of.clone()),
    }
}

/// The value `id` that the text of the page shows, when the store now has a status that
/// the page can not read: a new compile keeps that value, with the fault of its source.
fn kept_value(values: &Values, mark: Mark, basis: &Basis, id: RequestId) -> Option<Given> {
    let Basis::Compiled(kept) = basis else {
        return None;
    };
    let shown = kept.used.iter().find(|used| used.id == id)?;
    match values.peek(mark, id, Form::Body) {
        Err(ValueError::Fault { fault, .. }) if shown.given.form == Form::Body => Some(Given {
            fault: Some(fault),
            ..shown.given.clone()
        }),
        _ => None,
    }
}

/// What the newest check says of the value of `used`, while it is the same value.
fn same_value(values: &Values, mark: Mark, used: &Used) -> Option<Given> {
    let now = values.peek(mark, used.id, used.given.form).ok()??;
    same(&now.response, &used.given.response).then_some(now)
}

/// The store has another answer of the value `id` than `given`.
fn has_changed(values: &Values, mark: Mark, id: RequestId, given: &Given) -> bool {
    matches!(
        values.peek(mark, id, given.form),
        Ok(Some(now)) if !same(&now.response, &given.response)
    )
}

/// The source of the value that `request` asks for.
fn source_of(request: &Request) -> Source {
    Source {
        name: request
            .sends()
            .first()
            .map_or_else(String::new, |sends| sends.entry.clone()),
        origin: request.url().origin(),
    }
}

/// Whether a notice names `one` and `other` as the same source.
fn same_source(one: &Source, other: &Source) -> bool {
    one.name == other.name && one.origin == other.origin
}

/// The value was there, and its end is past.
fn is_past_end(value: &PageValue, now: SystemTime) -> bool {
    matches!(value.held, Held::Answer { end, past_end, .. } if has_ended(end, past_end, now))
}

fn page_value(source: Source, given: &Given) -> PageValue {
    PageValue {
        source,
        held: Held::Answer {
            checked: given.checked,
            lifetime: given
                .end
                .map(|end| end.duration_since(given.checked).unwrap_or_default()),
            end: given.end,
            past_end: given.past_end,
            fault: given.fault,
        },
    }
}

/// Until when the text of `state` is good, for a state that has an end.
fn end_of(state: &State) -> Option<SystemTime> {
    match state {
        State::Now {
            good: Good::Until(end),
            ..
        } => Some(*end),
        _ => None,
    }
}

/// A page with an error of a fixed code.
fn fixed(code: &str, since: SystemTime) -> State {
    State::Broken(Broken {
        code: code.to_owned(),
        line: None,
        since,
    })
}

/// The earlier text of a page that waits, with the time of its values.
fn waiting_text(page: &Page) -> Option<OldText> {
    page.last.as_ref().map(|(body, from)| OldText {
        body: body.clone(),
        old: Some((None, *from)),
    })
}

/// Whether a page of this header can show its earlier text while it waits for a person. A
/// question or `on_fault: no_answer` asks for no old text.
fn may_wait_with_text(header: RuntimeHeader) -> bool {
    !header.has_ask && header.on_fault != Some(OnFault::NoAnswer)
}

/// The state of a page that the yes covers and whose secrets `needed` are not set.
fn needs_secret(needs: Vec<Needed>) -> (State, String) {
    let why = Needed::why_all(&needs);
    (State::NeedsSecret { needs }, why)
}

/// The state of a page whose records `needs` the grant `grant` does not cover, and why.
fn uncovered(grant: &Grant, needs: &[EntrySends]) -> (State, String) {
    let mut origins: Vec<String> = needs
        .iter()
        .map(|record| safe_inline(&record.origin))
        .collect();
    origins.dedup();
    let origins = origins.join(", ");
    if grant.has_run_list() {
        let error = format!(
            "the run permits only the addresses that its templates read at its start. Start \
             the folder again with an --allow-net that names {origins}"
        );
        return (State::NeedsStart { kept: None }, error);
    }
    let error = format!("the page needs a yes for {origins}");
    (State::NeedsYes { kept: None }, error)
}

fn not_sendable(refused: &trust::Refused, now: SystemTime) -> (State, String) {
    (fixed("mds::live_refused", now), safe_inline(refused))
}

/// An error that stays keeps the time at which it came.
fn keep_since(before: Option<&State>, state: State) -> State {
    match (before, state) {
        (Some(State::Broken(old)), State::Broken(new))
            if old.code == new.code && old.line == new.line =>
        {
            State::Broken(old.clone())
        }
        (_, state) => state,
    }
}

/// A page that only gets a new day gets it at its own moment of the first hour. A page
/// that is `behind`, as its compile could not start, gets none: its text can be older
/// than its files.
fn keep_day(
    shown: Option<&Shown>,
    mut state: State,
    name: &str,
    now: SystemTime,
    behind: bool,
) -> State {
    let Some(shown) = shown else { return state };
    if behind {
        if let (
            State::Now {
                good: Good::Confirmed(new),
                ..
            },
            State::Now {
                good: Good::Confirmed(old),
                ..
            },
        ) = (&mut state, &shown.state)
        {
            new.day = new.day.min(old.day);
        }
        return state;
    }
    let (
        State::Now {
            body,
            good: Good::Confirmed(new),
        },
        State::Now {
            body: old_body,
            good: Good::Confirmed(old),
        },
    ) = (&state, &shown.state)
    else {
        return state;
    };
    let mut same_day = new.clone();
    same_day.day = old.day;
    let only_the_day = !new.today && body == old_body && same_day == *old && old.day < new.day;
    if only_the_day && new_day_at(new.day, name).is_some_and(|at| at > now) {
        return shown.state.clone();
    }
    state
}

/// The wait after one more failure in a row, for a write or for a compile that could not
/// start; `last` is zero for the first one.
fn next_wait(last: Duration) -> Duration {
    if last.is_zero() {
        FIRST_RETRY
    } else {
        last.saturating_mul(2).min(LONGEST_RETRY)
    }
}

fn after(time: SystemTime, length: Duration) -> Option<SystemTime> {
    time.checked_add(length)
}

// ── The handle ──────────────────────────────────────────────────────────────

/// The publisher of one live folder. A drop stops it, and waits at most as long as the
/// drop of its values.
pub struct Publisher {
    events: Sender<Event>,
    published: Arc<Published>,
    watched: Arc<Watched>,
    too_many: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
    compilers: Mutex<Vec<JoinHandle<()>>>,
    stopped: OnceLock<Stopped>,
}

/// What a lock holds, also after a panic of a thread that held it.
fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

impl fmt::Debug for Publisher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Publisher").finish_non_exhaustive()
    }
}

impl Publisher {
    /// Start the publisher of `folder`, with its `values` and under `grant`. It has no
    /// page before [`Publisher::set_pages`].
    ///
    /// # Errors
    ///
    /// [`StartError`].
    pub fn launch(
        folder: Arc<LiveFolder>,
        values: Values,
        grant: Grant,
        host: Host,
    ) -> Result<Self, StartError> {
        let notes = Notes::of_folder(&folder).map_err(StartError::State)?;
        let earlier = notes.earlier().map_err(StartError::State)?;
        Self::launch_with(folder, values, grant, host, (notes, earlier), false)
    }

    /// [`Publisher::launch`] for a reader that writes nothing: it keeps no note, it
    /// compiles only the pages that are asked for, and a page with a question gets no page
    /// for each answer.
    pub(crate) fn launch_asked(
        folder: Arc<LiveFolder>,
        values: Values,
        grant: Grant,
        host: Host,
    ) -> Result<Self, StartError> {
        let notes = Notes::in_memory(folder.path());
        Self::launch_with(folder, values, grant, host, (notes, HashMap::new()), true)
    }

    fn launch_with(
        folder: Arc<LiveFolder>,
        values: Values,
        grant: Grant,
        host: Host,
        (notes, earlier): (Notes, HashMap<String, Earlier>),
        asked_only: bool,
    ) -> Result<Self, StartError> {
        let (events, inbox) = channel();
        let landed = events.clone();
        values.on_landed(move |id, result| {
            // A publisher that ended hears nothing.
            let _ = landed.send(Event::Landed(id, result.clone()));
        });
        let again = events.clone();
        host.writer.on_ready(Box::new(move |names| {
            // A publisher that ended hears nothing.
            let _ = again.send(Event::WriteAgain(names));
        }));
        let rights = permit(&values, grant, host.own_port)?;
        let notes = Arc::new(notes);
        let jobs = Arc::new(Jobs::default());
        let published = Arc::new(Published::new());
        // Read before any send, so a value of an earlier run is still the one of its text.
        // A reader that writes nothing records nothing.
        let history = match asked_only {
            true => None,
            false => History::of_folder(&folder, host.clock.wall(), |id| values.answer_on_disk(id)),
        };
        let files = Files::new(folder.path(), Arc::clone(&host.clock));
        let watched = files.watched();
        let too_many = Arc::new(AtomicBool::new(false));
        let core = Core {
            files,
            folder,
            values,
            host,
            rights,
            revision: 0,
            changed_at: 0,
            day: None,
            listed: false,
            pages: BTreeMap::new(),
            views: BTreeMap::new(),
            published: Arc::clone(&published),
            jobs: Arc::clone(&jobs),
            notes: Arc::clone(&notes),
            earlier,
            history,
            outstanding: 0,
            settles: Vec::new(),
            stale: false,
            paused: false,
            too_many: Arc::clone(&too_many),
            relist: BTreeSet::new(),
            unshown: BTreeSet::new(),
            relive: false,
            shelf: Shelf::default(),
            asked_only,
        };
        let mut compilers = Vec::with_capacity(MAX_COMPILES_OF_FOLDER);
        for _ in 0..MAX_COMPILES_OF_FOLDER {
            let (jobs, done) = (Arc::clone(&jobs), events.clone());
            let notes = Arc::clone(&notes);
            let (permits, guard) = (Arc::clone(&core.host.permits), Arc::clone(&core.host.guard));
            let compiler = thread::Builder::new()
                .name("mds-compile".to_owned())
                .spawn(move || jobs.work(&permits, guard.as_ref(), &notes, &done))
                .map_err(|error| {
                    core.jobs.stop();
                    StartError::Thread(error)
                })?;
            compilers.push(compiler);
        }
        let thread = thread::Builder::new()
            .name("mds-publisher".to_owned())
            .spawn(move || core.work(&inbox))
            .map_err(|error| {
                jobs.stop();
                StartError::Thread(error)
            })?;
        Ok(Self {
            events,
            published,
            thread: Mutex::new(Some(thread)),
            compilers: Mutex::new(compilers),
            watched,
            too_many,
            stopped: OnceLock::new(),
        })
    }

    fn post(&self, event: Event) {
        // A publisher that ended takes no change.
        let _ = self.events.send(event);
    }

    /// The pages of the folder are `pages`, and no other one.
    pub fn set_pages(&self, pages: Vec<PageSpec>) {
        self.post(Event::Pages(pages));
    }

    /// The files or folders `paths` changed. Each path begins as
    /// [`LiveFolder::path`] does.
    pub fn files_changed(&self, paths: Vec<PathBuf>) {
        self.post(Event::Files(paths));
    }

    /// Look whether a secret that a page sends is another one now. A folder whose pages
    /// name no secret reads nothing.
    pub fn look_at_secrets(&self) {
        self.post(Event::Secrets);
    }

    /// The yes of the folder is `grant` now.
    pub fn grant(&self, grant: Grant) {
        self.post(Event::Grant(Box::new(grant)));
    }

    /// Write the shown text of each page of `names` again, with no new version and no
    /// wake of a waiter. A page whose newest text is not written yet gets that one.
    pub fn write_again(&self, names: Vec<String>) {
        self.post(Event::WriteAgain(names));
    }

    /// Stop all work on the pages while the folder is not there, and go on.
    pub fn pause(&self, paused: bool) {
        self.post(Event::Pause(paused));
    }

    /// Make each page again, from its files: the computer slept, or its clock jumped.
    pub fn recheck(&self, jump: Jump) {
        self.post(Event::Recheck(jump));
    }

    /// Whether the values of the folder need more requests than it may send.
    #[must_use]
    pub(crate) fn needs_too_many(&self) -> bool {
        self.too_many.load(Ordering::Relaxed)
    }

    /// What the compiles of the pages read or looked for.
    #[must_use]
    pub fn watched(&self) -> Arc<Watched> {
        Arc::clone(&self.watched)
    }

    /// The time changed: a new day, or a clock that jumped.
    pub fn wake(&self) {
        self.post(Event::Wake);
    }

    /// Where the readers get the snapshot and wait for a change.
    #[must_use]
    pub fn published(&self) -> Arc<Published> {
        Arc::clone(&self.published)
    }

    /// Wait until no compile is queued or runs, and all changes before this call are
    /// taken. A page can still wait for a value, or for the moment when it says its
    /// error. `false`: not within `limit`.
    #[must_use]
    pub fn settle(&self, limit: Duration) -> bool {
        let (reply, settled) = channel();
        self.post(Event::Settle(reply));
        settled.recv_timeout(limit).is_ok()
    }

    /// What a reader of the page `page` with `answers` reads: the page itself, the page
    /// of that answer, or an answer on demand.
    ///
    /// # Errors
    ///
    /// [`Unanswered`], at `until` at the latest.
    pub fn ask_answer(
        &self,
        page: &str,
        answers: &[(String, String)],
        until: Instant,
    ) -> Result<Answered, Unanswered> {
        if self.stopped.get().is_some() {
            return Err(Unanswered::Stopped);
        }
        let (reply, answered) = channel();
        let mut answers = answers.to_vec();
        answers.sort();
        self.post(Event::Ask(Box::new(Wanted {
            page: page.to_owned(),
            answers,
            reply,
            events: self.events.clone(),
            until,
        })));
        let left = until.saturating_duration_since(Instant::now());
        answered.recv_timeout(left).unwrap_or_else(|error| {
            Err(match error {
                RecvTimeoutError::Timeout => Unanswered::Silent,
                RecvTimeoutError::Disconnected => Unanswered::Stopped,
            })
        })
    }

    /// Whether the stop wrote at least one page; `false` before a stop.
    #[must_use]
    pub fn told_a_page(&self) -> bool {
        self.stopped.get().is_some_and(|stopped| stopped.told)
    }

    /// End new work, write the stop texts and wake each waiter. Returns the pages that
    /// got no stop text and can still be taken as current. A compile that runs is not
    /// waited for. A second call changes nothing.
    pub fn stop(&self) -> Vec<String> {
        self.stopped
            .get_or_init(|| {
                let (reply, stopped) = channel();
                self.post(Event::Stop(reply));
                // A publisher that ended on its own wrote no stop text.
                stopped.recv().unwrap_or_else(|_| {
                    let snapshot = self.published.snapshot();
                    Stopped {
                        not_written: snapshot.pages().map(|page| page.name.clone()).collect(),
                        told: false,
                    }
                })
            })
            .not_written
            .clone()
    }
}

impl Publisher {
    /// Stop, and wait until each thread of the publisher and of its values ended: a send
    /// and a compile that run are waited for.
    pub(crate) fn end_threads(&self) {
        let _ = self.stop();
        self.join_publisher();
        let compilers = std::mem::take(&mut *held(&self.compilers));
        for compiler in compilers {
            // One that panicked has ended.
            let _ = compiler.join();
        }
    }

    /// Whether each thread of the publisher ended, so that a drop waits for none.
    pub(crate) fn is_over(&self) -> bool {
        held(&self.thread)
            .as_ref()
            .is_none_or(JoinHandle::is_finished)
            && held(&self.compilers).iter().all(JoinHandle::is_finished)
    }

    fn join_publisher(&self) {
        let thread = held(&self.thread).take();
        if let Some(thread) = thread {
            // The thread drops the values, which waits for a send that runs.
            let _ = thread.join();
        }
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        let _ = self.stop();
        self.join_publisher();
    }
}
