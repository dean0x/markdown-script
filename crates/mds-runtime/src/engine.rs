//! Read live pages from a Rust program: [`read`] for one read, [`Engine`] for many reads
//! and for waits.
//!
//! An engine writes nothing on disk. While a program holds the live folder, the engine asks
//! it and makes no page. With no program, the engine makes the pages that its callers ask
//! for, with the stored yes of the folder and with values that stay in memory.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use mds::host_panic::catching;
use mds_fetch::Fetcher;

use crate::address::of_view;
use crate::answers::parts_of;
use crate::burst::{EmptyHold, HoldVerdict};
use crate::changes::{differs, jumped, other_yes, yes_stamp, Differs, LOOK_EVERY};
use crate::client::{self, good_answers, AskError, AskLimits, Kind, ShownPage, PROGRAM};
use crate::folder::{scan, TEMPLATES};
use crate::jobs::{Guard, Permits};
use crate::publisher::{Answered, Host, PageSpec, PageWriter, Publisher, Unanswered, WriteRefused};
use crate::read::{
    live_folder, page_name, reading, state_error, ReadError, ReadLimits, Reading, MAX_FOLDERS_ABOVE,
};
use crate::refresh::{Clock, SystemClock, Values};
use crate::repo::FileStamp;
use crate::snapshot::Waited;
use crate::state::{apart_from_state, user_base, LiveFolder, Relation, StateError, StateFolder};
use crate::text::{io_cause, safe_inline};
use crate::trust::Grant;
use crate::write::DirIdentity;

/// The most time of one slice of a wait.
const SLICE: Duration = Duration::from_secs(1);
/// The time between two turns of the thread of an engine.
const TICK: Duration = Duration::from_millis(500);
/// The rest after a slice that ended early with nothing.
const PAUSE: Duration = Duration::from_millis(100);
/// How long a program can give no answer before a reader hears of it: a program that
/// starts or ends has no address for a moment.
const SILENT_GRACE: Duration = Duration::from_secs(2);

/// What a test can do in each compile of an engine, before the compile.
#[doc(hidden)]
pub type Probe = Arc<dyn Fn(&str) + Send + Sync>;

/// The page and the reason that it is not current, when there is something to give.
type Given = Result<Option<(ShownPage, Option<String>)>, ReadError>;

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The page of `path`, with `answers`, each the name of a question and its value. `path`
/// is a template (`<live folder>/_templates/ops/deploy.mds`) or a page file
/// (`<live folder>/ops/deploy.md`), which can be missing: both give the page `ops/deploy`.
///
/// Each call opens an [`Engine`], reads and closes it. For many reads, open one engine, or
/// run `mds start` for the folder.
///
/// ```no_run
/// # fn main() -> Result<(), mds_runtime::ReadError> {
/// let reading = mds_runtime::read("notes/deploy.md", &[("env", "prod")])?;
/// println!("{}", reading.text);
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// [`ReadError`].
pub fn read(path: impl AsRef<Path>, answers: &[(&str, &str)]) -> Result<Reading, ReadError> {
    let var = |name: &str| std::env::var_os(name);
    let limits = ReadLimits::default();
    read_path_from(var, Arc::new(SystemClock), path.as_ref(), answers, limits)
}

/// [`read`] with the variables of `var`, which give the state folder, the clock of the
/// engine and `limits`.
///
/// # Errors
///
/// [`ReadError`].
#[doc(hidden)]
pub fn read_path_from(
    var: impl FnMut(&str) -> Option<OsString>,
    clock: Arc<dyn Clock>,
    path: &Path,
    answers: &[(&str, &str)],
    limits: ReadLimits,
) -> Result<Reading, ReadError> {
    let (engine, page) = Engine::open_page_from(var, clock, path, limits)?;
    engine.read(&page, answers)
}

fn no_text_in_time() -> ReadError {
    ReadError::NoAnswer {
        text: None,
        version: None,
    }
}

