//! `mds start`, `mds allow`, `mds stop`, `mds read` and `mds status`: the commands of a
//! live folder. `mds-runtime` keeps the pages; these ask a person, take the signals and
//! say what happens.

mod ask_person;
mod example;
mod read_page;
mod status;
mod window;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use mds::MdsError;
use mds_runtime::client::{self, AskError, AskLimits};
use mds_runtime::folder::{list_pages, scan};
use mds_runtime::publisher::Guard;
use mds_runtime::state::{LiveFolder, Relation, StateError, StateFolder};
use mds_runtime::trust::{self, Grant, PersonAtTerminal};

use self::ask_person::{Answer, Question, Review};
pub(crate) use self::read_page::run_read;
pub(crate) use self::status::run_status;
use crate::build::parse_allow_items;
use crate::input::resolve_directory_argument;
use crate::output::{catch_compile, catch_panic, ewriteln, safe_inline, safe_path};

/// How long `mds stop` waits until the folder is free.
const STOP_WAIT: Duration = Duration::from_secs(30);
const STOP_STEP: Duration = Duration::from_millis(100);

/// The live folder that a command names.
struct Folder {
    /// The folder as typed, which pages and commands are shown with.
    typed: PathBuf,
    /// The folder itself.
    path: PathBuf,
}

impl Folder {
    /// The folder `typed`, or `.` with no argument. It must be there: nothing makes it.
    fn open(typed: Option<PathBuf>) -> Result<Self, MdsError> {
        let typed = typed.unwrap_or_else(|| PathBuf::from("."));
        if !typed.is_dir() {
            return Err(failed(format!("no folder at {}", safe_path(&typed))));
        }
        let path = resolve_directory_argument(&typed)?;
        Ok(Self { typed, path })
    }

    /// The name of the folder, for a sentence.
    fn name(&self) -> String {
        let name = self.path.file_name().map_or(&*self.path, Path::new);
        safe_path(name)
    }

    /// The folder as typed, for a command that a person can run.
    fn shown(&self) -> String {
        safe_path(&self.typed)
    }

    /// The file `file` of the folder, as a message shows it.
    fn file(&self, file: &str) -> String {
        safe_path(&self.typed.join(file))
    }
}

/// `text` as one word of a command that a person copies, for a POSIX shell and for
/// Windows.
fn argument(text: &str) -> String {
    let plain =
        |c: char| c.is_alphanumeric() || "-._/:=+".contains(c) || (cfg!(windows) && c == '\\');
    if !text.is_empty() && text.chars().all(plain) {
        return text.to_owned();
    }
    // Both read a text in double quotes as one word. These signs still mean something in
    // it, so a text with one of them gets the single quotes of a POSIX shell.
    let special =
        |c: char| matches!(c, '"' | '$' | '`' | '%' | '!') || (!cfg!(windows) && c == '\\');
    if text.chars().any(special) {
        return format!("'{}'", text.replace('\'', "'\\''"));
    }
    // Windows reads `\"` as a quote, so a quoted folder ends with no `\`.
    let text = if cfg!(windows) {
        text.trim_end_matches('\\')
    } else {
        text
    };
    format!("\"{text}\"")
}

/// An error of the runtime or of the system, which already shows no path of its cause.
fn failed(why: impl std::fmt::Display) -> MdsError {
    MdsError::Io {
        message: safe_inline(why),
    }
}

