//! A live folder with its publisher: a writer that records its calls, a guard that a
//! test can hold, and the clock that the test turns.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use mds::list_sends_virtual_fs;
use mds_fetch::Fetcher;
use mds_runtime::publisher::{
    Guard, Host, PageSpec, PageWriter, Permits, Publisher, Ready, WriteRefused,
};
use mds_runtime::refresh::{Clock as _, Values};
use mds_runtime::snapshot::{Files, Shown, Waited};
use mds_runtime::state::LiveFolder;
use mds_runtime::trust::{give, Grant, PersonAtTerminal};

use super::live::Hands;
use super::pages::Pages;
use super::World;

/// Each wait of a test ends here.
pub const LIMIT: Duration = Duration::from_secs(8);

// ── A writer that records ───────────────────────────────────────────────────

#[derive(Default)]
struct Written {
    /// Each call, in order: the page and the text.
    calls: Vec<(String, String)>,
    files: HashMap<String, String>,
    refused: HashSet<String>,
    holds: HashMap<String, Hold>,
    removed: Vec<String>,
    later: HashSet<String>,
    at_stop: Vec<String>,
    waited: Vec<Vec<String>>,
}

#[derive(Default)]
pub struct Writer {
    written: Mutex<Written>,
    changed: Condvar,
    ready: Mutex<Option<Ready>>,
}

/// The place where a test holds one call, and lets it go.
pub struct Held {
    entered: Receiver<()>,
    release: Sender<()>,
}

struct Hold {
    entered: Sender<()>,
    release: Receiver<()>,
}

fn hold() -> (Hold, Held) {
    let (entered, seen) = channel();
    let (release, open) = channel();
    (
        Hold {
            entered,
            release: open,
        },
        Held {
            entered: seen,
            release,
        },
    )
}

impl Hold {
    fn pass(self) {
        let _ = self.entered.send(());
        let _ = self.release.recv_timeout(LIMIT * 3);
    }
}

impl Held {
    /// Wait until the call is held.
    pub fn entered(&self) {
        self.entered.recv_timeout(LIMIT).expect("no call in time");
    }

    pub fn open(&self) {
        let _ = self.release.send(());
    }
}

impl Writer {
    /// Answer each write of `page` with "later".
    pub fn later(&self, page: &str) {
        self.written.lock().unwrap().later.insert(page.to_owned());
    }

    /// Take `pages` from now on, and tell the publisher.
    pub fn let_in(&self, pages: &[&str]) {
        let names: Vec<String> = pages.iter().map(|page| (*page).to_owned()).collect();
        let mut written = self.written.lock().unwrap();
        for name in &names {
            written.later.remove(name);
        }
        drop(written);
        (self.ready.lock().unwrap().as_ref().expect("a publisher"))(names);
    }

    /// Take `pages` when the publisher waits for them at its stop.
    pub fn let_in_at_stop(&self, pages: &[&str]) {
        let mut written = self.written.lock().unwrap();
        written.at_stop = pages.iter().map(|page| (*page).to_owned()).collect();
    }

    /// The pages of each wait of a stop.
    pub fn waited(&self) -> Vec<Vec<String>> {
        self.written.lock().unwrap().waited.clone()
    }

    pub fn refuse(&self, page: &str) {
        self.written.lock().unwrap().refused.insert(page.to_owned());
    }

    pub fn accept(&self, page: &str) {
        self.written.lock().unwrap().refused.remove(page);
    }

    /// Hold the next write of `page` before it lands.
    pub fn hold(&self, page: &str) -> Held {
        let (hold, held) = hold();
        self.written
            .lock()
            .unwrap()
            .holds
            .insert(page.to_owned(), hold);
        held
    }

    pub fn file(&self, page: &str) -> Option<String> {
        self.written.lock().unwrap().files.get(page).cloned()
    }

    /// Each text that was handed over for `page`, also the refused ones.
    pub fn calls(&self, page: &str) -> Vec<String> {
        let written = self.written.lock().unwrap();
        let of_page = written.calls.iter().filter(|(name, _)| name == page);
        of_page.map(|(_, text)| text.clone()).collect()
    }

