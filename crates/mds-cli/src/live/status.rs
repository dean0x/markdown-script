//! `mds status`: what a live folder does now, and with no folder what each folder that
//! this computer knows does. It only reads: it makes nothing on disk, and it changes
//! nothing of a program that runs.

use std::fmt::Display;
use std::path::PathBuf;
use std::time::Duration;

use mds::MdsError;
use mds_runtime::answers::MAX_PAGES;
use mds_runtime::changes::LOOK_EVERY;
use mds_runtime::client::{self, AskError, AskLimits, FolderAnswer, Kind, PageStatus};
use mds_runtime::notice::utc;
use mds_runtime::publish::kept_edits;
use mds_runtime::state::{KnownFolder, LiveFolder, Owner, Starter, StateFolder};
use mds_runtime::trust::Grant;

use super::{environment, failed, recorded_state, service, tell_other_version, Folder};
use crate::output::{safe_inline, safe_path, write_stdout};

/// The longest wait for the answer of one folder of the list.
const LIST_ANSWER: Duration = Duration::from_secs(2);
/// The states of a page, in the order of the counts of the list.
const STATES: [Option<Kind>; 11] = [
    Some(Kind::Now),
    Some(Kind::Old),
    Some(Kind::NeedsYes),
    Some(Kind::NeedsStart),
    Some(Kind::NeedsSecret),
    Some(Kind::NeedsValue),
    Some(Kind::NoAnswer),
    Some(Kind::Error),
    Some(Kind::Stopped),
    Some(Kind::Left),
    None,
];

/// A status that is printed in one piece.
#[derive(Default)]
pub(super) struct Report(String);

impl Report {
    /// One line. It can hold text of another program or of a file, so all of it is
    /// escaped here: no value makes a line of its own.
    pub(super) fn line(&mut self, line: impl Display) {
        self.0.push_str(&safe_inline(line));
        self.0.push('\n');
    }

    /// The lines of `lines`, at most [`MAX_PAGES`], and then how many more there are.
    fn lines(&mut self, lines: impl ExactSizeIterator<Item = String>) {
        let more = lines.len().saturating_sub(MAX_PAGES);
        for line in lines.take(MAX_PAGES) {
            self.line(line);
        }
        if more > 0 {
            self.line(format_args!("  and {more} more"));
        }
    }

    pub(super) fn print(self) -> Result<(), MdsError> {
        write_stdout(self.0.as_bytes()).into_batch_result()
    }
}

/// `mds status`. The result is the exit code: 0 also for a page with an error or a folder
/// with no program, and 2 when the status could not be read.
pub(crate) fn run_status(folder: Option<PathBuf>) -> Result<i32, MdsError> {
    match folder {
        Some(folder) => one_folder(&Folder::open(Some(folder))?),
        None => each_folder(),
    }
}

fn state_words(state: Option<Kind>) -> &'static str {
    match state {
        None => "not written yet",
        Some(Kind::Now) => "live",
        Some(Kind::Old) => "live but old",
        Some(Kind::NoAnswer) => "no answer now",
        Some(Kind::NeedsYes) => "needs a yes",
        Some(Kind::NeedsStart) => "needs a new start",
        Some(Kind::NeedsSecret) => "needs a secret",
        Some(Kind::NeedsValue) => "needs a value",
        Some(Kind::Error) => "has an error",
        Some(Kind::Stopped) => "stopped",
        Some(Kind::Left) => "no longer in its list",
    }
}

fn by(owner: Owner) -> String {
    let which = match owner.starter {
        Starter::Window => "a window",
        Starter::Autostart => "the program that starts by itself",
    };
    format!("{which} (process {})", owner.pid)
}

// ── One folder ──────────────────────────────────────────────────────────────