fn environment(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

/// The state of the folder, when a command made it. Nothing is made.
fn recorded_state(folder: &Folder) -> Result<Option<LiveFolder>, MdsError> {
    match StateFolder::look(environment).map_err(failed)? {
        Some(state) => state.recorded(&folder.path).map_err(failed),
        None => Ok(None),
    }
}

/// The version of the program that keeps the folder, when it is not this one.
fn other_version(live: &LiveFolder) -> Option<String> {
    let version = match client::status(live, &AskLimits::default()) {
        Ok(answer) => answer.program,
        Err(AskError::NoAnswer {
            program: Some(version),
            ..
        }) => version,
        Err(_) => return None,
    };
    (version != client::PROGRAM).then_some(version)
}

/// Whether a program of another version keeps the folder. If so, say what to do: a command
/// of this version changes nothing of that program.
fn kept_by_another_version(live: &LiveFolder, folder: &Folder) -> bool {
    let Some(version) = other_version(live) else {
        return false;
    };
    tell_other_version(&version, folder);
    true
}

fn tell_other_version(version: &str, folder: &Folder) {
    ewriteln!(
        "{} is kept by mds {}, and this is mds {}. Stop it with Ctrl-C in its window, then run \
         `mds start {}` again.",
        safe_inline(folder.name()),
        safe_inline(version),
        safe_inline(client::PROGRAM),
        safe_inline(argument(&folder.shown()))
    );
}

/// The guard of each compile and of each connection of a live folder.
struct PageGuard;

impl Guard for PageGuard {
    // The panic gate reads each catch of a compile as a closure with one call.
    #[allow(clippy::redundant_closure)]
    fn run(&self, page: &str, live_round: &mut dyn FnMut()) -> bool {
        // The name "" is a connection of the address of the folder, not a page.
        if page.is_empty() {
            return catch_panic(AssertUnwindSafe(live_round)).is_err();
        }
        catch_compile(Path::new(page), AssertUnwindSafe(|| live_round())).is_err()
    }
}

// ── mds start ───────────────────────────────────────────────────────────────

/// `mds start`: keep the pages of the folder current in this window until a stop.
pub(crate) fn run_start(
    folder: Option<PathBuf>,
    allow_net: &[String],
    quiet: bool,
) -> Result<i32, MdsError> {
    let items = parse_allow_items(allow_net)?;
    let folder = Folder::open(folder)?;
    if let Some(state) = StateFolder::look(environment).map_err(failed)? {
        match state.held_against(&folder.path) {
            Ok(()) => {}
            Err(StateError::Held { relation, owner }) => {
                if relation == Relation::Same {
                    if let Some(live) = state.recorded(&folder.path).map_err(failed)? {
                        kept_by_another_version(&live, &folder);
                    }
                }
                let held = StateError::Held { relation, owner };
                ewriteln!("{}. Nothing is changed.", safe_inline(held));
                return Ok(2);
            }
            Err(other) => return Err(failed(other)),
        }
    }

    let mut scanned = scan(&folder.path, &BTreeSet::new());
    if scanned.pages.is_empty() && items.is_empty() {
        match example::offer(&folder, example::ORIGIN, ask_person::ask, environment)? {
            example::Offered::Added => scanned = scan(&folder.path, &BTreeSet::new()),
            example::Offered::No => return Ok(0),
            example::Offered::NotATerminal => return Ok(2),
        }
    }

    let listed = list_pages(&folder.path, &scanned.pages, &PageGuard);
    let grant = if items.is_empty() {
        let stored =
            recorded_state(&folder)?.map_or_else(Grant::nothing, |live| Grant::stored(&live));
        let review = Review::against(listed, &stored);
        review.tell_left_out(&folder);
        if review.asks() {
            review.show(&folder, &stored);
            match ask_person::ask(Question::Folder) {
                Answer::Yes => allow(&folder, &review, quiet)?,
                Answer::No => tell_nothing_stored(quiet),
                Answer::NotATerminal => return Ok(2),
            }
        }
        None
    } else {
        Some(ask_person::grant_of_run(&items, &listed).map_err(failed)?)
    };

    let live = Arc::new(open_state(&folder, environment)?);
    window::keep_current(&folder, live, grant, &scanned.refused, quiet)
}

/// The state of the folder, made when it is missing.
fn open_state(
    folder: &Folder,
    var: impl FnMut(&str) -> Option<OsString>,
) -> Result<LiveFolder, MdsError> {
    let state = StateFolder::open(var).map_err(failed)?;
    state.live(&folder.path).map_err(failed)
}

/// Store the yes for the records that the person saw.
fn allow(folder: &Folder, review: &Review, quiet: bool) -> Result<(), MdsError> {
    let live = open_state(folder, environment)?;
    let person = PersonAtTerminal::stated_by_the_caller();
    trust::give(&live, person, &review.records()).map_err(failed)?;
    if !quiet {
        ewriteln!("Allowed.");
    }
    Ok(())
}

fn tell_nothing_stored(quiet: bool) {
    if !quiet {
        ewriteln!("Nothing is stored.");
    }
}

// ── mds allow ───────────────────────────────────────────────────────────────

/// `mds allow`: ask for each address that the stored yes does not cover, or with `remove`
/// take the whole yes away.
pub(crate) fn run_allow(
    folder: Option<PathBuf>,
    remove: bool,
    quiet: bool,
) -> Result<i32, MdsError> {
    let folder = Folder::open(folder)?;
    let live = recorded_state(&folder)?;
    if live
        .as_ref()
        .is_some_and(|live| kept_by_another_version(live, &folder))
    {
        return Ok(2);
    }
    let stored = live.as_ref().map_or_else(Grant::nothing, Grant::stored);
    if remove {
        if let Some(live) = &live {
            trust::remove(live).map_err(failed)?;
        }
        if !quiet {
            if stored.origins().is_empty() {
                ewriteln!("No address is allowed for {}.", safe_inline(folder.name()));
            } else {
                ewriteln!("Removed the yes of {}.", safe_inline(folder.name()));
            }
        }
        return Ok(0);
    }

    let scanned = scan(&folder.path, &BTreeSet::new());
    for (name, why) in &scanned.refused {
        ewriteln!("{}: {}", safe_inline(name), safe_inline(why));
    }
    if let Some(limit) = &scanned.limit {
        ewriteln!("{}", safe_inline(limit));
    }
    let listed = list_pages(&folder.path, &scanned.pages, &PageGuard);
    let mut review = Review::against(listed, &stored);
    review.tell_errors();
    review.tell_left_out(&folder);
    if !review.asks() {
        if !quiet {
            tell_allowed(&folder, &stored);
        }
        return Ok(0);
    }
    review.show(&folder, &stored);
    match ask_person::ask(Question::Folder) {
        Answer::Yes => allow(&folder, &review, quiet).map(|()| 0),
        Answer::No => {
            tell_nothing_stored(quiet);
            Ok(1)
        }
        Answer::NotATerminal => Ok(2),
    }
}

/// Say that there is nothing to ask, with the addresses that are allowed.
fn tell_allowed(folder: &Folder, stored: &Grant) {
    ewriteln!("Nothing new to allow.");
    let origins = stored.origins();
    if origins.is_empty() {
        return;
    }
    ewriteln!("Allowed addresses of {}:", safe_inline(folder.name()));
    for origin in origins {
        ewriteln!("  {}", safe_inline(origin));
    }
}

// ── mds stop ────────────────────────────────────────────────────────────────

/// `mds stop`: ask the program that keeps the folder to stop, and wait until the folder
/// is free. No signal is sent and no process is ended.
pub(crate) fn run_stop(folder: Option<PathBuf>, quiet: bool) -> Result<i32, MdsError> {
    let folder = Folder::open(folder)?;
    let live = recorded_state(&folder)?;
    let owner = match &live {
        Some(live) => live.owner_now().map_err(failed)?,
        None => None,
    };
    let (Some(live), Some(owner)) = (live, owner) else {
        if !quiet {
            ewriteln!("No program keeps {}.", safe_inline(folder.name()));
        }
        return Ok(0);
    };
    if kept_by_another_version(&live, &folder) {
        return Ok(2);
    }
    live.ask_to_stop(&owner).map_err(failed)?;
    let end = Instant::now() + STOP_WAIT;
    while Instant::now() < end {
        thread::sleep(STOP_STEP);
        // A look that fails says nothing about the owner.
        if live.owner_now().is_ok_and(|now| now != Some(owner)) {
            if !quiet {
                ewriteln!(
                    "Stopped. No program keeps {} now.",
                    safe_inline(folder.name())
                );
            }
            return Ok(0);
        }
    }
    ewriteln!(
        "The program (process {}) did not stop in {} seconds. It still keeps {}.",
        safe_inline(owner.pid),
        safe_inline(STOP_WAIT.as_secs()),
        safe_inline(folder.name())
    );
    Ok(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_of_a_printed_command_is_quoted_only_when_a_shell_needs_it() {
        for plain in ["notes", "./notes/ops/deploy.md", "env=test", "who=é"] {
            assert_eq!(argument(plain), plain);
        }
        for (text, word) in [
            ("my notes", "\"my notes\""),
            ("who=John Smith", "\"who=John Smith\""),
            ("a; echo b", "\"a; echo b\""),
            ("a,b", "\"a,b\""),
            ("~/notes", "\"~/notes\""),
            ("it's", "\"it's\""),
            ("", "\"\""),
            // A sign that a shell reads in double quotes too.
            ("$(touch x)", "'$(touch x)'"),
            ("a`b", "'a`b'"),
            ("say \"hi\"", "'say \"hi\"'"),
            ("it's $1", "'it'\\''s $1'"),
        ] {
            assert_eq!(argument(text), word, "{text}");
        }
    }
}