    /// The pages of all calls from call `from` on.
    pub fn order(&self, from: usize) -> Vec<String> {
        let written = self.written.lock().unwrap();
        let calls = written.calls.iter().skip(from);
        calls.map(|(name, _)| name.clone()).collect()
    }

    pub fn count(&self) -> usize {
        self.written.lock().unwrap().calls.len()
    }

    pub fn removed(&self) -> Vec<String> {
        self.written.lock().unwrap().removed.clone()
    }

    /// Wait until the file of `page` holds `part`, and give its text.
    #[track_caller]
    pub fn wait_for(&self, page: &str, part: &str) -> String {
        let end = Instant::now() + LIMIT;
        let mut written = self.written.lock().unwrap();
        loop {
            if let Some(text) = written.files.get(page).filter(|text| text.contains(part)) {
                return text.clone();
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let text = written.files.get(page).cloned();
                // A panic under the lock would take the publisher with it.
                drop(written);
                panic!("page {page} never held {part:?}; it holds {text:?}");
            }
            written = self.changed.wait_timeout(written, left).unwrap().0;
        }
    }
}

impl PageWriter for Writer {
    fn write(&self, page: &str, text: &str) -> Result<(), WriteRefused> {
        let held = self.written.lock().unwrap().holds.remove(page);
        if let Some(held) = held {
            held.pass();
        }
        let mut written = self.written.lock().unwrap();
        written.calls.push((page.to_owned(), text.to_owned()));
        if written.refused.contains(page) {
            return Err(WriteRefused::Failed("the test refuses it".to_owned()));
        }
        if written.later.contains(page) {
            return Err(WriteRefused::Later);
        }
        written.files.insert(page.to_owned(), text.to_owned());
        self.changed.notify_all();
        Ok(())
    }

    fn holds(&self, page: &str) -> bool {
        self.written.lock().unwrap().files.contains_key(page)
    }

    fn answers_of(&self, page: &str) -> Vec<String> {
        let written = self.written.lock().unwrap();
        let below = |name: &&String| {
            let file = name
                .strip_prefix(page)
                .and_then(|rest| rest.strip_prefix('/'));
            file.is_some_and(|file| !file.contains('/') && file.contains('-'))
        };
        written.files.keys().filter(below).cloned().collect()
    }

    fn on_ready(&self, ready: Ready) {
        *self.ready.lock().unwrap() = Some(ready);
    }

    fn await_later(&self, pages: &[String], _: Duration) {
        let mut written = self.written.lock().unwrap();
        written.waited.push(pages.to_vec());
        for page in std::mem::take(&mut written.at_stop) {
            written.later.remove(&page);
        }
    }

    fn remove(&self, page: &str) -> Result<(), WriteRefused> {
        let mut written = self.written.lock().unwrap();
        written.files.remove(page);
        written.removed.push(page.to_owned());
        self.changed.notify_all();
        Ok(())
    }
}

// ── A guard that a test can hold ────────────────────────────────────────────

#[derive(Default)]
struct Ran {
    /// The pages in the order in which their compiles began.
    began: Vec<String>,
    running: usize,
    most: usize,
    /// The most that ran at one time with each compile that began.
    beside: Vec<usize>,
    panics: HashSet<String>,
    panics_after: HashSet<String>,
    before: HashMap<String, Vec<Hold>>,
    after: HashMap<String, Vec<Hold>>,
}

#[derive(Default)]
pub struct Checks {
    ran: Mutex<Ran>,
    changed: Condvar,
}

impl Checks {
    /// Each compile of `page` panics from now on.
    pub fn panic_on(&self, page: &str) {
        self.ran.lock().unwrap().panics.insert(page.to_owned());
    }

    /// Each compile of `page` reads, and then panics, from now on.
    pub fn panic_after(&self, page: &str) {
        self.ran
            .lock()
            .unwrap()
            .panics_after
            .insert(page.to_owned());
    }

    /// Hold the next compile of `page` before it reads.
    pub fn hold(&self, page: &str) -> Held {
        let (hold, held) = hold();
        let mut ran = self.ran.lock().unwrap();
        ran.before.entry(page.to_owned()).or_default().push(hold);
        held
    }

