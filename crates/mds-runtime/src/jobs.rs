//! The compiles of a live folder: the permits of the program, the guard of the host,
//! and the queue and the threads of one folder.
//!
//! One round asks what the page sends, checks the yes and only then compiles with the
//! values that the rounds before it asked for. It sends nothing and waits for nothing.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use mds::{
    compile_step_virtual_fs, inspect_runtime_header, list_sends_virtual_fs, CompileOptions,
    CompileResult, Date, EntrySends, FileSystem as _, MdsError, Request, RequestId, RuntimeHeader,
};
use mds_fetch::{Driven, Driver};

use crate::page::Source;
use crate::refresh::{Given, Mark};
use crate::snapshot::Files;
use crate::trust::{self, Check, Grant};

/// The most compiles of the program at one time.
pub const MAX_COMPILES: usize = 4;
/// The most compiles of one folder at one time: less than all, so a folder whose
/// compiles do not end leaves room for another one.
pub const MAX_COMPILES_OF_FOLDER: usize = 3;
/// The most compiles of one page at one time: a new one can start while an old one runs.
const MAX_RUNS_OF_PAGE: usize = 2;

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The compiles of the program. The host makes one and gives it to each folder.
pub struct Permits {
    taken: Mutex<usize>,
    freed: Condvar,
}

impl fmt::Debug for Permits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Permits").finish_non_exhaustive()
    }
}

impl Permits {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            taken: Mutex::new(0),
            freed: Condvar::new(),
        })
    }

    /// Wait for a permit; `None` when `stopping` is set.
    fn permit_for(&self, stopping: &AtomicBool) -> Option<Permit<'_>> {
        let mut taken = held(&self.taken);
        while *taken >= MAX_COMPILES && !stopping.load(Ordering::SeqCst) {
            taken = self
                .freed
                .wait(taken)
                .unwrap_or_else(PoisonError::into_inner);
        }
        if stopping.load(Ordering::SeqCst) {
            return None;
        }
        *taken += 1;
        Some(Permit(self))
    }

    /// Let each waiting thread look at its stop flag.
    pub(crate) fn wake(&self) {
        // Under the lock, so a thread that just looked is already waiting.
        let _taken = held(&self.taken);
        self.freed.notify_all();
    }
}

struct Permit<'a>(&'a Permits);

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut taken = held(&self.0.taken);
        *taken = taken.saturating_sub(1);
        self.0.freed.notify_all();
    }
}

/// The catch of the host around one compile.
pub trait Guard: Send + Sync + 'static {
    /// Run `compile`, which makes the page `page`. `true`: it panicked.
    fn run(&self, page: &str, compile: &mut dyn FnMut()) -> bool;
}

/// One round of the compile of one page.
pub(crate) struct Work {
    pub(crate) page: String,
    pub(crate) revision: u64,
    pub(crate) mark: Mark,
    pub(crate) entry: PathBuf,
    pub(crate) files: Files,
    pub(crate) driver: Arc<Driver>,
    pub(crate) grant: Arc<Grant>,
    pub(crate) own_port: u16,
    pub(crate) day: Date,
    /// The values that the rounds before this one asked for.
    pub(crate) values: HashMap<RequestId, (Source, Given)>,
}

/// What one round gave.
pub(crate) enum Round {
    NeedsYes(Vec<EntrySends>),
    Refused(trust::Refused),
    Missing(Vec<Request>),
    Done(Box<CompileResult>),
    Failed(MdsError),
    Panicked,
}

pub(crate) struct Finished {
    pub(crate) page: String,
    pub(crate) revision: u64,
    pub(crate) mark: Mark,
    pub(crate) files: Files,
    pub(crate) day: Date,
    pub(crate) values: HashMap<RequestId, (Source, Given)>,
    /// The module key of the template; empty when it was not found.
    pub(crate) template: String,
    pub(crate) header: RuntimeHeader,
    pub(crate) sends: Option<Vec<EntrySends>>,
    pub(crate) round: Round,
}

#[derive(Default)]
struct Queue {
    /// At most one round of each page, in the order in which they came.
    waiting: Vec<Work>,
    running: HashMap<String, usize>,
}

impl Queue {
    /// The first round that may start now.
    fn next(&self) -> Option<usize> {
        self.waiting
            .iter()
            .position(|work| self.running.get(&work.page) < Some(&MAX_RUNS_OF_PAGE))
    }
}

#[derive(Default)]
pub(crate) struct Jobs {
    queue: Mutex<Queue>,
    changed: Condvar,
    stopping: AtomicBool,
}