fn state_path(var: impl FnMut(&str) -> Option<OsString>) -> Result<PathBuf, ReadError> {
    let base = user_base(var).map_err(|error| state_error(&error))?;
    Ok(base.join("mds"))
}

/// The live folder that holds `path`, and `path` below it: the recorded one, else the
/// nearest one that has templates.
fn folder_of(state: &Path, path: &Path) -> Result<(PathBuf, PathBuf), ReadError> {
    let found = StateFolder::look_at(state.to_owned()).map_err(|error| state_error(&error))?;
    if let Some(state) = found {
        match live_folder(&state, path) {
            Ok((folder, below)) => return Ok((folder.path().to_owned(), below)),
            Err(ReadError::NotInLiveFolder) => {}
            Err(error) => return Err(error),
        }
    }
    let above = path
        .ancestors()
        .skip(1)
        .take(MAX_FOLDERS_ABOVE)
        .find(|above| above.join(TEMPLATES).is_dir())
        .ok_or(ReadError::NotInLiveFolder)?;
    let below = path
        .strip_prefix(above)
        .map_err(|_| ReadError::NotInLiveFolder)?;
    Ok((above.to_owned(), below.to_owned()))
}

/// The name of the page `page`, which is written as the folder shows it: `ops/deploy.md`,
/// `ops/deploy` or the path of its template below the folder.
fn named(page: &str) -> Result<String, ReadError> {
    page_name(Path::new(page))
        .or_else(|| page_name(Path::new(&format!("{page}.md"))))
        .ok_or(ReadError::NoSuchPage)
}

/// A reader of the pages of one live folder, for many reads and for waits. Some threads can
/// use one engine at one time. A drop closes it.
///
/// An engine is of the process that opened it: after a `fork`, each call in the child gives
/// [`ReadError::Forked`].
///
/// ```no_run
/// use std::time::Duration;
///
/// # fn main() -> Result<(), mds_runtime::ReadError> {
/// let engine = mds_runtime::Engine::open("notes")?;
/// let first = engine.read("ops/deploy.md", &[])?;
/// let minute = Duration::from_secs(60);
/// if let Some(next) = engine.wait("ops/deploy.md", &[], Some(&first.version), minute)? {
///     println!("{}", next.text);
/// }
/// engine.close();
/// # Ok(())
/// # }
/// ```
#[non_exhaustive]
pub struct Engine {
    shared: Arc<Shared>,
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine").finish_non_exhaustive()
    }
}

impl Engine {
    /// An engine of the live folder `folder`: one that `mds start` kept, or one that has
    /// `_templates`.
    ///
    /// ```no_run
    /// # fn main() -> Result<(), mds_runtime::ReadError> {
    /// let engine = mds_runtime::Engine::open("notes")?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// [`ReadError::NotInLiveFolder`], and [`ReadError::State`] for a folder that
    /// `mds start` refuses.
    pub fn open(folder: impl AsRef<Path>) -> Result<Self, ReadError> {
        let var = |name: &str| std::env::var_os(name);
        let limits = ReadLimits::default();
        Self::open_from(var, Arc::new(SystemClock), folder, limits)
    }

    /// [`Engine::open`] with the variables of `var`, which give the state folder, the clock
    /// of the engine and `limits`.
    ///
    /// # Errors
    ///
    /// As [`Engine::open`].
    #[doc(hidden)]
    pub fn open_from(
        var: impl FnMut(&str) -> Option<OsString>,
        clock: Arc<dyn Clock>,
        folder: impl AsRef<Path>,
        limits: ReadLimits,
    ) -> Result<Self, ReadError> {
        Self::open_at(state_path(var)?, clock, folder.as_ref(), limits, None)
    }