    /// Hold the next compile of `page` after its reads.
    pub fn hold_after(&self, page: &str) -> Held {
        let (hold, held) = hold();
        let mut ran = self.ran.lock().unwrap();
        ran.after.entry(page.to_owned()).or_default().push(hold);
        held
    }

    /// How many compiles of `page` began.
    pub fn of(&self, page: &str) -> usize {
        let ran = self.ran.lock().unwrap();
        ran.began.iter().filter(|name| *name == page).count()
    }

    pub fn began(&self) -> Vec<String> {
        self.ran.lock().unwrap().began.clone()
    }

    /// The most compiles that ran at one time.
    pub fn most(&self) -> usize {
        self.ran.lock().unwrap().most
    }

    /// For each compile that began, how many ran then.
    pub fn beside(&self) -> Vec<usize> {
        self.ran.lock().unwrap().beside.clone()
    }

    /// Wait until `count` compiles run.
    #[track_caller]
    pub fn wait_running(&self, count: usize) {
        let end = Instant::now() + LIMIT;
        let mut ran = self.ran.lock().unwrap();
        while ran.running < count {
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "{} compiles run, not {count}", ran.running);
            ran = self.changed.wait_timeout(ran, left).unwrap().0;
        }
    }
}

fn next(holds: &mut HashMap<String, Vec<Hold>>, page: &str) -> Option<Hold> {
    let holds = holds.get_mut(page)?;
    (!holds.is_empty()).then(|| holds.remove(0))
}

impl Guard for Checks {
    fn run(&self, page: &str, compile: &mut dyn FnMut()) -> bool {
        let (panics, late, before) = {
            let mut ran = self.ran.lock().unwrap();
            ran.began.push(page.to_owned());
            ran.running += 1;
            ran.most = ran.most.max(ran.running);
            let running = ran.running;
            ran.beside.push(running);
            self.changed.notify_all();
            (
                ran.panics.contains(page),
                ran.panics_after.contains(page),
                next(&mut ran.before, page),
            )
        };
        if let Some(before) = before {
            before.pass();
        }
        let panicked = catch_unwind(AssertUnwindSafe(|| {
            assert!(!panics, "the test panics here");
            compile();
            assert!(!late, "the test panics here");
        }))
        .is_err();
        let after = next(&mut self.ran.lock().unwrap().after, page);
        if let Some(after) = after {
            after.pass();
        }
        self.ran.lock().unwrap().running -= 1;
        self.changed.notify_all();
        panicked
    }
}

// ── The folder ──────────────────────────────────────────────────────────────

pub struct Site {
    pub folder: Arc<LiveFolder>,
    pub clock: Arc<Hands>,
    pub writer: Arc<Writer>,
    pub checks: Arc<Checks>,
}

impl Site {
    pub fn new(world: &World, name: &str) -> Self {
        let folder = Arc::new(world.folder(name));
        fs::create_dir_all(folder.path().join("_templates")).unwrap();
        Self {
            folder,
            clock: Hands::new(),
            writer: Arc::default(),
            checks: Arc::default(),
        }
    }

    /// The folder of `pages`, with its templates.
    pub fn of(pages: &Pages) -> Self {
        fs::create_dir_all(pages.folder.path().join("_templates")).unwrap();
        Self {
            folder: Arc::clone(&pages.folder),
            clock: Hands::new(),
            writer: Arc::default(),
            checks: Arc::default(),
        }
    }

    pub fn path(&self, file: &str) -> std::path::PathBuf {
        self.folder.path().join(file)
    }

    pub fn put(&self, file: &str, text: &str) {
        fs::write(self.path(file), text).unwrap();
    }

    pub fn template(&self, page: &str, text: &str) {
        self.put(&format!("_templates/{page}.mds"), text);
    }

    /// Say yes to all that the pages `pages` send.
    pub fn allow(&self, pages: &[&str]) {
        let files = Files::new(self.folder.path(), self.clock.clone());
        for page in pages {
            let entry = self.path(&format!("_templates/{page}.mds"));
            let records =
                list_sends_virtual_fs(files.page(&entry).unwrap(), entry.to_str().unwrap(), None)
                    .unwrap();
            give(
                &self.folder,
                PersonAtTerminal::stated_by_the_caller(),
                &records,
                &[],
            )
            .unwrap();
        }
    }