fn one_folder(folder: &Folder) -> Result<i32, MdsError> {
    let mut report = Report::default();
    let start = folder.command("start", "");
    let Some(live) = recorded_state(folder)? else {
        report.line(format_args!(
            "This computer does not know {} as a live folder. {start} makes it one.",
            folder.name()
        ));
        report.print()?;
        return Ok(0);
    };
    let owner = live.owner_now().map_err(failed)?;
    let asked = owner.map(|owner| (owner, client::status(&live, &AskLimits::default())));
    let mut code = 0;
    // A program with a list of addresses does not use the stored yes.
    let mut allow_net = false;
    match asked {
        None | Some((_, Err(AskError::NoProgram))) => report.line(format_args!(
            "{}: no program keeps it. Run {start} in a window of its own.",
            folder.name()
        )),
        Some((owner, Ok(answer))) => {
            allow_net = answer.allow_net;
            running(&mut report, folder, owner, &answer);
        }
        Some((owner, Err(error))) => {
            code = 2;
            match &error {
                AskError::NoAnswer {
                    program: Some(version),
                    ..
                } if version != client::PROGRAM => {
                    report.line(format_args!("{} is kept by {}.", folder.name(), by(owner)));
                    tell_other_version(version, folder);
                }
                _ => report.line(format_args!(
                    "{} is kept by {}. Its pages are not known: {error}.",
                    folder.name(),
                    by(owner)
                )),
            }
        }
    }
    by_itself(&mut report, folder)?;
    kept_and_allowed(&mut report, folder, &live, allow_net)?;
    report.print()?;
    Ok(code)
}

/// Whether the folder starts by itself, and why its last start failed.
fn by_itself(report: &mut Report, folder: &Folder) -> Result<(), MdsError> {
    if let Some(state) = StateFolder::look(environment).map_err(failed)? {
        let starts = service::self_starts(&state)?;
        let words = service::status_words(&state, &starts, folder);
        if !words.is_empty() {
            report.line(words.trim_start());
        }
    }
    Ok(())
}

/// What the program of the folder says about it.
fn running(report: &mut Report, folder: &Folder, owner: Owner, answer: &FolderAnswer) {
    let version = &answer.program;
    report.line(format_args!(
        "{} is kept by {}, mds {version}.",
        folder.name(),
        by(owner)
    ));
    if version != client::PROGRAM {
        report.line(format_args!(
            "That program is mds {version}, and this command is mds {}. This command changes \
             nothing.",
            client::PROGRAM
        ));
    }
    if answer.gone {
        report.line("The folder is gone, or it is another folder now. No page is made.");
    }
    if answer.pages.is_empty() {
        report.line("Pages: none");
    } else {
        report.line("Pages:");
        report.lines(answer.pages.iter().map(|page| page_line(folder, page)));
    }
    if answer.pages.iter().any(|page| page.answer_errors > 0) {
        report.line("`mds read` of an answer page shows its error.");
    }
    if !answer.refused.is_empty() {
        report.line("Not a page, or not written:");
        report.lines(answer.refused.iter().map(|refused| {
            // The line that counts the names that are left out has no name.
            if refused.name.is_empty() {
                format!("  {}", refused.why)
            } else {
                format!("  {}: {}", refused.name, refused.why)
            }
        }));
    }
    if let Some(limit) = &answer.limit {
        report.line(limit);
    }
    report.lines(answer.faults.iter().cloned());
    if let Some(why) = &answer.watching_off {
        report.line(format_args!(
            "The folder is not watched: {why}. A regular look still finds changes, each {} \
             seconds.",
            LOOK_EVERY.as_secs()
        ));
    }
    if !answer.add_to_ignore.is_empty() {
        report.line(format_args!(
            "Add these lines to {}, so that a search finds the pages and not the templates:",
            folder.file(".ignore")
        ));
        // As they are, so that a person can copy them.
        report.lines(answer.add_to_ignore.iter().cloned());
    }
}

fn page_line(folder: &Folder, page: &PageStatus) -> String {
    let mut line = format!(
        "  {}: {}",
        folder.file(&format!("{}.md", page.page)),
        state_words(page.state)
    );
    if let Some(end) = &page.end {
        line.push_str(", until ");
        line.push_str(end);
    }
    if let Some(error) = &page.error {
        line.push_str(": ");
        line.push_str(error);
    }
    if !page.no_use.is_empty() {
        let names: Vec<String> = page.no_use.iter().map(|name| format!("`{name}`")).collect();
        line.push_str("; no line of the template uses ");
        line.push_str(&names.join(", "));
    }
    match page.answer_errors {
        0 => {}
        1 => line.push_str("; 1 answer page has an error"),
        count => line.push_str(&format!("; {count} answer pages have an error")),
    }
    line
}

