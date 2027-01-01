//! How a running live folder learns of a change: the regular look, and the watch.
//!
//! The look is the truth. At each turn, and after each word of the watch, it compares the
//! size, the time and the identity of: the templates, each file and folder that a compile
//! read or looked for, the pages, the yes file, and the live folder itself. It tells the
//! publisher only what changed. A look with no change reads no file, asks Git nothing,
//! compiles nothing, writes nothing and wakes the publisher for nothing.
//!
//! The watch only makes the look come sooner, so a lost event, a watch that fails or
//! hangs, or a system that can watch no more costs seconds and never a wrong page. All
//! calls of the watcher run on a thread of their own, which no one waits for. A new
//! watcher is made after a fault, never a second watch on an old one.
//!
//! A file that became empty, or went, is held for one second: an editor can write it
//! again. Words of the watch that come close together make one look.
//!
//! No lock is held during a look.

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::burst::{is_content_event, DebounceWindow, EmptyHold, HoldVerdict};
use crate::folder::{left_over, named_pages, scan, write_ignore, Notes, Root, Scan, TEMPLATES};
use crate::publish::{OnDisk, Writer};
use crate::publisher::{Jump, PageSpec, PageWriter, Publisher};
use crate::refresh::Clock;
use crate::repo::FileStamp;
use crate::snapshot::Watched;
use crate::state::LiveFolder;
use crate::text::{io_cause, safe_inline};
use crate::trust::Grant;
use crate::write::DirIdentity;

/// The time between two looks.
pub const LOOK_EVERY: Duration = Duration::from_secs(2);
/// The quiet time after the last word of the watch before the look comes.
const QUIET: Duration = Duration::from_millis(100);
/// The clock of the computer and the steady clock can differ by this much between two
/// looks; more is a sleep or a clock that was set.
const JUMP: Duration = Duration::from_secs(5);
/// The wait before the next new watcher, at first and at most.
const FIRST_AGAIN: Duration = Duration::from_secs(1);
const LONGEST_AGAIN: Duration = Duration::from_secs(5 * 60);
const NO_THREAD: &str = "the thread of the watch can not start";

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

// ── The watch ───────────────────────────────────────────────────────────────

/// One folder to watch, with or without its subfolders.
pub struct Watch {
    pub folder: PathBuf,
    pub subfolders: bool,
}

/// What makes the watchers of a folder. Each call comes from the thread of the watch.
pub trait Watchers: Send + 'static {
    /// Watch `watches`, and tell `heard` of each change until the watcher is dropped.
    ///
    /// # Errors
    ///
    /// Why nothing can be watched.
    fn watch(&mut self, watches: &[Watch], heard: Heard) -> Result<Box<dyn Send>, String>;
}

/// The watchers of the system.
pub struct SystemWatchers;

impl Watchers for SystemWatchers {
    fn watch(&mut self, watches: &[Watch], heard: Heard) -> Result<Box<dyn Send>, String> {
        let failed = |error: notify::Error| match error.kind {
            notify::ErrorKind::Io(error) => safe_inline(io_cause(&error)),
            notify::ErrorKind::MaxFilesWatch => "the system can watch no more files".to_owned(),
            _ => "the system can not watch the folder".to_owned(),
        };
        let handler = move |event: notify::Result<notify::Event>| match event {
            // Read before the kind: each kind can say that events were lost.
            Ok(event) if event.need_rescan() => heard.rescan(),
            Ok(event) if is_content_event(&event.kind) => heard.changed(),
            Ok(_) => {}
            Err(_) => heard.failed(),
        };
        let config = Config::default().with_follow_symlinks(false);
        let mut watcher = RecommendedWatcher::new(handler, config).map_err(failed)?;
        for watch in watches {
            let mode = if watch.subfolders {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            watcher.watch(&watch.folder, mode).map_err(failed)?;
        }
        Ok(Box::new(watcher))
    }
}

/// What one watcher said since the last look.
#[derive(Default)]
struct Ears {
    changed: AtomicBool,
    broken: AtomicBool,
}

/// Where a watcher says what it saw. No call blocks.
#[derive(Clone)]
pub struct Heard {
    ears: Arc<Ears>,
    wake: SyncSender<Message>,
}

impl Heard {
    fn wake(&self) {
        // A message that waits wakes the look too.
        let _ = self.wake.try_send(Message::Heard);
    }

