//! The compiles of a live folder: the permits of the program, the guard of the host,
//! and the queue and the threads of one folder.
//!
//! One round asks what the page sends, checks the yes and only then compiles with the
//! values that the rounds before it asked for. It sends nothing and waits for nothing.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use mds::{
    compile_step_virtual_fs, inspect_runtime_header, list_sends_virtual_fs, AskOutline,
    CompileOptions, CompileResult, Date, EntrySends, FileSystem as _, MdsError, Request, RequestId,
    RuntimeHeader,
};
use mds_fetch::{Driven, Driver};

use crate::notes::Notes;
use crate::page::Source;
use crate::refresh::{Given, Mark};
use crate::secrets::Needed;
use crate::snapshot::{Files, Noted, PageFiles, Sights};
use crate::trust::{self, Check, Grant};

/// The most compiles of the program at one time.
pub const MAX_COMPILES: usize = 4;
/// The most compiles of one folder at one time: less than all, so a folder whose
/// compiles do not end leaves room for another one.
pub const MAX_COMPILES_OF_FOLDER: usize = 3;
/// The most compiles of one folder at one time for answers on demand, so that the page
/// of a file never waits behind a row of them.
pub const MAX_DEMAND_COMPILES: usize = 1;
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

/// The catch of the host around one compile, or around one connection of the address.
pub trait Guard: Send + Sync + 'static {
    /// Run `compile`, which makes the page `page`; the page `` is a connection of the
    /// address. `true`: it panicked.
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
    /// The files that the note of this compile names.
    pub(crate) read: Vec<String>,
    /// No other compile of the folder runs beside this one.
    pub(crate) alone: bool,
    /// The values that the rounds before this one asked for.
    pub(crate) values: HashMap<RequestId, (Source, Given)>,
    /// The answers that the compile gets: that of an answer page, or those of an answer
    /// on demand.
    pub(crate) answers: Vec<(String, String)>,
    /// The page that was asked, for a round of an answer on demand. `page` is then a
    /// key of the publisher: no note and no guard gets it.
    pub(crate) of: Option<String>,
}

impl Work {
    /// The name of the page of the folder that the round makes.
    fn name(&self) -> &str {
        self.of.as_deref().unwrap_or(&self.page)
    }
}

/// What one round gave.
pub(crate) enum Round {
    NeedsYes(Vec<EntrySends>),
    NeedsSecret(Vec<Needed>),
    Refused(trust::Refused),
    Missing(Vec<Request>),
    Done(Box<CompileResult>),
    Failed(MdsError),
    Panicked,
    /// No compile was made, because its note can not be written: a fault of the state
    /// folder, and not of the template.
    Unstarted(String),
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
    /// The title of a template with `ask:` and the uses of its questions.
    pub(crate) outline: AskOutline,
    /// The data entry that gives the list of the only question of the template.
    pub(crate) list_entry: Option<String>,
    /// The files and folders that the round read or looked for.
    pub(crate) sights: Sights,
    pub(crate) sends: Option<Vec<EntrySends>>,
    pub(crate) round: Round,
}

#[derive(Default)]
struct Queue {
    /// At most one round of each page, in the order in which they came.
    waiting: Vec<Work>,
    running: HashMap<String, usize>,
    /// The round that runs is one that runs alone.
    alone_runs: bool,
    /// The rounds of answers on demand that run.
    demanded: usize,
}

impl Queue {
    /// The first round that may start now.
    fn next(&self) -> Option<usize> {
        let waiting = self
            .waiting
            .iter()
            .map(|work| (work.page.as_str(), work.alone, work.of.is_some()));
        let demand_is_free = self.demanded < MAX_DEMAND_COMPILES;
        first_to_start(waiting, &self.running, self.alone_runs, demand_is_free)
    }
}