    /// The same folder and files for the program that runs next, with a guard of its
    /// own.
    pub fn after_a_crash(&self) -> Site {
        Site {
            folder: Arc::clone(&self.folder),
            clock: Arc::clone(&self.clock),
            writer: Arc::clone(&self.writer),
            checks: Arc::default(),
        }
    }

    pub fn start(&self, pages: &[&str]) -> Publisher {
        self.start_with(&Permits::new(), pages)
    }

    pub fn start_with(&self, permits: &Arc<Permits>, pages: &[&str]) -> Publisher {
        self.launch(permits, self.writer.clone(), pages)
    }

    /// Start with `writer` in place of the writer that records.
    pub fn start_writing(&self, writer: Arc<dyn PageWriter>, pages: &[&str]) -> Publisher {
        self.launch(&Permits::new(), writer, pages)
    }

    /// A publisher with no list of pages yet: each reader waits for the first one.
    pub fn start_unlisted(&self) -> Publisher {
        self.launch_unlisted(&Permits::new(), self.writer.clone())
    }

    fn launch(
        &self,
        permits: &Arc<Permits>,
        writer: Arc<dyn PageWriter>,
        pages: &[&str],
    ) -> Publisher {
        let publisher = self.launch_unlisted(permits, writer);
        publisher.set_pages(specs(pages));
        publisher
    }

    fn launch_unlisted(&self, permits: &Arc<Permits>, writer: Arc<dyn PageWriter>) -> Publisher {
        let values = Values::open(Arc::clone(&self.folder), self.clock.clone(), |policy| {
            Fetcher::new(policy, &[])
        })
        .unwrap();
        let host = Host {
            clock: self.clock.clone(),
            writer,
            guard: self.checks.clone(),
            permits: Arc::clone(permits),
            own_port: 1,
        };
        Publisher::launch(
            Arc::clone(&self.folder),
            values,
            Grant::stored(&self.folder),
            host,
        )
        .unwrap()
    }
}

pub fn specs(pages: &[&str]) -> Vec<PageSpec> {
    pages
        .iter()
        .map(|page| PageSpec {
            name: (*page).to_owned(),
            template: format!("_templates/{page}.mds"),
        })
        .collect()
}

/// Turn the clock and wake the publisher, then wait until it has no work.
#[track_caller]
pub fn pass(site: &Site, publisher: &Publisher, seconds: u64) {
    site.clock.pass(seconds);
    publisher.wake();
    assert!(publisher.settle(LIMIT), "the publisher does not settle");
}

/// Let the clock run as the real time does until the file of `page` holds `part`: for a
/// change by an answer, whose moment a test does not see.
#[track_caller]
pub fn run_until(site: &Site, publisher: &Publisher, page: &str, part: &str) {
    const STEP: Duration = Duration::from_millis(10);
    let end = Instant::now() + LIMIT;
    while !site
        .writer
        .file(page)
        .is_some_and(|text| text.contains(part))
    {
        assert!(Instant::now() < end, "page {page} never held {part:?}");
        std::thread::sleep(STEP);
        site.clock.set_wall(site.clock.wall() + STEP);
        publisher.wake();
    }
}

/// Wait until the shown text of `page` holds `part`, and give what is shown.
#[track_caller]
pub fn shown(publisher: &Publisher, page: &str, part: &str) -> Shown {
    let published = publisher.published();
    let end = Instant::now() + LIMIT;
    let mut seen: Option<String> = None;
    loop {
        match published.wait(page, seen.as_deref(), end) {
            Waited::Changed(view) => {
                if let Some(shown) = view.shown.as_ref().filter(|s| s.text.contains(part)) {
                    return shown.clone();
                }
                seen = view.version().map(str::to_owned);
            }
            // The page is not listed yet.
            Waited::Gone => {
                assert!(publisher.settle(LIMIT), "the publisher does not settle");
                assert!(Instant::now() < end, "no page {page} in time");
            }
            waited => panic!("page {page} never held {part:?}: {waited:?}"),
        }
    }
}

#[track_caller]
pub fn settle(publisher: &Publisher) {
    assert!(publisher.settle(LIMIT), "the publisher does not settle");
}