    /// [`Engine::open_from`] with a `probe` in each compile.
    ///
    /// # Errors
    ///
    /// As [`Engine::open`].
    #[doc(hidden)]
    pub fn open_probed(
        var: impl FnMut(&str) -> Option<OsString>,
        clock: Arc<dyn Clock>,
        folder: impl AsRef<Path>,
        limits: ReadLimits,
        probe: Probe,
    ) -> Result<Self, ReadError> {
        let state = state_path(var)?;
        Self::open_at(state, clock, folder.as_ref(), limits, Some(probe))
    }

    /// The engine of the live folder that holds `path`, a template or a page file as for
    /// [`read()`], and the page of `path` as [`Engine::read`] takes it. So a caller of
    /// another language can read one page in slices, as [`read()`] does in one go.
    ///
    /// # Errors
    ///
    /// As [`read()`].
    #[doc(hidden)]
    pub fn open_page(path: impl AsRef<Path>) -> Result<(Self, String), ReadError> {
        let var = |name: &str| std::env::var_os(name);
        let limits = ReadLimits::default();
        Self::open_page_from(var, Arc::new(SystemClock), path, limits)
    }

    /// [`Engine::open_page`] with the variables of `var`, the clock and `limits`.
    ///
    /// # Errors
    ///
    /// As [`read()`].
    #[doc(hidden)]
    pub fn open_page_from(
        var: impl FnMut(&str) -> Option<OsString>,
        clock: Arc<dyn Clock>,
        path: impl AsRef<Path>,
        limits: ReadLimits,
    ) -> Result<(Self, String), ReadError> {
        let path = std::path::absolute(path).map_err(|_| ReadError::NotInLiveFolder)?;
        let state = state_path(var)?;
        let (folder, below) = folder_of(&state, &path)?;
        let name = page_name(&below).ok_or(ReadError::NoSuchPage)?;
        let engine = Self::open_at(state, clock, &folder, limits, None)?;
        // As a page file: a name can itself end as one does.
        Ok((engine, format!("{name}.md")))
    }

    fn open_at(
        state: PathBuf,
        clock: Arc<dyn Clock>,
        folder: &Path,
        limits: ReadLimits,
        probe: Option<Probe>,
    ) -> Result<Self, ReadError> {
        let root = folder
            .canonicalize()
            .ok()
            .filter(|root| root.is_dir())
            .ok_or(ReadError::NotInLiveFolder)?;
        let found = StateFolder::look_at(state.clone()).map_err(|error| state_error(&error))?;
        let recorded = match &found {
            Some(state) => state
                .recorded(&root)
                .map_err(|error| state_error(&error))?
                .is_some(),
            None => false,
        };
        if !recorded && !root.join(TEMPLATES).is_dir() {
            return Err(ReadError::NotInLiveFolder);
        }
        apart_from_state(&root, &state).map_err(|error| state_error(&error))?;
        let shared = Arc::new(Shared {
            process: std::process::id(),
            root,
            state,
            clock,
            limits,
            probe,
            closed: AtomicBool::new(false),
            own: Mutex::default(),
            silent: Mutex::default(),
            ticker: Mutex::default(),
        });
        // Refused here as a start would be: a program holds a folder inside or around.
        shared.holder()?;
        let (stop, stopped) = channel();
        let ticking = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name("mds-engine".to_owned())
            .spawn(move || ticking.keep_current(&stopped))
            .map_err(|error| {
                let cause = safe_inline(io_cause(&error));
                ReadError::State(format!("a thread can not start: {cause}"))
            })?;
        *held(&shared.ticker) = Some(Ticker { stop, thread });
        Ok(Self { shared })
    }

    /// The page `page`, as the folder shows it (`ops/deploy.md` or `ops/deploy`), with
    /// `answers`, each the name of a question and its value.
    ///
    /// ```no_run
    /// # fn main() -> Result<(), mds_runtime::ReadError> {
    /// # let engine = mds_runtime::Engine::open("notes")?;
    /// let reading = engine.read("ops/deploy.md", &[("env", "prod")])?;
    /// println!("{}", reading.text);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// [`ReadError`].
    pub fn read(&self, page: &str, answers: &[(&str, &str)]) -> Result<Reading, ReadError> {
        let limit = self.shared.limits.first_text;
        self.wait(page, answers, None, limit)?
            .ok_or_else(no_text_in_time)
    }

