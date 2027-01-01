//! The window of a live folder: it takes the signals, runs the folder, says which pages
//! are live, prints a change of a page, and ends on a stop.

use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal as _;
use std::mem::discriminant;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mds::MdsError;
use mds_fetch::Fetcher;
use mds_runtime::folder::{Running, Setup, Status};
use mds_runtime::page::State;
use mds_runtime::publisher::Permits;
use mds_runtime::snapshot::PageView;
use mds_runtime::state::{LiveFolder, Starter};
use mds_runtime::trust::Grant;

use super::{failed, service, Folder, PageGuard};
use crate::output::{ewriteln, exit, note_watch_session_live, panic_in_handler, safe_inline};

/// The longest wait for the first pages.
const FIRST_PAGES: Duration = Duration::from_secs(30);
const FIRST_STEP: Duration = Duration::from_millis(100);
/// The time between two looks at the pages, the signals and a request to stop.
const LOOK: Duration = Duration::from_millis(500);
/// A second signal sooner than this is the same stop, which arrived two times.
const SAME_STOP: Duration = Duration::from_secs(1);

/// Whether a signal ends the program at once. The library does not say which signal came,
/// so only a later one does, and only while a person has a terminal: a closed window has
/// none, and a signal that a parent process passes on comes at once.
fn ends_now(
    first: &mut Option<Instant>,
    now: Instant,
    input_is_terminal: impl FnOnce() -> bool,
) -> bool {
    match first {
        None => {
            *first = Some(now);
            false
        }
        Some(first) => now.saturating_duration_since(*first) >= SAME_STOP && input_is_terminal(),
    }
}

/// Take Ctrl-C, terminate and hang-up. The first one asks for a stop on `sent`.
fn take_signals(sent: SyncSender<()>) -> Result<(), MdsError> {
    let mut first = None;
    crate::signals::take_stop_signals(move || {
        panic_in_handler("ctrlc");
        if ends_now(&mut first, Instant::now(), || {
            std::io::stdin().is_terminal()
        }) {
            exit(1);
        }
        // A full channel holds a stop already.
        let _ = sent.try_send(());
    })
    .map_err(failed)
}

/// Why the run ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Signal,
    /// `mds stop` asked.
    Command,
}

/// Wait `step` for a stop.
fn stop_within(signals: &Receiver<()>, step: Duration, running: &Running) -> Option<Stop> {
    match signals.recv_timeout(step) {
        Err(RecvTimeoutError::Timeout) => running.stop_asked().then_some(Stop::Command),
        Ok(()) | Err(RecvTimeoutError::Disconnected) => Some(Stop::Signal),
    }
}

/// How a page of a template stands.
#[derive(Debug)]
pub(super) enum Standing {
    /// Not made yet in this run.
    Pending,
    /// The page holds a value: a new one, or one that it says is old.
    Live,
    NeedsYes,
    /// The list of the run does not permit the page; why.
    NeedsStart(String),
    /// A secret that the page sends is not set; what a person has to do.
    NeedsSecret(String),
    NeedsValue,
    NoAnswer(String),
    Broken(String),
    NotWritten(String),
}

fn standing(view: Option<&PageView>, not_written: Option<&String>) -> Standing {
    if let Some(why) = not_written {
        return Standing::NotWritten(why.clone());
    }
    let Some(view) = view else {
        return Standing::Pending;
    };
    let why = || view.error.clone().unwrap_or_default();
    match view.shown.as_ref().map(|shown| &shown.state) {
        Some(State::Now { .. } | State::Old { .. }) => Standing::Live,
        Some(State::NeedsYes { .. }) => Standing::NeedsYes,
        Some(State::NeedsStart { .. }) => Standing::NeedsStart(why()),
        Some(State::NeedsSecret { .. }) => Standing::NeedsSecret(why()),
        Some(State::NeedsAnswers { .. }) => Standing::NeedsValue,
        // A value that ends is no error of the page, which then has the reason in its state.
        Some(State::NoAnswer { cause }) => {
            Standing::NoAnswer(view.error.clone().unwrap_or_else(|| cause.why()))
        }
        Some(State::Broken(_)) => Standing::Broken(why()),
        // The text of an earlier run.
        Some(State::Stopped { .. } | State::Left(_)) => Standing::Pending,
        None => view
            .error
            .clone()
            .map_or(Standing::Pending, Standing::Broken),
    }
}

/// How each page of a template stands. An answer page is not in the list: its name holds
/// a value.
fn standings(running: &Running, status: Status) -> BTreeMap<String, Standing> {
    let snapshot = running.published().snapshot();
    let not_written: BTreeMap<String, String> = status.refused.into_iter().collect();
    running
        .template_pages()
        .into_iter()
        .map(|page| {
            let view = snapshot.page(&page.name).map(|view| &**view);
            let found = standing(view, not_written.get(&page.name));
            (page.name, found)
        })
        .collect()
}