    /// A file below a watched folder changed.
    pub fn changed(&self) {
        self.ears.changed.store(true, Ordering::SeqCst);
        self.wake();
    }

    /// Events were lost.
    pub fn rescan(&self) {
        self.ears.broken.store(true, Ordering::SeqCst);
        self.wake();
    }

    /// The watcher has a fault.
    pub fn failed(&self) {
        self.rescan();
    }
}

/// Whether the folder is watched. A folder that is not is still looked at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Watching {
    On,
    /// With the reason.
    Off(String),
}

/// One order to the thread of the watch.
struct Arm {
    watches: Vec<Watch>,
    heard: Heard,
}

/// The side of the watch that the look holds.
struct Watcher {
    /// `None`: the watch is switched off, or has no thread.
    orders: Option<Sender<Arm>>,
    state: Arc<Mutex<Watching>>,
    /// A watcher is being made.
    arming: Arc<AtomicBool>,
    ears: Arc<Ears>,
    wake: SyncSender<Message>,
    /// A new watcher is wanted.
    wanted: bool,
    again_at: Instant,
    wait: Duration,
    /// A template changed and the watch said nothing, at the last look.
    missed: bool,
    templates: Option<DirIdentity>,
}

impl Watcher {
    fn for_looks(
        watchers: Option<Box<dyn Watchers>>,
        wake: SyncSender<Message>,
        now: Instant,
    ) -> Self {
        let off = |why: &str| Watching::Off(why.to_owned());
        let asked = watchers.is_some();
        let state = Arc::new(Mutex::new(off("the watch is switched off")));
        let arming = Arc::new(AtomicBool::new(false));
        let orders = watchers.and_then(|mut watchers| {
            let (orders, inbox) = std::sync::mpsc::channel::<Arm>();
            let (state, arming) = (Arc::clone(&state), Arc::clone(&arming));
            let work = move || {
                let mut watcher = None;
                for order in inbox {
                    // The old one goes first: a new watcher is never a second watch.
                    drop(watcher.take());
                    let heard = order.heard.clone();
                    let now = match watchers.watch(&order.watches, order.heard) {
                        Ok(made) => {
                            watcher = Some(made);
                            Watching::On
                        }
                        Err(why) => {
                            heard.ears.broken.store(true, Ordering::SeqCst);
                            Watching::Off(why)
                        }
                    };
                    *held(&state) = now;
                    arming.store(false, Ordering::SeqCst);
                }
            };
            let spawned = thread::Builder::new()
                .name("mds-watch".to_owned())
                .spawn(work);
            spawned.ok().map(|_| orders)
        });
        if asked {
            let why = if orders.is_some() {
                "the watch is not made yet"
            } else {
                NO_THREAD
            };
            *held(&state) = off(why);
        }
        Self {
            wanted: orders.is_some(),
            orders,
            state,
            arming,
            ears: Arc::default(),
            wake,
            again_at: now,
            wait: FIRST_AGAIN,
            missed: false,
            templates: None,
        }
    }

    fn state(&self) -> Watching {
        held(&self.state).clone()
    }

    /// Note what the watcher said since the last look, and what the look found.
    /// `templates`: a template changed.
    fn heard(&mut self, templates: bool) {
        let heard = self.ears.changed.swap(false, Ordering::SeqCst);
        if self.ears.broken.swap(false, Ordering::SeqCst) {
            self.wanted = true;
        }
        // A change that the watch did not tell of by the next look: the watcher is deaf.
        if std::mem::take(&mut self.missed) && !heard {
            self.wanted = true;
        } else if heard {
            self.wait = FIRST_AGAIN;
        }
        self.missed = templates && !heard && self.state() == Watching::On;
    }