    /// [`Engine::read`] that waits, at most `limit`, for a version other than `seen`. With
    /// no `seen` it gives the page as soon as there is one. `None`: no change in time.
    ///
    /// ```no_run
    /// use std::time::Duration;
    ///
    /// # fn main() -> Result<(), mds_runtime::ReadError> {
    /// # let engine = mds_runtime::Engine::open("notes")?;
    /// # let seen = "";
    /// match engine.wait("ops/deploy.md", &[], Some(seen), Duration::from_secs(60))? {
    ///     Some(reading) => println!("{}", reading.text),
    ///     None => println!("no change"),
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// [`ReadError`]. A page that loses its answer, its yes or its value during the wait
    /// ends it with that error; [`ReadError::version`] then gives the next `seen`.
    pub fn wait(
        &self,
        page: &str,
        answers: &[(&str, &str)],
        seen: Option<&str>,
        limit: Duration,
    ) -> Result<Option<Reading>, ReadError> {
        self.shared.ready()?;
        self.shared.wait_for(&named(page)?, answers, seen, limit)
    }

    /// One slice of [`Engine::wait`], at most one second, so that a caller of another
    /// language can look for a signal between slices.
    ///
    /// # Errors
    ///
    /// As [`Engine::wait`].
    #[doc(hidden)]
    pub fn wait_slice(
        &self,
        page: &str,
        answers: &[(&str, &str)],
        seen: Option<&str>,
        slice: Duration,
    ) -> Result<Option<Reading>, ReadError> {
        self.shared.ready()?;
        let slice = slice.min(SLICE);
        self.shared.slice(&named(page)?, answers, seen, slice)
    }

    /// Whether a call can go on: not after a close, and not in a child of a fork. It
    /// takes no lock.
    ///
    /// # Errors
    ///
    /// [`ReadError::Closed`] and [`ReadError::Forked`].
    #[doc(hidden)]
    pub fn ready(&self) -> Result<(), ReadError> {
        self.shared.ready()
    }

    /// [`Engine::close`] while other threads can still hold the engine: their calls end
    /// with [`ReadError::Closed`].
    #[doc(hidden)]
    pub fn shut(&self) {
        // A child of a fork has no thread to end, and a lock can be held for ever.
        if !self.shared.forked() {
            self.shared.end_threads();
        }
    }

    /// End each thread of the engine. A request that runs is waited for, at most until its
    /// time limit. A drop does the same.
    ///
    /// ```no_run
    /// # fn main() -> Result<(), mds_runtime::ReadError> {
    /// let engine = mds_runtime::Engine::open("notes")?;
    /// engine.close();
    /// # Ok(())
    /// # }
    /// ```
    pub fn close(self) {
        drop(self);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if self.shared.forked() {
            // Nothing is dropped in the child: a drop would wait for threads that are not
            // there.
            std::mem::forget(Arc::clone(&self.shared));
        } else {
            self.shared.end_threads();
        }
    }
}

struct Shared {
    /// The process that opened the engine.
    process: u32,
    /// The canonical path of the live folder.
    root: PathBuf,
    /// The path of the state folder, which can be missing.
    state: PathBuf,
    clock: Arc<dyn Clock>,
    limits: ReadLimits,
    probe: Option<Probe>,
    closed: AtomicBool,
    own: Mutex<Own>,
    /// Since when the program of the folder gives no answer.
    silent: Mutex<Option<Instant>>,
    ticker: Mutex<Option<Ticker>>,
}

/// The publishers of the engine.
#[derive(Default)]
struct Own {
    /// The one that makes the pages, while no program holds the folder.
    local: Option<Arc<Local>>,
    /// Stopped ones whose threads can still run.
    retired: Vec<Arc<Local>>,
}