/// The line `what`, then the reason `why`; with no reason, `what` is the whole sentence.
fn with_reason(what: &str, why: &str) -> String {
    if why.is_empty() {
        format!("{what}.")
    } else {
        format!("{what}: {why}")
    }
}

/// What the lines of a run are printed with.
pub(super) struct Lines<'a> {
    pub(super) folder: &'a Folder,
    /// A run with a list of addresses.
    pub(super) listed: bool,
    pub(super) quiet: bool,
}

impl Lines<'_> {
    fn page(&self, name: &str) -> String {
        self.folder.file(&format!("{name}.md"))
    }

    /// The line of one page. Only a good page is a status line, which `--quiet` hides.
    fn tell(&self, name: &str, standing: &Standing) {
        let page = safe_inline(self.page(name));
        match standing {
            Standing::Live => {
                if !self.quiet {
                    ewriteln!("{}: good again.", safe_inline(&page));
                }
            }
            Standing::Pending => ewriteln!("{}: no answer yet.", safe_inline(&page)),
            Standing::NeedsYes => ewriteln!(
                "{}: needs your yes. Run {}.",
                safe_inline(&page),
                safe_inline(self.folder.command("allow", ""))
            ),
            Standing::NeedsStart(why) => {
                let line = with_reason(&format!("{page}: needs a new start"), why);
                let stop = if why.is_empty() { "" } else { "." };
                ewriteln!("{}", safe_inline(format!("{line}{stop}")));
            }
            Standing::NeedsSecret(why) => ewriteln!(
                "{}: needs a secret. {} A program must not do this for them.",
                safe_inline(&page),
                safe_inline(why)
            ),
            Standing::NeedsValue => ewriteln!(
                "{}: needs a value for a question. The page holds no answer.",
                safe_inline(&page)
            ),
            Standing::NoAnswer(why) => {
                let line = with_reason(&format!("{page}: no answer now"), why);
                ewriteln!("{}", safe_inline(line));
            }
            Standing::Broken(why) => {
                let line = with_reason(&format!("{page}: has an error"), why);
                ewriteln!("{}", safe_inline(line));
            }
            Standing::NotWritten(why) => {
                let line = with_reason(&format!("{page}: is not written"), why);
                ewriteln!("{}", safe_inline(line));
            }
        }
    }

    /// The first report: the live pages, then each other page with its state.
    pub(super) fn report(&self, pages: &BTreeMap<String, Standing>) {
        let live: Vec<&String> = pages
            .iter()
            .filter(|(_, standing)| matches!(standing, Standing::Live))
            .map(|(name, _)| name)
            .collect();
        if !self.quiet {
            let guide = self.folder.file("LIVE.md");
            match live.as_slice() {
                [] => ewriteln!(
                    "No page is live. To make your own, read {}, or tell your agent to read it.",
                    safe_inline(&guide)
                ),
                [one] => ewriteln!(
                    "1 page is live: {}. To make your own, read {}, or tell your agent to read \
                     it.",
                    safe_inline(self.page(one)),
                    safe_inline(&guide)
                ),
                many => {
                    ewriteln!("{} pages are live:", safe_inline(many.len()));
                    for name in many {
                        ewriteln!("  {}", safe_inline(self.page(name)));
                    }
                    ewriteln!(
                        "To make your own, read {}, or tell your agent to read it.",
                        safe_inline(&guide)
                    );
                }
            }
        }
        for (name, standing) in pages {
            if !matches!(standing, Standing::Live) {
                self.tell(name, standing);
            }
        }
    }

    fn keeps(&self, live: usize) {
        if self.quiet {
            return;
        }
        match live {
            0 => ewriteln!(
                "This window keeps the folder fresh. Ctrl-C stops it, and then the pages say so."
            ),
            1 => {
                ewriteln!("This window keeps it fresh. Ctrl-C stops it, and then the page says so.")
            }
            _ => ewriteln!(
                "This window keeps them fresh. Ctrl-C stops it, and then the pages say so."
            ),
        }
        // A list of addresses holds for one run alone, so no start by itself takes it.
        if !self.listed {
            ewriteln!("{}", safe_inline(service::hint(self.folder)));
        }
    }
}

