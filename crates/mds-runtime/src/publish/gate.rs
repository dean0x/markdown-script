//! What Git says before a page is written or removed.
//!
//! Git is asked in a thread of the writer, never by the caller. A page whose answer is
//! not there, or no longer holds, is answered "later": it waits in a queue, the thread
//! asks about all pages in one go and then says which of the waiting ones can be tried
//! again. A "no" is given to the caller one time, and the try after that asks again.
//!
//! While Git holds its `index.lock`, a write waits, for one lock file at most as long as
//! the host says. After that Git is asked, and its answer decides.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::publisher::Ready;
use crate::repo::{ask, barred, in_repository, Admission, Answers, GitProgram, Question};

/// The time between two looks at a lock of Git.
const LOCK_POLL: Duration = Duration::from_millis(20);
/// The most lock files that one question waits for, one after the other.
const MAX_LOCKS: u32 = 6;
/// The shortest time between two questions.
const BETWEEN: Duration = Duration::from_millis(100);
/// How long the idle thread sleeps between two looks at its queue.
const IDLE: Duration = Duration::from_secs(1);
const NO_THREAD: &str = "the thread that asks Git can not start";

/// What the caller can do with a page now.
pub(super) enum Admit {
    Yes,
    /// Git is asked; the writer says when.
    Later,
    No(String),
}

struct Verdict {
    admission: Admission,
    /// The caller heard this "no".
    told: bool,
}

#[derive(Default)]
struct Inner {
    /// The pages that the block of the exclude file names.
    block: BTreeSet<String>,
    /// The pages that wait for a question.
    queue: BTreeSet<String>,
    /// The waiting pages of the question that runs.
    asking: BTreeSet<String>,
    /// The exclude file still names a page that left the block.
    outdated: bool,
    /// A question runs.
    busy: bool,
    verdicts: HashMap<String, Verdict>,
    /// The index of the repository, once Git told where it is.
    index: Option<PathBuf>,
    /// An `index.lock` that was waited for as long as one is.
    waited_out: Option<LockFile>,
    ready: Option<Arc<Ready>>,
    stopped: bool,
}

struct Shared {
    folder: PathBuf,
    id: String,
    git: GitProgram,
    lock_wait: Duration,
    inner: Mutex<Inner>,
    changed: Condvar,
}

pub(super) struct Gate {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

/// One lock file, apart from the next one of the same name.
type LockFile = (u64, u64);

fn lock_file(index: &Path) -> Option<LockFile> {
    let mut name = index.as_os_str().to_owned();
    name.push(".lock");
    let meta = fs::symlink_metadata(PathBuf::from(name)).ok()?;
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::MetadataExt as _;
        (meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let file = {
        let made = meta
            .created()
            .ok()
            .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
            .unwrap_or_default();
        (made.as_secs(), u64::from(made.subsec_nanos()))
    };
    Some(file)
}

impl Inner {
    /// The lock of Git that a write waits for now.
    fn held_lock(&self) -> Option<LockFile> {
        let lock = lock_file(self.index.as_deref()?)?;
        (self.waited_out != Some(lock)).then_some(lock)
    }
}

impl Shared {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pause<'a>(
        &'a self,
        inner: MutexGuard<'a, Inner>,
        length: Duration,
    ) -> MutexGuard<'a, Inner> {
        self.changed
            .wait_timeout(inner, length)
            .unwrap_or_else(PoisonError::into_inner)
            .0
    }

    /// Wait until Git holds no lock, or until one lock was there for `lock_wait`.
    fn wait_for_git_lock(&self) {
        let mut inner = self.inner();
        let Some(mut held) = inner.held_lock() else {
            return;
        };
        let (began, mut since) = (Instant::now(), Instant::now());
        let most = self.lock_wait.saturating_mul(MAX_LOCKS);
        while since.elapsed() < self.lock_wait && began.elapsed() < most {
            inner = self.pause(inner, LOCK_POLL);
            match inner.held_lock() {
                None => return,
                Some(now) if now != held => (held, since) = (now, Instant::now()),
                Some(_) => {}
            }
            if inner.stopped {
                return;
            }
        }
        inner.waited_out = Some(held);
    }

    /// Ask Git about `waiting`, the pages of the block and those with an answer.
    fn ask_now(&self, waiting: &BTreeSet<String>) -> Answers {
        let (pages, block) = {
            let inner = self.inner();
            let block: BTreeSet<String> = inner.block.union(waiting).cloned().collect();
            let pages: BTreeSet<String> =
                block.iter().chain(inner.verdicts.keys()).cloned().collect();
            (pages, block)
        };
        ask(
            &self.git,
            &Question {
                folder: &self.folder,
                id: &self.id,
                pages: &pages,
                block: &block,
                during: &|| {},
            },
        )
    }

    /// Keep `answers`, and give the pages that waited for one of them.
    fn keep(&self, answers: Answers, mut waiting: BTreeSet<String>) -> Vec<String> {
        let mut inner = self.inner();
        for (page, admission) in answers.pages {
            let waited = inner.queue.remove(&page) || waiting.contains(&page);
            let told = !waited && inner.verdicts.get(&page).is_some_and(|old| old.told);
            if waited {
                waiting.insert(page.clone());
            }
            inner.verdicts.insert(page, Verdict { admission, told });
        }
        if answers.index.is_some() {
            inner.index = answers.index;
        }
        waiting.into_iter().collect()
    }