impl Own {
    fn retire(&mut self) {
        let Some(local) = self.local.take() else {
            return;
        };
        // Said before the stop: a reader that the stop wakes takes no stop text.
        local.retired.store(true, Ordering::SeqCst);
        // Its writer keeps no page, so no page is without its stop text.
        let _ = local.publisher.stop();
        self.retired.push(local);
    }
}

struct Ticker {
    stop: Sender<()>,
    thread: JoinHandle<()>,
}

/// Who gives the pages of the folder now.
enum Holder {
    Program(LiveFolder),
    /// No program; with the record of the folder, when it has one.
    Free(Option<LiveFolder>),
}

/// Where a turn reads.
enum Source {
    Program(LiveFolder),
    Local(Arc<Local>),
}

impl Shared {
    fn forked(&self) -> bool {
        std::process::id() != self.process
    }

    /// Before each lock: a child of a fork can find one held for ever.
    fn ready(&self) -> Result<(), ReadError> {
        if self.forked() {
            Err(ReadError::Forked)
        } else if self.closed.load(Ordering::SeqCst) {
            Err(ReadError::Closed)
        } else {
            Ok(())
        }
    }

    /// Who holds the folder now. An error for a program that holds a folder inside or
    /// around it.
    fn holder(&self) -> Result<Holder, ReadError> {
        let found = StateFolder::look_at(self.state.clone());
        let Some(state) = found.map_err(|error| state_error(&error))? else {
            return Ok(Holder::Free(None));
        };
        let held = match state.held_against(&self.root) {
            Ok(()) => false,
            Err(StateError::Held {
                relation: Relation::Same,
                ..
            }) => true,
            Err(error) => return Err(state_error(&error)),
        };
        let recorded = state
            .recorded(&self.root)
            .map_err(|error| state_error(&error))?;
        match (held, recorded) {
            (false, recorded) => Ok(Holder::Free(recorded)),
            (true, Some(folder)) => Ok(Holder::Program(folder)),
            (true, None) => Err(ReadError::State(
                "a program holds the folder, and the folder has no record".to_owned(),
            )),
        }
    }

    /// Where the pages are read now. While a program holds the folder, the engine has no
    /// publisher and sends nothing.
    fn page_giver(&self) -> Result<Source, ReadError> {
        let holder = self.holder();
        let mut own = held(&self.own);
        // A close that ran meanwhile: no publisher is made after it.
        self.ready()?;
        let recorded = match holder {
            Ok(Holder::Free(recorded)) => recorded,
            Ok(Holder::Program(folder)) => {
                own.retire();
                return Ok(Source::Program(folder));
            }
            Err(error) => {
                own.retire();
                return Err(error);
            }
        };
        let identity = identity_of(&self.root);
        let stale = own.local.as_ref().is_some_and(|local| {
            local.recorded != recorded.is_some() || local.identity != identity
        });
        if stale {
            own.retire();
        }
        if let Some(local) = &own.local {
            return Ok(Source::Local(Arc::clone(local)));
        }
        let local = Arc::new(self.launch_local(recorded)?);
        own.local = Some(Arc::clone(&local));
        Ok(Source::Local(local))
    }