    /// Make a new watcher of `root` if one is wanted and it is time for it.
    fn arm(&mut self, root: &Path, now: Instant, tally: &Tally) {
        let Some(orders) = &self.orders else { return };
        let templates = root.join(TEMPLATES);
        let identity = DirIdentity::of(&templates);
        if identity != self.templates {
            self.wanted = true;
        }
        if !self.wanted || now < self.again_at || self.arming.swap(true, Ordering::SeqCst) {
            return;
        }
        self.wanted = false;
        tally.watchers.fetch_add(1, Ordering::Relaxed);
        self.templates = identity;
        self.again_at = now + self.wait;
        self.wait = self.wait.saturating_mul(2).min(LONGEST_AGAIN);
        // What an old watcher still says does not count.
        self.ears = Arc::default();
        let mut watches = vec![Watch {
            folder: root.to_owned(),
            subfolders: false,
        }];
        if identity.is_some() {
            watches.push(Watch {
                folder: templates,
                subfolders: true,
            });
        }
        let heard = Heard {
            ears: Arc::clone(&self.ears),
            wake: self.wake.clone(),
        };
        // A thread that ended takes no order: the look goes on alone.
        let _ = orders.send(Arm { watches, heard });
    }
}

// ── The look ────────────────────────────────────────────────────────────────

/// What the looks of a folder did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub looks: u64,
    /// The time of all looks together.
    pub look_time: Duration,
    /// The messages that the looks sent to the publisher.
    pub told: u64,
    /// The times that the content of a file was read, by a compile or the writer.
    pub reads: u64,
    /// The new watchers that were asked for.
    pub watchers: u64,
}

#[derive(Default)]
struct Tally {
    looks: AtomicU64,
    look_nanos: AtomicU64,
    told: AtomicU64,
    watchers: AtomicU64,
}

/// What a look compares with, and whom it tells.
pub(crate) struct Looker {
    pub(crate) folder: Arc<LiveFolder>,
    pub(crate) root: Root,
    pub(crate) writer: Arc<Writer>,
    pub(crate) publisher: Arc<Publisher>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) notes: Arc<Mutex<Notes>>,
    /// The pages that the publisher has.
    pub(crate) pages: Vec<PageSpec>,
    /// Each folder below `_templates` was looked at.
    pub(crate) complete: bool,
    /// Each file below `_templates`, as the publisher learned of it.
    pub(crate) files: HashMap<PathBuf, FileStamp>,
    /// `None` for a run with a list of addresses. Else the yes file as it was at the
    /// last read that worked, `None` inside while there was none.
    pub(crate) yes: Option<Option<FileStamp>>,
    /// The pages that `.ignore` names.
    pub(crate) ignored: BTreeSet<String>,
}

/// What a look keeps from one turn to the next.
struct Memory {
    watched: Arc<Watched>,
    hold: EmptyHold,
    clocks: (SystemTime, Instant),
    gone: bool,
    /// The recorded pages with no template at the last look.
    left: BTreeSet<String>,
    /// The pages of the last look that did not have their text, each as it was.
    differ: HashMap<String, (OnDisk, FileStamp, u64)>,
    /// The pages of the last look that Git can be asked about again.
    again: BTreeSet<String>,
}

/// The files of `now` that are new, gone or another one, and whether one of them was not
/// empty and is now empty or gone.
fn compare<'a>(
    then: impl Iterator<Item = (&'a PathBuf, Option<&'a FileStamp>)>,
    now: impl Fn(&Path) -> FileStamp,
    changed: &mut BTreeSet<PathBuf>,
    emptied: &mut bool,
) {
    for (path, then) in then {
        let now = now(path);
        if then != Some(&now) {
            let had = then.and_then(FileStamp::bytes).is_some_and(|had| had > 0);
            *emptied |= had && now.bytes().is_none_or(|bytes| bytes == 0);
            changed.insert(path.clone());
        }
    }
}

/// Where the clock of the computer went, when it and the steady clock went apart since
/// `clocks`, which get the time of now.
pub(crate) fn jumped(clock: &dyn Clock, clocks: &mut (SystemTime, Instant)) -> Option<Jump> {
    let (wall, mono) = (clock.wall(), clock.mono());
    let (then, since) = std::mem::replace(clocks, (wall, mono));
    let steady = mono.saturating_duration_since(since);
    let (apart, jump) = match wall.duration_since(then) {
        Ok(passed) if passed > steady => (passed.saturating_sub(steady), Jump::Forward),
        Ok(passed) => (steady.saturating_sub(passed), Jump::Back),
        Err(back) => (back.duration().saturating_add(steady), Jump::Back),
    };
    (apart > JUMP).then_some(jump)
}

/// What a scan and the reads of the compiles show as changed.
pub(crate) struct Differs {
    pub(crate) changed: BTreeSet<PathBuf>,
    /// A file that was not empty is empty or gone.
    pub(crate) emptied: bool,
    /// A file below `_templates` is new, gone or another one.
    pub(crate) templates: bool,
}