    /// The work of the thread, until the writer is dropped.
    fn ask_while_open(&self) {
        let mut last: Option<Instant> = None;
        loop {
            let waiting = {
                let mut inner = self.inner();
                // Each pass waits for a page or the end.
                while inner.queue.is_empty() && !inner.outdated && !inner.stopped {
                    inner = self.pause(inner, IDLE);
                }
                if inner.stopped {
                    return;
                }
                (inner.outdated, inner.busy) = (false, true);
                inner.asking = std::mem::take(&mut inner.queue);
                inner.asking.clone()
            };
            if let Some(since) = last {
                thread::sleep(BETWEEN.saturating_sub(since.elapsed()));
            }
            self.wait_for_git_lock();
            let knew_index = self.inner().index.is_some();
            let mut answers = self.ask_now(&waiting);
            if !knew_index {
                // The first question tells where the index is, and so its lock.
                self.inner().index.clone_from(&answers.index);
                if self.inner().held_lock().is_some() {
                    self.wait_for_git_lock();
                    answers = self.ask_now(&waiting);
                }
            }
            last = Some(Instant::now());
            let asked = self.keep(answers, waiting);
            let ready = {
                let mut inner = self.inner();
                inner.asking.clear();
                inner.busy = false;
                self.changed.notify_all();
                let tell = !inner.stopped && !asked.is_empty();
                inner.ready.clone().filter(|_| tell)
            };
            if let Some(ready) = ready {
                (*ready)(asked);
            }
        }
    }
}

impl Gate {
    pub(super) fn new(folder: PathBuf, id: String, git: GitProgram, lock_wait: Duration) -> Self {
        Self {
            shared: Arc::new(Shared {
                folder,
                id,
                git,
                lock_wait,
                inner: Mutex::default(),
                changed: Condvar::new(),
            }),
            thread: Mutex::default(),
        }
    }

    pub(super) fn set_ready(&self, ready: Ready) {
        self.shared.inner().ready = Some(Arc::new(ready));
    }

    /// The block of the exclude file names `pages`.
    pub(super) fn set_block(&self, pages: BTreeSet<String>) {
        self.shared.inner().block = pages;
    }

    /// The folder has no file of ours for the page: the block does not name it from now
    /// on, so that Git reports a file of a person there.
    pub(super) fn leave(&self, page: &str) {
        {
            let mut inner = self.shared.inner();
            inner.queue.remove(page);
            inner.verdicts.remove(page);
            if !inner.block.remove(page) || !in_repository(&self.shared.folder) {
                return;
            }
            inner.outdated = true;
        }
        // With no thread the next start brings the block up to date.
        if self.start_thread() {
            self.shared.changed.notify_all();
        }
    }

    /// Whether the page can be written or removed now.
    pub(super) fn admit(&self, page: &str) -> Admit {
        let folder = &self.shared.folder;
        if let Some(why) = barred(folder, page) {
            return Admit::No(why.to_owned());
        }
        if !in_repository(folder) {
            return Admit::Yes;
        }
        {
            let mut inner = self.shared.inner();
            inner.block.insert(page.to_owned());
            let locked = inner.held_lock().is_some();
            if let Some(verdict) = inner.verdicts.get_mut(page) {
                if verdict.admission.holds() {
                    match &verdict.admission.answer {
                        Ok(()) if !locked => return Admit::Yes,
                        Err(why) if !verdict.told => {
                            verdict.told = true;
                            return Admit::No(why.clone());
                        }
                        _ => {}
                    }
                }
            }
            inner.queue.insert(page.to_owned());
        }
        if !self.start_thread() {
            return Admit::No(NO_THREAD.to_owned());
        }
        self.shared.changed.notify_all();
        Admit::Later
    }

    /// The refused pages whose answer of Git no longer holds, in name order.
    pub(super) fn changed_answers(&self) -> Vec<String> {
        // Each file that decided is looked at one time, also for a thousand pages.
        let mut now = HashMap::new();
        let inner = self.shared.inner();
        let mut changed: Vec<String> = inner
            .verdicts
            .iter()
            .filter(|(_, old)| old.told && old.admission.answer.is_err())
            .filter(|(_, old)| !old.admission.holds_in(&mut now))
            .map(|(page, _)| page.clone())
            .collect();
        changed.sort();
        changed
    }

    fn start_thread(&self) -> bool {
        let mut thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner);
        if thread.is_none() {
            let shared = Arc::clone(&self.shared);
            *thread = thread::Builder::new()
                .name("mds-git".to_owned())
                .spawn(move || shared.ask_while_open())
                .ok();
        }
        thread.is_some()
    }

    /// Bring the block up to date and ask Git about it, in the thread of the caller.
    ///
    /// # Errors
    ///
    /// The reason why no page can be written.
    pub(super) fn ask_at_start(&self) -> Result<(), String> {
        if !in_repository(&self.shared.folder) {
            return Ok(());
        }
        let answers = self.shared.ask_now(&BTreeSet::new());
        let failed = answers.failed.clone();
        // No page waits yet, so no one is told.
        self.shared.keep(answers, BTreeSet::new());
        failed.map_or(Ok(()), Err)
    }

    /// Wait, at most `limit`, until none of `pages` waits for a question.
    pub(super) fn wait_for_answers(&self, pages: &[String], limit: Duration) {
        let began = Instant::now();
        let mut inner = self.shared.inner();
        let waits = |inner: &Inner| {
            pages
                .iter()
                .any(|page| inner.queue.contains(page) || inner.asking.contains(page))
        };
        while waits(&inner) {
            let left = limit.saturating_sub(began.elapsed());
            if left.is_zero() {
                return;
            }
            inner = self.shared.pause(inner, left);
        }
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        let idle = {
            let mut inner = self.shared.inner();
            inner.stopped = true;
            inner.ready = None;
            !inner.busy
        };
        self.shared.changed.notify_all();
        let thread = self
            .thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        // A thread that asks Git ends by itself when Git does.
        if let Some(thread) = thread.filter(|_| idle) {
            let _ = thread.join();
        }
    }
}