    /// A publisher of the engine: it writes nothing, and its values stay in memory.
    fn launch_local(&self, recorded: Option<LiveFolder>) -> Result<Local, ReadError> {
        let has_record = recorded.is_some();
        let identity = identity_of(&self.root);
        let folder = match recorded {
            Some(folder) => folder,
            None => LiveFolder::unrecorded(self.root.clone(), &self.state)
                .map_err(|error| state_error(&error))?,
        };
        let folder = Arc::new(folder);
        // The stamp is taken before the read, so a yes that comes between them is seen.
        let (grant, yes) = if has_record {
            let stamp = yes_stamp(&folder);
            match Grant::read(&folder) {
                Ok(grant) => (grant, Some(Some(stamp))),
                Err(_) => (Grant::nothing(), Some(None)),
            }
        } else {
            (Grant::nothing(), None)
        };
        let fetcher = |policy| Fetcher::new(policy, &[]);
        let values = Values::in_memory(Arc::clone(&folder), Arc::clone(&self.clock), fetcher)
            .map_err(|error| ReadError::State(error.to_string()))?;
        let host = Host {
            clock: Arc::clone(&self.clock),
            writer: Arc::new(NoWriter),
            guard: Arc::new(EngineGuard(self.probe.clone())),
            permits: Permits::new(),
            own_port: 0,
        };
        let publisher = Publisher::launch_asked(Arc::clone(&folder), values, grant, host)
            .map_err(|error| ReadError::State(error.to_string()))?;
        let found = scan(folder.path(), &BTreeSet::new());
        publisher.set_pages(found.pages.clone());
        let now = Instant::now();
        let look = Look {
            pages: found.pages,
            files: found.files,
            yes,
            clocks: (self.clock.wall(), self.clock.mono()),
            hold: EmptyHold::default(),
            next: now + LOOK_EVERY,
        };
        Ok(Local {
            publisher,
            folder,
            identity,
            recorded: has_record,
            retired: AtomicBool::new(false),
            look: Mutex::new(look),
        })
    }

    /// The thread of the engine, until `stop` ends: it sees a program that takes the
    /// folder, and looks at the folder while the engine makes its pages.
    fn keep_current(&self, stop: &Receiver<()>) {
        while let Err(RecvTimeoutError::Timeout) = stop.recv_timeout(TICK) {
            {
                let mut own = held(&self.own);
                own.retired.retain(|local| !local.publisher.is_over());
                // An engine that makes no page has nothing to keep current.
                if own.local.is_none() {
                    continue;
                }
            }
            // An error is said to the next reader.
            if let Ok(Source::Local(local)) = self.page_giver() {
                local.look_again(self.clock.as_ref());
            }
        }
    }

    fn end_threads(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let ticker = held(&self.ticker).take();
        if let Some(Ticker { stop, thread }) = ticker {
            drop(stop);
            // One that panicked has ended.
            let _ = thread.join();
        }
        let locals = {
            let mut own = held(&self.own);
            own.retire();
            std::mem::take(&mut own.retired)
        };
        for local in locals {
            local.publisher.end_threads();
        }
    }

    /// [`Engine::wait`] for the page with the name `name`.
    fn wait_for(
        &self,
        name: &str,
        answers: &[(&str, &str)],
        seen: Option<&str>,
        limit: Duration,
    ) -> Result<Option<Reading>, ReadError> {
        let began = Instant::now();
        // Each pass takes a slice or a pause at least, so the limit ends the loop.
        loop {
            let left = limit.saturating_sub(began.elapsed());
            if let Some(reading) = self.slice(name, answers, seen, left.min(SLICE))? {
                return Ok(Some(reading));
            }
            if began.elapsed() >= limit {
                return Ok(None);
            }
        }
    }

    /// One turn of at most `slice`. A turn that ends early with nothing, as while a
    /// program ends, rests, so a loop of slices never runs hot.
    fn slice(
        &self,
        name: &str,
        answers: &[(&str, &str)],
        seen: Option<&str>,
        slice: Duration,
    ) -> Result<Option<Reading>, ReadError> {
        let began = Instant::now();
        let got = self.turn(name, answers, seen, slice)?;
        let took = began.elapsed();
        if got.is_none() && took < PAUSE {
            thread::sleep(PAUSE.min(slice.saturating_sub(took)));
        }
        Ok(got)
    }