impl Jobs {
    /// Queue `work` in the place of the waiting round of its page. `true`: the queue
    /// is longer now.
    pub(crate) fn push(&self, work: Work) -> bool {
        let mut queue = held(&self.queue);
        let more = match queue
            .waiting
            .iter_mut()
            .find(|known| known.page == work.page)
        {
            Some(known) => {
                *known = work;
                false
            }
            None => {
                queue.waiting.push(work);
                true
            }
        };
        self.changed.notify_all();
        more
    }

    /// Drop the waiting round of `page`. `true`: there was one.
    pub(crate) fn remove(&self, page: &str) -> bool {
        let mut queue = held(&self.queue);
        let before = queue.waiting.len();
        queue.waiting.retain(|work| work.page != page);
        queue.waiting.len() < before
    }

    pub(crate) fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        let mut queue = held(&self.queue);
        queue.waiting.clear();
        self.changed.notify_all();
    }

    /// Wait for a round that may start. `false`: the folder stops.
    fn ready(&self) -> bool {
        let mut queue = held(&self.queue);
        while queue.next().is_none() && !self.stopping.load(Ordering::SeqCst) {
            queue = self
                .changed
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
        !self.stopping.load(Ordering::SeqCst)
    }

    fn next_work(&self) -> Option<Work> {
        let mut queue = held(&self.queue);
        let index = queue.next()?;
        let work = queue.waiting.remove(index);
        *queue.running.entry(work.page.clone()).or_default() += 1;
        Some(work)
    }

    fn finished(&self, page: &str) {
        let mut queue = held(&self.queue);
        if let Some(count) = queue.running.get_mut(page) {
            *count -= 1;
            if *count == 0 {
                queue.running.remove(page);
            }
        }
        self.changed.notify_all();
    }

    /// One thread of the compiles, until the folder stops. `done` takes each result.
    pub(crate) fn work<E: From<Finished>>(
        &self,
        permits: &Permits,
        guard: &dyn Guard,
        done: &Sender<E>,
    ) {
        while self.ready() {
            let Some(permit) = permits.permit_for(&self.stopping) else {
                break;
            };
            let Some(work) = self.next_work() else {
                continue;
            };
            let page = work.page.clone();
            let finished = run(work, guard);
            drop(permit);
            self.finished(&page);
            if done.send(finished.into()).is_err() {
                break;
            }
        }
    }
}

/// Run one round behind the guard of the host.
fn run(work: Work, guard: &dyn Guard) -> Finished {
    let mut finished = Finished {
        page: work.page.clone(),
        revision: work.revision,
        mark: work.mark,
        files: work.files.clone(),
        day: work.day,
        values: work.values.clone(),
        template: String::new(),
        header: RuntimeHeader::default(),
        sends: None,
        round: Round::Panicked,
    };
    let mut round = None;
    let panicked = guard.run(&work.page, &mut || {
        round = Some(compile(&work, &mut finished).unwrap_or_else(Round::Failed));
    });
    if let Some(round) = round.filter(|_| !panicked) {
        finished.round = round;
    }
    finished
}

/// Ask what the page sends, check the yes, and only then compile it.
fn compile(work: &Work, finished: &mut Finished) -> Result<Round, MdsError> {
    let entry = work.entry.to_str().ok_or_else(|| MdsError::Io {
        message: "the path of the template is not text".to_owned(),
    })?;
    let files = work.files.page(&work.entry)?;
    finished.template = files.resolve_entry(entry)?;
    finished.header = inspect_runtime_header(&files.read(&finished.template)?)?;

    let sends = list_sends_virtual_fs(work.files.page(&work.entry)?, entry, None)?;
    finished.sends = Some(sends.clone());
    match work.grant.check(&sends, work.own_port) {
        Check::Allowed => {}
        Check::Needs(needs) => return Ok(Round::NeedsYes(needs)),
        Check::Refused(refused) => return Ok(Round::Refused(refused)),
    }

    let mut options = CompileOptions::default();
    options.today = Some(work.day);
    let answers = work
        .values
        .iter()
        .map(|(id, (_, given))| (*id, given.response.clone()))
        .collect();
    let driven = work.driver.drive_from(&answers, |context, state| {
        let files = work.files.page(&work.entry)?;
        compile_step_virtual_fs(files, entry, None, options.clone(), context, state)
    })?;
    Ok(match driven {
        Driven::Done(result) => Round::Done(result),
        Driven::Missing(requests) => Round::Missing(requests),
        // A result that this code does not know gives no page.
        _ => return Err(MdsError::Internal),
    })
}