/// What differs in the scan `found` from the templates of `then`, and in the files that
/// the compiles read from what `watched` says of them.
pub(crate) fn differs(
    found: &Scan,
    then: &HashMap<PathBuf, FileStamp>,
    watched: &Watched,
) -> Differs {
    let now = |path: &Path| {
        let scanned = found.files.get(path).cloned();
        scanned.unwrap_or_else(|| FileStamp::of(path))
    };
    // The scan has the stamp of a link itself, and a compile that of its target.
    let as_read = |path: &Path| {
        if found.links.contains(path) {
            FileStamp::of(path)
        } else {
            now(path)
        }
    };
    let (mut changed, mut emptied) = (BTreeSet::new(), false);
    let known = then.iter().map(|(path, then)| (path, Some(then)));
    compare(known, now, &mut changed, &mut emptied);
    let new = found.files.keys().filter(|path| !then.contains_key(*path));
    changed.extend(new.cloned());
    let templates = !changed.is_empty();
    let read = watched.list();
    let read_then = read.iter().map(|(path, then)| (path, then.as_ref()));
    compare(read_then, as_read, &mut changed, &mut emptied);
    Differs {
        changed,
        emptied,
        templates,
    }
}

impl Looker {
    fn tell(&self, tally: &Tally) {
        tally.told.fetch_add(1, Ordering::Relaxed);
    }

    fn look(&mut self, memory: &mut Memory, watcher: &mut Watcher, tally: &Tally) {
        if let Some(jump) = jumped(self.clock.as_ref(), &mut memory.clocks) {
            self.publisher.recheck(jump);
            self.tell(tally);
        }
        let gone = self.folder.identity_now().as_deref() != Some(self.folder.identity());
        if gone != memory.gone {
            memory.gone = gone;
            self.publisher.pause(gone);
            self.tell(tally);
            held(&self.notes).gone = gone;
            watcher.wanted = !gone;
        }
        // No write into another folder, and no look at it. A held change has no end there.
        if gone {
            memory.hold = EmptyHold::default();
            return;
        }

        let known = self.pages.iter().map(|page| page.name.clone()).collect();
        let found = scan(&self.root.path, &known);
        let Differs {
            changed,
            emptied,
            templates,
        } = differs(&found, &self.files, &memory.watched);

        // A held change was told of when its hold began.
        let held_before = memory.hold.deadline().is_some();
        watcher.heard(templates && !held_before);
        if memory.hold.on_rebuild(emptied, self.clock.mono()) == HoldVerdict::Hold {
            return;
        }
        self.publish(memory, found, changed, tally);
        self.look_after_pages(memory, tally);
    }

    /// Tell the publisher what is new.
    fn publish(
        &mut self,
        memory: &mut Memory,
        found: Scan,
        changed: BTreeSet<PathBuf>,
        tally: &Tally,
    ) {
        // The list goes first: a page that a file makes again can depend on it.
        if found.pages != self.pages {
            self.writer.set_pages(&found.pages);
            self.publisher.set_pages(found.pages.clone());
            self.tell(tally);
            self.pages.clone_from(&found.pages);
        }
        if !changed.is_empty() {
            memory.watched.forget(&changed);
            self.publisher.files_changed(changed.into_iter().collect());
            self.tell(tally);
        }
        self.files = found.files;
        self.complete = found.complete;
        if let Some(then) = &mut self.yes {
            let read = || Grant::read(&self.folder);
            if let Some(grant) = other_yes(then, yes_stamp(&self.folder), read) {
                self.publisher.grant(grant);
                self.tell(tally);
            }
        }
        // Also in a run with a list, whose yes does not change.
        self.publisher.look_at_secrets();
        let mut notes = held(&self.notes);
        notes.pages.clone_from(&found.pages);
        notes.refused.clone_from(&found.refused);
        notes.limit.clone_from(&found.limit);
        notes.full = memory.watched.is_full();
    }