/// What the state folder holds about the folder, also with no program.
fn kept_and_allowed(
    report: &mut Report,
    folder: &Folder,
    live: &LiveFolder,
    allow_net: bool,
) -> Result<(), MdsError> {
    let kept = kept_edits(live).map_err(failed)?;
    if !kept.is_empty() {
        report.line("Edits that were kept:");
        report.lines(kept.iter().map(|edit| {
            format!(
                "  {}, {}, {} bytes: {}",
                folder.file(&format!("{}.md", edit.page)),
                utc(edit.at),
                edit.bytes,
                safe_path(&edit.file)
            )
        }));
    }
    // The stored yes: a run with `--allow-net` has a list of its own, which no file holds.
    let origins = Grant::stored(live).origins();
    let unused = if allow_net {
        " (this run uses its --allow-net and not the stored yes)"
    } else {
        ""
    };
    if origins.is_empty() {
        report.line(format_args!("Addresses of the stored yes{unused}: none"));
    } else {
        report.line(format_args!("Addresses of the stored yes{unused}:"));
        report.lines(origins.iter().map(|origin| format!("  {origin}")));
    }
    Ok(())
}

// ── Each folder ─────────────────────────────────────────────────────────────

fn each_folder() -> Result<i32, MdsError> {
    let mut report = Report::default();
    let state = StateFolder::look(environment).map_err(failed)?;
    let known = state
        .map(|state| state.known().map(|known| (state, known)))
        .transpose()
        .map_err(failed)?;
    let Some((state, known)) =
        known.filter(|(_, known)| !known.folders.is_empty() || !known.damaged.is_empty())
    else {
        report.line("This computer knows no live folder. `mds start <folder>` makes one.");
        report.print()?;
        return Ok(0);
    };
    let starts = service::self_starts(&state)?;
    // One line for each, printed as it is known: an answer can take its time.
    for folder in &known.folders {
        let mut line = Report::default();
        let path = folder.folder.path().to_owned();
        let named = Folder {
            typed: path.clone(),
            path,
        };
        line.line(format_args!(
            "{}: {}{}",
            safe_path(folder.folder.path()),
            how_it_stands(folder),
            service::status_words(&state, &starts, &named)
        ));
        line.print()?;
    }
    for damaged in &known.damaged {
        report.line(format_args!(
            "{}: this folder of the state folder cannot be read.",
            safe_path(damaged)
        ));
    }
    if known.more {
        report.line("There are more live folders than one list shows.");
    }
    report.line("`mds status <folder>` shows the pages of one folder.");
    report.print()?;
    Ok(0)
}

/// What one line of the list says after the path of the folder.
fn how_it_stands(known: &KnownFolder) -> String {
    let owner = match known.folder.owner_now() {
        Ok(owner) => owner,
        Err(error) => return format!("its state cannot be read: {}.", safe_inline(error)),
    };
    let gone = if known.gone { "the folder is gone" } else { "" };
    let Some(owner) = owner else {
        return if known.gone {
            format!("{gone}.")
        } else {
            "no program keeps it.".to_owned()
        };
    };
    let mut line = match gone {
        "" => format!("kept by {}", by(owner)),
        gone => format!("{gone}. It is kept by {}", by(owner)),
    };
    let limits = AskLimits {
        read: LIST_ANSWER,
        ..AskLimits::default()
    };
    match client::status(&known.folder, &limits) {
        Ok(answer) if answer.program != client::PROGRAM => {
            line.push_str(&other_version(&answer.program));
        }
        Ok(answer) => {
            line.push_str(". Pages: ");
            line.push_str(&counts(&answer.pages));
            line.push('.');
        }
        Err(AskError::NoAnswer {
            program: Some(version),
            ..
        }) if version != client::PROGRAM => line.push_str(&other_version(&version)),
        Err(_) => line.push_str(". It gives no answer."),
    }
    line
}

fn other_version(version: &str) -> String {
    format!(", mds {version}, and this is mds {}.", client::PROGRAM)
}

/// The number of pages for each state that a page has.
fn counts(pages: &[PageStatus]) -> String {
    let counted: Vec<String> = STATES
        .iter()
        .filter_map(|state| {
            let count = pages.iter().filter(|page| page.state == *state).count();
            (count > 0).then(|| format!("{}: {count}", state_words(*state)))
        })
        .collect();
    if counted.is_empty() {
        "none".to_owned()
    } else {
        counted.join("; ")
    }
}