/// The place in `waiting`, each a page, whether it runs alone and whether it is of an
/// answer on demand, of the first round that may start. A round that runs alone comes
/// before all others, once nothing else runs.
fn first_to_start<'a>(
    mut waiting: impl Iterator<Item = (&'a str, bool, bool)> + Clone,
    running: &HashMap<String, usize>,
    alone_runs: bool,
    demand_is_free: bool,
) -> Option<usize> {
    if let Some(alone) = waiting.clone().position(|(_, alone, _)| alone) {
        return running.is_empty().then_some(alone);
    }
    if alone_runs {
        return None;
    }
    waiting.position(|(page, _, demanded)| {
        running.get(page) < Some(&MAX_RUNS_OF_PAGE) && (!demanded || demand_is_free)
    })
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

    /// Whether a round of `page` waits for its start.
    pub(crate) fn is_waiting(&self, page: &str) -> bool {
        let queue = held(&self.queue);
        queue.waiting.iter().any(|work| work.page == page)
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
        queue.alone_runs |= work.alone;
        queue.demanded += usize::from(work.of.is_some());
        Some(work)
    }

    fn finished(&self, page: &str, demanded: bool) {
        let mut queue = held(&self.queue);
        queue.demanded = queue.demanded.saturating_sub(usize::from(demanded));
        // A round that runs alone is the only one that runs.
        queue.alone_runs = false;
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
        notes: &Notes,
        done: &Sender<E>,
    ) {
        while self.ready() {
            let Some(permit) = permits.permit_for(&self.stopping) else {
                break;
            };
            let Some(work) = self.next_work() else {
                continue;
            };
            let (page, demanded) = (work.page.clone(), work.of.is_some());
            let finished = match notes.begin(work.name(), &work.read) {
                // A stop that came now removes the note, or this does.
                Ok(note) if self.stopping.load(Ordering::SeqCst) => {
                    notes.end(&note);
                    break;
                }
                Ok(note) => {
                    let finished = run(work, guard);
                    notes.end(&note);
                    finished
                }
                // A compile that ends the program must be known, so none is made.
                Err(error) => unmade(&work, error.to_string()),
            };
            drop(permit);
            self.finished(&page, demanded);
            if done.send(finished.into()).is_err() {
                break;
            }
        }
    }
}

/// A round that has no result yet.
fn unfinished(work: &Work) -> Finished {
    Finished {
        page: work.page.clone(),
        revision: work.revision,
        mark: work.mark,
        files: work.files.clone(),
        day: work.day,
        values: work.values.clone(),
        template: String::new(),
        header: RuntimeHeader::default(),
        outline: AskOutline::default(),
        list_entry: None,
        sights: Sights::default(),
        sends: None,
        round: Round::Panicked,
    }
}

fn unmade(work: &Work, why: String) -> Finished {
    Finished {
        round: Round::Unstarted(why),
        ..unfinished(work)
    }
}

/// Run one round behind the guard of the host.
fn run(work: Work, guard: &dyn Guard) -> Finished {
    let mut finished = unfinished(&work);
    let mut round = None;
    let noted = Noted::default();
    let panicked = guard.run(work.name(), &mut || {
        round = Some(compile(&work, &mut finished, &noted).unwrap_or_else(Round::Failed));
    });
    finished.sights = std::mem::take(&mut *noted.lock().unwrap_or_else(PoisonError::into_inner));
    if let Some(round) = round.filter(|_| !panicked) {
        finished.round = round;
    }
    finished
}

/// The file of the template `template`, a path below `root` with `/`.
pub(crate) fn entry_of(root: &Path, template: &str) -> PathBuf {
    template
        .split('/')
        .fold(root.to_owned(), |path, part| path.join(part))
}

/// The path of a template as the core takes it.
pub(crate) fn entry_text(entry: &Path) -> Result<&str, MdsError> {
    entry.to_str().ok_or_else(|| MdsError::Io {
        message: "the path of the template is not text".to_owned(),
    })
}

/// What the page of the template `entry` sends, read through `files`: the one call of a
/// round and of the list before a start.
pub(crate) fn listed_sends(files: PageFiles, entry: &str) -> Result<Vec<EntrySends>, MdsError> {
    list_sends_virtual_fs(files, entry, None)
}

