//! `mds start`, `mds allow`, `mds stop`, `mds read` and `mds status`: the commands of a
//! live folder, and the hidden command of the program that starts by itself. `mds-runtime`
//! keeps the pages; these ask a person, take the signals and say what happens.

mod ask_person;
mod background;
mod changes_list;
#[cfg(windows)]
mod console_close;
mod example;
mod mcp;
mod mcp_wire;
mod read_page;
mod service;
mod status;
mod window;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use mds::{AllowItem, MdsError};
use mds_runtime::client::{self, AskError, AskLimits, FolderAnswer};
use mds_runtime::folder::{list_pages, scan};
use mds_runtime::publisher::Guard;
use mds_runtime::repo::{self, GitProgram};
use mds_runtime::state::{LiveFolder, Owner, Relation, Starter, StateError, StateFolder};
use mds_runtime::text::command_path;
use mds_runtime::trust::{self, Grant, PersonAtTerminal};

pub(crate) use self::ask_person::typed_yes;
use self::ask_person::{Answer, Question, Review};
pub(crate) use self::background::run_autostart;
pub(crate) use self::changes_list::run_changes;
pub(crate) use self::mcp::run_mcp;
pub(crate) use self::read_page::run_read;
pub(crate) use self::status::run_status;
use crate::build::parse_allow_items;
use crate::input::resolve_directory_argument;
use crate::output::{catch_compile, catch_panic, ewriteln, safe_inline, safe_path};

/// How long `mds stop` waits until the folder is free.
const STOP_WAIT: Duration = Duration::from_secs(30);
const STOP_STEP: Duration = Duration::from_millis(100);

/// The live folder that a command names.
#[derive(Clone)]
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

    /// The folder as typed, for a sentence.
    fn shown(&self) -> String {
        safe_path(&self.typed)
    }

    /// `mds {verb}` with the folder and `options`, in backticks. With no ready command,
    /// the command with no folder, and the folder in words.
    fn command(&self, verb: &str, options: &str) -> String {
        match command_path(&self.typed) {
            Some(folder) => format!("`mds {verb} {folder}{options}`"),
            None => format!("`mds {verb}{options}` in the folder {}", self.shown()),
        }
    }

    /// The file `file` of the folder, as a message shows it.
    fn file(&self, file: &str) -> String {
        safe_path(&self.typed.join(file))
    }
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

/// What the program that keeps the folder answers, `None` with no answer. The error is
/// the version of a program that is not this one.
fn program_of(live: &LiveFolder) -> Result<Option<FolderAnswer>, String> {
    match client::status(live, &AskLimits::default()) {
        Ok(answer) if answer.program == client::PROGRAM => Ok(Some(answer)),
        Ok(answer) => Err(answer.program),
        Err(AskError::NoAnswer {
            program: Some(theirs),
            ..
        }) if theirs != client::PROGRAM => Err(theirs),
        Err(_) => Ok(None),
    }
}

/// Whether a program of another version keeps the folder. If so, say what to do: a command
/// of this version changes nothing of that program.
fn kept_by_another_version(live: &LiveFolder, folder: &Folder) -> bool {
    program_of(live)
        .map_err(|theirs| tell_other_version(&theirs, folder))
        .is_err()
}

fn tell_other_version(version: &str, folder: &Folder) {
    ewriteln!("{}", safe_inline(other_version(version, folder)));
}