    /// What a reader of the page `name` gets within `slice`: `None` while there is nothing
    /// but the version `seen`.
    fn turn(
        &self,
        name: &str,
        answers: &[(&str, &str)],
        seen: Option<&str>,
        slice: Duration,
    ) -> Result<Option<Reading>, ReadError> {
        self.ready()?;
        if !good_answers(answers) {
            return Err(ReadError::BadAnswers);
        }
        let given = match self.page_giver()? {
            Source::Program(folder) => self.asked_program(&folder, name, answers, seen, slice),
            Source::Local(local) => self.asked_local(&local, name, answers, seen, slice),
        };
        // A close that ran meanwhile.
        self.ready()?;
        let Some((shown, why)) = given? else {
            return Ok(None);
        };
        match reading(name, shown, why, self.clock.wall()) {
            Ok(reading) if Some(reading.version.as_str()) == seen => Ok(None),
            Err(error) if error.version().is_some() && error.version() == seen => Ok(None),
            got => got.map(Some),
        }
    }

    fn asked_program(
        &self,
        folder: &LiveFolder,
        name: &str,
        answers: &[(&str, &str)],
        seen: Option<&str>,
        slice: Duration,
    ) -> Given {
        // The protocol counts a wait in whole seconds: less than one is a look.
        let wait = if slice < SLICE { Duration::ZERO } else { slice };
        // A program that does not answer holds a call of the engine for a short time only.
        let limits = AskLimits {
            read: self.limits.ask.read.min(client::SLICE_ANSWER),
            ..self.limits.ask
        };
        let asked = client::ask_page(folder, name, answers, seen, Some(wait), &limits);
        match asked {
            Ok(answer) => {
                *held(&self.silent) = None;
                let why = answer.error;
                // A program that stops gives the folder free soon.
                // A text of the seen version goes on too: its end can be over.
                let shown = answer.shown.filter(|shown| shown.state != Kind::Stopped);
                Ok(shown.map(|shown| (shown, why)))
            }
            // It ended meanwhile.
            Err(AskError::NoProgram) => Ok(None),
            Err(AskError::NoAnswer { why, program })
                if program.as_deref().is_none_or(|version| version == PROGRAM) =>
            {
                let since = *held(&self.silent).get_or_insert_with(Instant::now);
                if since.elapsed() < SILENT_GRACE {
                    Ok(None)
                } else {
                    Err(ReadError::Silent { why, program })
                }
            }
            Err(error) => Err(error.into()),
        }
    }

    fn asked_local(
        &self,
        local: &Local,
        name: &str,
        answers: &[(&str, &str)],
        seen: Option<&str>,
        slice: Duration,
    ) -> Given {
        *held(&self.silent) = None;
        let until = Instant::now() + slice.max(PAUSE);
        let answers: Vec<(String, String)> = answers
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        let answered = match local.asked(name, &answers, until) {
            Ok(answered) => answered,
            Err(Unanswered::NoSuchPage) => return Err(ReadError::NoSuchPage),
            Err(Unanswered::NoPlace) => return Err(ReadError::TooManyReaders),
            // It stops, or it is busy: the next turn asks again.
            Err(Unanswered::Stopped | Unanswered::Silent) => return Ok(None),
        };
        let published = local.publisher.published();
        let waited = published.wait_answer(&answered, seen, until);
        // The stop texts of a retired publisher are not those of the folder.
        if local.retired.load(Ordering::SeqCst) {
            return Ok(None);
        }
        match waited {
            Waited::Changed(view) => {
                let answer = of_view(&view);
                Ok(answer.shown.map(|shown| (shown, answer.error)))
            }
            Waited::Gone => Err(ReadError::NoSuchPage),
            Waited::Same | Waited::Ended => Ok(None),
        }
    }
}

/// The identity of the folder at `root` now.
fn identity_of(root: &Path) -> Option<String> {
    DirIdentity::of(root)?.record_text()
}

/// A publisher of an engine and what its looks compare with.
struct Local {
    publisher: Publisher,
    folder: Arc<LiveFolder>,
    /// The identity of the folder, and whether it had a record, when this was made.
    identity: Option<String>,
    recorded: bool,
    retired: AtomicBool,
    look: Mutex<Look>,
}