/// Ask what the page sends, check the yes, and only then compile it.
fn compile(work: &Work, finished: &mut Finished, noted: &Noted) -> Result<Round, MdsError> {
    let entry = entry_text(&work.entry)?;
    let files = work.files.page_noting(&work.entry, noted)?;
    finished.template = files.resolve_entry(entry)?;
    let template = files.read(&finished.template)?;
    finished.header = inspect_runtime_header(&template)?;
    if finished.header.has_ask {
        // A template that the compile refuses has no outline, and gets its error there.
        finished.outline = mds::ask_outline(&template).unwrap_or_default();
    }
    if finished.header.has_ask && work.answers.is_empty() {
        finished.list_entry = mds::ask_list_entry(&template)?;
    }

    let sends = listed_sends(work.files.page_noting(&work.entry, noted)?, entry)?;
    finished.sends = Some(sends.clone());
    match work.grant.check(&sends, work.own_port) {
        Check::Allowed => {}
        Check::Needs(needs) => return Ok(Round::NeedsYes(needs)),
        Check::Refused(refused) => return Ok(Round::Refused(refused)),
    }
    // The yes comes first: a page with none names no command for a secret.
    match work.grant.missing_secrets(&sends) {
        Some(needed) if needed.is_empty() => {}
        Some(needed) => return Ok(Round::NeedsSecret(needed)),
        None => {
            let why = "the secrets can not be read now".to_owned();
            return Ok(Round::Unstarted(why));
        }
    }

    let mut options = CompileOptions::default();
    options.today = Some(work.day);
    // An answer on demand for a page that lost its question is the page as it is now.
    if !work.answers.is_empty() && (work.of.is_none() || finished.header.has_ask) {
        options = options.with_answers(work.answers.iter().cloned().collect());
    }
    let answers = work
        .values
        .iter()
        .map(|(id, (_, given))| (*id, given.response.clone()))
        .collect();
    let driven = work.driver.drive_from(&answers, |context, state| {
        let files = work.files.page_noting(&work.entry, noted)?;
        compile_step_virtual_fs(files, entry, None, options.clone(), context, state)
    })?;
    Ok(match driven {
        Driven::Done(result) => Round::Done(result),
        Driven::Missing(requests) => Round::Missing(requests),
        // A result that this code does not know gives no page.
        _ => return Err(MdsError::Internal),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(
        waiting: &[(&str, bool)],
        running: &[(&str, usize)],
        alone_runs: bool,
    ) -> Option<usize> {
        let running = running
            .iter()
            .map(|(page, count)| ((*page).to_owned(), *count))
            .collect();
        let waiting = waiting.iter().map(|&(page, alone)| (page, alone, false));
        first_to_start(waiting, &running, alone_runs, false)
    }

    #[test]
    fn a_round_that_runs_alone_comes_first_and_has_no_other_beside_it() {
        let waiting = [("a", false), ("b", true)];
        assert_eq!(start(&waiting, &[], false), Some(1));
        assert_eq!(start(&waiting, &[("c", 1)], false), None);
        assert_eq!(start(&[("a", false)], &[("b", 1)], true), None);
        assert_eq!(start(&[("a", false)], &[("b", 1)], false), Some(0));
    }

    #[test]
    fn a_page_runs_at_most_two_compiles_at_one_time() {
        let waiting = [("a", false), ("b", false)];
        assert_eq!(start(&waiting, &[("a", 1)], false), Some(0));
        assert_eq!(start(&waiting, &[("a", 2)], false), Some(1));
    }

    #[test]
    fn a_second_answer_on_demand_waits_and_a_page_of_a_file_passes_it() {
        let waiting = [("?2", false, true), ("a", false, false)];
        let first = |free| first_to_start(waiting.into_iter(), &HashMap::new(), false, free);
        assert_eq!(first(true), Some(0));
        assert_eq!(first(false), Some(1));
    }
}