    /// The pages themselves: those with no template, those that did not stay as they were
    /// written, and `.ignore`.
    fn look_after_pages(&mut self, memory: &mut Memory, tally: &Tally) {
        // The publisher removes the pages that it knows at once: only one that is still
        // there at the next look is removed here.
        let left = left_over(&self.root.path, &self.pages, self.complete, &self.writer);
        let left: BTreeSet<String> = left.into_iter().collect();
        for page in left.intersection(&memory.left) {
            // One that could not be removed is tried by the rules of the writer.
            if !self.writer.removal_waits(page) {
                let _ = self.writer.remove(page);
            }
        }
        memory.left = left;
        self.writer.retry_removals();

        let mut again: Vec<String> = Vec::new();
        let differ: HashMap<String, (OnDisk, FileStamp, u64)> = self
            .writer
            .not_on_disk()
            .into_iter()
            .map(|(page, differs)| {
                let stamp = FileStamp::of(&self.root.path.join(format!("{page}.md")));
                let now = (differs, stamp, self.writer.times_written(&page));
                (page, now)
            })
            .collect();
        // Only a new answer: a page that can not be written is not tried at each look.
        let new = differ
            .iter()
            .filter(|(page, now)| memory.differ.get(*page) != Some(now));
        again.extend(new.map(|(page, _)| page.clone()));
        memory.differ = differ;
        let answered: BTreeSet<String> = self.writer.to_try_again().into_iter().collect();
        again.extend(answered.difference(&memory.again).cloned());
        memory.again = answered;
        if !again.is_empty() {
            self.publisher.write_again(again);
            self.tell(tally);
        }

        let named = named_pages(&self.pages, &self.writer);
        if named != self.ignored {
            let written = write_ignore(&self.root, &self.folder, &named);
            let mut notes = held(&self.notes);
            notes.ignore(written);
            self.ignored = named;
        }
    }
}

/// The yes to work under from now on, when its file is not as it was. The stamp is noted
/// only with a read that works, so a look that can not read tries again.
pub(crate) fn other_yes(
    then: &mut Option<FileStamp>,
    now: FileStamp,
    read: impl FnOnce() -> io::Result<Grant>,
) -> Option<Grant> {
    if then.as_ref() == Some(&now) {
        return None;
    }
    let grant = read().ok()?;
    *then = Some(now);
    Some(grant)
}

/// The yes file of `folder`, as it is now.
pub(crate) fn yes_stamp(folder: &LiveFolder) -> FileStamp {
    FileStamp::of(&folder.state_file("yes.json").path)
}

// ── The thread of the look ──────────────────────────────────────────────────

enum Message {
    Heard,
    Look(Sender<()>),
    Stop,
}

/// The thread of the looks of one folder.
pub(crate) struct Changes {
    orders: SyncSender<Message>,
    thread: Mutex<Option<JoinHandle<()>>>,
    watching: Arc<Mutex<Watching>>,
    tally: Arc<Tally>,
    writer: Arc<Writer>,
    watched: Arc<Watched>,
}

struct Turns {
    looker: Looker,
    memory: Memory,
    watcher: Watcher,
    tally: Arc<Tally>,
    every: Duration,
}

impl Turns {
    fn look(&mut self) {
        let began = Instant::now();
        self.looker
            .look(&mut self.memory, &mut self.watcher, &self.tally);
        self.watcher.arm(
            &self.looker.root.path,
            self.looker.clock.mono(),
            &self.tally,
        );
        let nanos = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.tally.look_nanos.fetch_add(nanos, Ordering::Relaxed);
        self.tally.looks.fetch_add(1, Ordering::SeqCst);
    }

    /// When the next look is due, with no other word.
    fn due(&self, next: Instant, window: Option<&DebounceWindow>) -> Instant {
        let held = self.memory.hold.deadline().map(|until| {
            Instant::now() + until.saturating_duration_since(self.looker.clock.mono())
        });
        let window = window.map(DebounceWindow::deadline);
        [held, window]
            .into_iter()
            .flatten()
            .fold(next, Instant::min)
    }