/// The words for a program of another version that keeps `folder`.
fn other_version(version: &str, folder: &Folder) -> String {
    let owner = recorded_state(folder)
        .ok()
        .flatten()
        .and_then(|live| live.owner_now().ok().flatten());
    // The program that starts by itself has no window: a new start replaces it.
    let (first, options) = match owner.map(|owner| owner.starter) {
        Some(Starter::Autostart) => ("Run", " --autostart"),
        _ => ("Stop it with Ctrl-C in its window, then run", ""),
    };
    format!(
        "{} is kept by mds {version}, and this is mds {}. {first} {} again.",
        folder.name(),
        client::PROGRAM,
        folder.command("start", options)
    )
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

/// `mds start`: keep the pages of the folder current in this window until a stop. With
/// `autostart` the system starts the folder instead, and the command ends.
pub(crate) fn run_start(
    folder: Option<PathBuf>,
    allow_net: &[String],
    autostart: bool,
    quiet: bool,
) -> Result<i32, MdsError> {
    let items = parse_allow_items(allow_net)?;
    let folder = Folder::open(folder)?;
    if autostart {
        return service::turn_on(&folder, quiet);
    }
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

    let (refused, grant) = match ask_to_start(&folder, &items, quiet)? {
        Asked::End(code) => return Ok(code),
        Asked::Start { refused, grant } => (refused, grant),
    };
    let live = Arc::new(open_state(&folder, environment)?);
    window::keep_current(&folder, live, grant, &refused, quiet)
}

/// How the question of a start ends.
enum Asked {
    /// Nothing is started, and the command ends with this code.
    End(i32),
    Start {
        /// The templates that are no page, each with its reason.
        refused: Vec<(String, String)>,
        /// The yes of a run with a list of addresses.
        grant: Option<Grant>,
    },
}

/// Offer the example for a folder with no template, and ask for the addresses that the
/// stored yes does not cover. `items` is the list of `--allow-net`.
fn ask_to_start(folder: &Folder, items: &[AllowItem], quiet: bool) -> Result<Asked, MdsError> {
    let mut scanned = scan(&folder.path, &BTreeSet::new());
    if scanned.pages.is_empty() && items.is_empty() {
        match example::offer(folder, example::ORIGIN, ask_person::ask, environment)? {
            example::Offered::Added => scanned = scan(&folder.path, &BTreeSet::new()),
            example::Offered::No => return Ok(Asked::End(0)),
            example::Offered::NotATerminal => return Ok(Asked::End(2)),
        }
    }

    let listed = list_pages(&folder.path, &scanned.pages, &PageGuard);
    let grant = if items.is_empty() {
        let stored =
            recorded_state(folder)?.map_or_else(Grant::nothing, |live| Grant::stored(&live));
        let review = Review::against(listed, &stored);
        review.tell_left_out(folder);
        if review.asks() {
            review.show(folder, &stored);
            match ask_person::ask(Question::Folder) {
                Answer::Yes => allow(folder, &review, quiet)?,
                Answer::No => tell_nothing_stored(quiet),
                Answer::NotATerminal => return Ok(Asked::End(2)),
            }
        }
        None
    } else {
        Some(ask_person::grant_of_run(items, &listed).map_err(failed)?)
    };
    Ok(Asked::Start {
        refused: scanned.refused,
        grant,
    })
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
    trust::give(&live, person, &review.records(), review.now()).map_err(failed)?;
    if !quiet {
        ewriteln!("Allowed.");
    }
    review.tell_missing_secrets(&live);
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
    let program = match live.as_ref().map(program_of).transpose() {
        Ok(answer) => answer.flatten(),
        Err(theirs) => {
            tell_other_version(&theirs, &folder);
            return Ok(2);
        }
    };
    // A run with a list does not read the stored yes, so a change of it does nothing
    // there. These lines are no status lines: `--quiet` keeps them.
    let run_has_list = program.is_some_and(|answer| answer.allow_net);
    let stored = live.as_ref().map_or_else(Grant::nothing, Grant::stored);
    if remove {
        if let Some(live) = &live {
            trust::remove(live).map_err(failed)?;
        }
        let had_a_yes = !stored.origins().is_empty();
        if !quiet {
            if had_a_yes {
                ewriteln!("Removed the yes of {}.", safe_inline(folder.name()));
            } else {
                ewriteln!("No address is allowed for {}.", safe_inline(folder.name()));
            }
        }
        if had_a_yes && run_has_list {
            ewriteln!(
                "The program that runs now uses the addresses of its `--allow-net` and not \
                 the stored yes. The removal counts from the next start without `--allow-net`."
            );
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
    let tell_later = || {
        if run_has_list {
            ewriteln!(
                "The program that runs now uses the addresses of its `--allow-net` and not \
                 this yes. The yes counts from the next start without `--allow-net`."
            );
        }
    };
    if !review.asks() {
        if !quiet {
            tell_allowed(&folder, &stored);
        }
        tell_later();
        return Ok(0);
    }
    review.show(&folder, &stored);
    match ask_person::ask(Question::Folder) {
        Answer::Yes => {
            allow(&folder, &review, quiet)?;
            tell_later();
            Ok(0)
        }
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

/// `mds stop`: ask the program that keeps the folder to stop, wait until the folder is
/// free, and turn its start by itself off. No signal is sent and no process is ended by
/// this command.
pub(crate) fn run_stop(folder: Option<PathBuf>, quiet: bool) -> Result<i32, MdsError> {
    let folder = match service::gone(folder.as_ref()) {
        Some(gone) => gone,
        None => Folder::open(folder)?,
    };
    let live = recorded_state(&folder)?;
    let owner = match &live {
        Some(live) => live.owner_now().map_err(failed)?,
        None => None,
    };
    if owner.is_some()
        && live
            .as_ref()
            .is_some_and(|live| kept_by_another_version(live, &folder))
    {
        return Ok(2);
    }
    // The list first: the program of the entry must not start the folder again.
    let unlisted = service::unlist(&folder)?;
    let was = unlisted.as_ref().is_some_and(|(_, removed)| removed.was);
    let off = if was {
        " It does not start by itself any more."
    } else {
        ""
    };

    let code = match (&live, owner) {
        (Some(live), Some(owner)) => {
            if stop_owner(live, owner)? {
                if !quiet {
                    ewriteln!(
                        "Stopped. No program keeps {} now.{}",
                        safe_inline(folder.name()),
                        safe_inline(off)
                    );
                }
                free_names(live);
                0
            } else {
                ewriteln!(
                    "The program (process {}) did not stop in {} seconds. It still keeps {}.",
                    safe_inline(owner.pid),
                    safe_inline(STOP_WAIT.as_secs()),
                    safe_inline(folder.name())
                );
                2
            }
        }
        _ => {
            if !quiet {
                ewriteln!(
                    "No program keeps {}.{}",
                    safe_inline(folder.name()),
                    safe_inline(off)
                );
            }
            if let Some(live) = &live {
                free_names(live);
            }
            0
        }
    };
    if let Some((state, removed)) = unlisted {
        service::take_down(&state, removed, was)?;
    }
    Ok(code)
}

/// Let Git report each file again that is no live page now, such as a template that was
/// moved to the name of its page. The stop is good also when this fails.
fn free_names(live: &LiveFolder) {
    // A folder that is gone has no file for Git to report.
    if !live.path().is_dir() {
        return;
    }
    if let Err(reason) = repo::free_names(&GitProgram::default(), live) {
        ewriteln!(
            "Git can still ignore a file that is not a live page: {}.",
            safe_inline(reason)
        );
    }
}

/// Ask the run `owner` to stop, and wait until it no longer holds the folder. `false`: not
/// within [`STOP_WAIT`].
fn stop_owner(live: &LiveFolder, owner: Owner) -> Result<bool, MdsError> {
    live.ask_to_stop(&owner).map_err(failed)?;
    let end = Instant::now() + STOP_WAIT;
    while Instant::now() < end {
        thread::sleep(STOP_STEP);
        // A look that fails says nothing about the owner.
        if live.owner_now().is_ok_and(|now| now != Some(owner)) {
            return Ok(true);
        }
    }
    Ok(false)
}