/// Run the folder until a stop. The result is the exit code.
pub(super) fn keep_current(
    folder: &Folder,
    live: Arc<LiveFolder>,
    grant: Option<Grant>,
    refused: &[(String, String)],
    quiet: bool,
) -> Result<i32, MdsError> {
    let (sent, signals) = sync_channel(1);
    take_signals(sent.clone())?;
    // After `ctrlc`, because Windows calls the last handler first. It is declared before
    // the run, so its drop, which ends the wait of a close, comes after that of the run.
    #[cfg(windows)]
    let _close = super::console_close::take(sent).map_err(failed)?;
    let lines = Lines {
        folder,
        listed: grant.is_some(),
        quiet,
    };
    let mut setup = Setup::new(
        Starter::Window,
        Arc::new(PageGuard),
        Permits::new(),
        Box::new(|policy| Fetcher::new(policy, &[])),
    );
    setup.grant = grant;
    let running = Running::start_folder(live, setup).map_err(failed)?;
    // From here on a failed status line does not change the exit code.
    note_watch_session_live();

    let end = Instant::now() + FIRST_PAGES;
    let first = loop {
        if let Some(stop) = stop_within(&signals, FIRST_STEP, &running) {
            return Ok(ended(&running, &lines, stop));
        }
        let settled = running.settle(FIRST_STEP);
        let pages = standings(&running, running.status());
        let made = pages
            .values()
            .all(|standing| !matches!(standing, Standing::Pending));
        if (settled && made) || Instant::now() >= end {
            break pages;
        }
    };

    lines.report(&first);
    for (name, why) in refused {
        ewriteln!("{}: {}", safe_inline(name), safe_inline(why));
    }
    let status = running.status();
    if let Some(limit) = &status.limit {
        ewriteln!("{}", safe_inline(limit));
    }
    let mut faults = BTreeSet::new();
    tell_faults(status.faults, &mut faults);
    lines.keeps(
        first
            .values()
            .filter(|standing| matches!(standing, Standing::Live))
            .count(),
    );

    let mut before = first;
    let stop = loop {
        if let Some(stop) = stop_within(&signals, LOOK, &running) {
            break stop;
        }
        let mut status = running.status();
        tell_faults(std::mem::take(&mut status.faults), &mut faults);
        let pages = standings(&running, status);
        before.retain(|name, _| pages.contains_key(name));
        for (name, standing) in pages {
            if matches!(standing, Standing::Pending) {
                continue;
            }
            let known = before.get(&name);
            let changed = known.is_none_or(|old| discriminant(old) != discriminant(&standing));
            // A new page that is good has no news.
            if changed && (known.is_some() || !matches!(standing, Standing::Live)) {
                lines.tell(&name, &standing);
            }
            before.insert(name, standing);
        }
    };
    Ok(ended(&running, &lines, stop))
}

/// Say each fault of the folder that is new.
fn tell_faults(now: Vec<String>, told: &mut BTreeSet<String>) {
    for fault in &now {
        if !told.contains(fault) {
            ewriteln!("{}", safe_inline(fault));
        }
    }
    *told = now.into_iter().collect();
}

/// Write the stop texts and free the folder.
fn ended(running: &Running, lines: &Lines<'_>, stop: Stop) -> i32 {
    let pages: BTreeSet<String> = running
        .template_pages()
        .into_iter()
        .map(|page| page.name)
        .collect();
    // Read before the stop, which ends the looks.
    let moved = running.is_gone();
    let failed = running.stop();
    if stop == Stop::Command && !lines.quiet {
        ewriteln!("Stopped by `mds stop`.");
    }
    // One sentence for the folder, and not a line for each of its pages.
    if moved && !failed.is_empty() && !running.told_a_page() {
        ewriteln!(
            "Stopped. The folder is not at its path now, so its pages did not get the stop text."
        );
        return 0;
    }
    let (named, answers): (Vec<&String>, Vec<&String>) =
        failed.iter().partition(|name| pages.contains(*name));
    for name in &named {
        ewriteln!(
            "{}: did not get the stop text.",
            safe_inline(lines.page(name))
        );
    }
    if !answers.is_empty() {
        ewriteln!(
            "{} answer pages did not get the stop text.",
            safe_inline(answers.len())
        );
    }
    if lines.quiet {
        return 0;
    }
    if running.told_a_page() {
        let which = if failed.is_empty() { "" } else { "other " };
        ewriteln!(
            "Stopped. The {}pages now say that they are not kept current.",
            safe_inline(which)
        );
    } else if pages.is_empty() && failed.is_empty() {
        ewriteln!("Stopped.");
    } else {
        ewriteln!("Stopped. No page got the stop text.");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_later_signal_at_a_terminal_ends_the_program_at_once() {
        let start = Instant::now();
        let asked = |first: &mut Option<Instant>, after: u64, terminal: bool| {
            ends_now(first, start + Duration::from_millis(after), || terminal)
        };
        let mut first = None;
        // The first signal asks for a stop, at a terminal too.
        assert!(!asked(&mut first, 0, true));
        assert!(!asked(&mut first, 0, true), "the same stop two times");
        assert!(!asked(&mut first, 999, true));
        assert!(!asked(&mut first, 5_000, false), "no terminal");
        assert!(asked(&mut first, 1_000, true));
    }

    #[test]
    fn a_line_with_no_reason_ends_with_a_full_stop_and_has_no_colon() {
        assert_eq!(with_reason("p.md: has an error", ""), "p.md: has an error.");
        assert_eq!(
            with_reason("p.md: no answer now", "g: no answer in time"),
            "p.md: no answer now: g: no answer in time"
        );
    }
}