    /// Look until the order to stop.
    fn take_turns(mut self, orders: &Receiver<Message>) {
        self.watcher.arm(
            &self.looker.root.path,
            self.looker.clock.mono(),
            &self.tally,
        );
        let mut next = Instant::now() + self.every;
        let mut window: Option<DebounceWindow> = None;
        loop {
            let wait = self
                .due(next, window.as_ref())
                .saturating_duration_since(Instant::now());
            let asked = match orders.recv_timeout(wait) {
                Ok(Message::Heard) => {
                    let now = Instant::now();
                    window
                        .get_or_insert_with(|| DebounceWindow::open(QUIET, now))
                        .on_content(now);
                    None
                }
                Ok(Message::Look(done)) => Some(done),
                Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => None,
            };
            let now = Instant::now();
            let quiet = window.as_ref().is_some_and(|w| w.classify(now).is_some());
            let held = self.memory.hold.deadline();
            let held = held.is_some_and(|until| until <= self.looker.clock.mono());
            if asked.is_some() || quiet || held || now >= next {
                self.look();
                window = None;
                next = Instant::now() + self.every;
            }
            if let Some(done) = asked {
                // A test that asked and left hears nothing.
                let _ = done.send(());
            }
        }
    }
}

impl Changes {
    /// Look at the folder of `looker` each `every`, and after each word of a watcher of
    /// `watchers`.
    ///
    /// # Errors
    ///
    /// The thread of the looks can not start.
    pub(crate) fn begin_looks(
        looker: Looker,
        every: Duration,
        watchers: Option<Box<dyn Watchers>>,
    ) -> std::io::Result<Self> {
        let (orders, inbox) = sync_channel(1);
        let now = looker.clock.mono();
        let watcher = Watcher::for_looks(watchers, orders.clone(), now);
        let watching = Arc::clone(&watcher.state);
        let tally: Arc<Tally> = Arc::default();
        let watched = looker.publisher.watched();
        let writer = Arc::clone(&looker.writer);
        let turns = Turns {
            memory: Memory {
                watched: Arc::clone(&watched),
                hold: EmptyHold::default(),
                clocks: (looker.clock.wall(), now),
                gone: false,
                left: BTreeSet::new(),
                differ: HashMap::new(),
                again: BTreeSet::new(),
            },
            looker,
            watcher,
            tally: Arc::clone(&tally),
            every,
        };
        let thread = thread::Builder::new()
            .name("mds-look".to_owned())
            .spawn(move || turns.take_turns(&inbox))?;
        Ok(Self {
            orders,
            thread: Mutex::new(Some(thread)),
            watching,
            tally,
            writer,
            watched,
        })
    }

    /// Where the state of the watch is, for the status of the address.
    pub(crate) fn watching_now(&self) -> Arc<Mutex<Watching>> {
        Arc::clone(&self.watching)
    }

    pub(crate) fn counts(&self) -> Counts {
        Counts {
            looks: self.tally.looks.load(Ordering::SeqCst),
            look_time: Duration::from_nanos(self.tally.look_nanos.load(Ordering::Relaxed)),
            told: self.tally.told.load(Ordering::Relaxed),
            reads: self.writer.reads() + self.watched.reads(),
            watchers: self.tally.watchers.load(Ordering::Relaxed),
        }
    }

    /// Look now, and wait at most `limit` for the end of it. `false`: it did not end.
    pub(crate) fn look_now(&self, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        let (done, ended) = std::sync::mpsc::channel();
        let mut order = Message::Look(done);
        loop {
            match self.orders.try_send(order) {
                Ok(()) => break,
                Err(TrySendError::Full(back)) if Instant::now() < end => order = back,
                Err(_) => return false,
            }
            thread::sleep(Duration::from_millis(1));
        }
        ended
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .is_ok()
    }

    /// End the looks. The thread of the watch is not waited for.
    pub(crate) fn stop(&self) {
        let Some(thread) = held(&self.thread).take() else {
            return;
        };
        // A thread of looks that ended takes no order.
        let _ = self.orders.send(Message::Stop);
        let _ = thread.join();
    }
}

/// The thread of the looks holds the publisher, so a run that is dropped must end it.
impl Drop for Changes {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_yes_that_can_not_be_read_is_read_again_at_the_next_look() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("yes.json");
        let stamp = || FileStamp::of(&file);
        let mut then = Some(stamp());
        std::fs::write(&file, "{}").unwrap();
        let fails = || Err(io::Error::from(io::ErrorKind::PermissionDenied));

        assert!(other_yes(&mut then, stamp(), fails).is_none());

        assert!(other_yes(&mut then, stamp(), || Ok(Grant::nothing())).is_some());
        assert!(other_yes(&mut then, stamp(), || Ok(Grant::nothing())).is_none());
    }
}