struct Look {
    pages: Vec<PageSpec>,
    files: HashMap<PathBuf, FileStamp>,
    /// `None` with no record. Else the yes file as it was at the last read that worked.
    yes: Option<Option<FileStamp>>,
    clocks: (SystemTime, Instant),
    hold: EmptyHold,
    next: Instant,
}

impl Local {
    /// Ask the publisher for `name`; with no answers, `name` can also be the page of one
    /// answer of a list.
    fn asked(
        &self,
        name: &str,
        answers: &[(String, String)],
        until: Instant,
    ) -> Result<Answered, Unanswered> {
        let first = self.publisher.ask_answer(name, answers, until);
        if !matches!(first, Err(Unanswered::NoSuchPage)) || !answers.is_empty() {
            return first;
        }
        let one = name
            .rsplit_once('/')
            .and_then(|(list, _)| Some((list, parts_of(list, name)?)));
        let Some((list, (question, choice))) = one else {
            return first;
        };
        let answer = [(question.to_owned(), choice.to_owned())];
        let answered = self.publisher.ask_answer(list, &answer, until)?;
        // A page with no question has no page of an answer.
        if answered.is_on_demand() {
            Ok(answered)
        } else {
            Err(Unanswered::NoSuchPage)
        }
    }

    /// Tell the publisher what changed, when a look is due: the clock, the templates, the
    /// files that compiles read, and the yes.
    fn look_again(&self, clock: &dyn Clock) {
        // The real time: the clock of a test can stand still.
        let now = Instant::now();
        let mut look = held(&self.look);
        if now < look.next && look.hold.deadline().is_none_or(|at| at > now) {
            return;
        }
        look.next = now + LOOK_EVERY;
        if let Some(jump) = jumped(clock, &mut look.clocks) {
            self.publisher.recheck(jump);
        }
        let known = look.pages.iter().map(|page| page.name.clone()).collect();
        let found = scan(self.folder.path(), &known);
        let watched = self.publisher.watched();
        let Differs {
            changed, emptied, ..
        } = differs(&found, &look.files, &watched);
        if look.hold.on_rebuild(emptied, now) == HoldVerdict::Hold {
            return;
        }
        // The list goes first: a page that a file makes again can depend on it.
        if found.pages != look.pages {
            self.publisher.set_pages(found.pages.clone());
            look.pages = found.pages;
        }
        if !changed.is_empty() {
            watched.forget(&changed);
            self.publisher.files_changed(changed.into_iter().collect());
        }
        look.files = found.files;
        if let Some(then) = &mut look.yes {
            let read = || Grant::read(&self.folder);
            if let Some(grant) = other_yes(then, yes_stamp(&self.folder), read) {
                self.publisher.grant(grant);
            }
        }
        self.publisher.look_at_secrets();
    }
}

/// The writer of an engine: no page is a file.
struct NoWriter;

impl PageWriter for NoWriter {
    fn write(&self, _page: &str, _text: &str) -> Result<(), WriteRefused> {
        Ok(())
    }

    fn holds(&self, _page: &str) -> bool {
        false
    }

    fn shows_a_live_page(&self, _page: &str) -> bool {
        false
    }

    fn answers_of(&self, _page: &str) -> Vec<String> {
        Vec::new()
    }

    fn remove(&self, _page: &str) -> Result<(), WriteRefused> {
        Ok(())
    }
}

/// The catch of an engine around one compile: a panic is an error of that page alone, and
/// says nothing on the standard error.
struct EngineGuard(Option<Probe>);

impl Guard for EngineGuard {
    fn run(&self, page: &str, compile: &mut dyn FnMut()) -> bool {
        catching(AssertUnwindSafe(|| {
            if let Some(probe) = &self.0 {
                probe(page);
            }
            compile();
        }))
        .is_err()
    }
}
