//! `mds start --autostart`, and what `mds stop` and `mds status` do with a folder that
//! starts by itself after a restart of the computer.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use mds::MdsError;
use mds_runtime::autostart::{
    self, After, AutostartError, Found, Listed, Removed, System, SystemRunner,
};
use mds_runtime::client::{self, AskLimits, FolderAnswer, Kind, PageStatus, RefusedPage};
use mds_runtime::state::{LiveFolder, Relation, Starter, StateError, StateFolder};
use mds_runtime::text::command_path;

use super::window::{Lines, Standing};
use super::{ask_to_start, environment, failed, program_of, stop_owner, Asked, Folder};
use crate::output::{ewriteln, safe_inline, safe_path};

/// The longest wait for the pages of the program that the system starts.
const FIRST_PAGES: Duration = Duration::from_secs(30);
const FIRST_STEP: Duration = Duration::from_millis(200);

/// The line that names the flag after a start in a window.
pub(super) fn hint(folder: &Folder) -> String {
    let command = command_path(&folder.typed).map_or_else(
        || folder.command("start", " --autostart"),
        |word| format!("mds start {word} --autostart"),
    );
    format!("To start it by itself after you restart the computer: {command}")
}

/// What `--autostart` says for a folder that another run holds; `None`: it goes on.
fn held_by_another_run(folder: &Folder) -> Result<Option<i32>, MdsError> {
    let Some(state) = StateFolder::look(environment).map_err(failed)? else {
        return Ok(None);
    };
    let owner = match state.held_against(&folder.path) {
        Ok(()) => return Ok(None),
        Err(StateError::Held {
            relation: Relation::Same,
            owner: Some(owner),
        }) => owner,
        Err(held @ StateError::Held { .. }) => {
            ewriteln!("{}. Nothing is changed.", safe_inline(held));
            return Ok(Some(2));
        }
        Err(other) => return Err(failed(other)),
    };
    match owner.starter {
        Starter::Window => {
            ewriteln!(
                "A window keeps {}. Stop that window first (Ctrl-C), then run {} again. \
                 Nothing is changed.",
                safe_inline(folder.name()),
                safe_inline(folder.command("start", " --autostart"))
            );
            Ok(Some(2))
        }
        Starter::Autostart => {
            let live = state.recorded(&folder.path).map_err(failed)?;
            let same = live.is_some_and(|live| program_of(&live).is_ok());
            if same && is_listed(&state, &folder.path)? {
                return Ok(kept_already(folder, &state));
            }
            // Another version keeps it: this one puts in its copy and starts again.
            Ok(None)
        }
    }
}

/// What `--autostart` says for a folder that the program of this version keeps and that is
/// in the list; `None`: the entry is gone or not current, so it goes on.
#[must_use]
fn kept_already(folder: &Folder, state: &StateFolder) -> Option<i32> {
    let runner = SystemRunner::for_environment(environment);
    let switched = System::of_this_computer(&runner, environment)
        .and_then(|system| autostart::switch_on_again(&system, state, client::PROGRAM));
    match switched {
        Ok(true) => {
            ewriteln!(
                "{} starts by itself after you restart the computer. The program keeps it already.",
                safe_inline(folder.name())
            );
            Some(0)
        }
        Ok(false) => None,
        Err(error) => {
            ewriteln!(
                "The program keeps {}, but `mds` can not check the entry that starts it after a \
                 restart: {}.",
                safe_inline(folder.name()),
                safe_inline(error)
            );
            Some(2)
        }
    }
}

fn is_listed(state: &StateFolder, path: &Path) -> Result<bool, MdsError> {
    let list = autostart::listed(state).map_err(failed)?;
    Ok(list.iter().any(|listed| Path::new(&listed.path) == path))
}

/// `mds start --autostart`: ask as `mds start` does, make the system start the folder by
/// itself, and say what is live. The result is the exit code.
pub(super) fn turn_on(folder: &Folder, quiet: bool) -> Result<i32, MdsError> {
    if let Some(code) = held_by_another_run(folder)? {
        return Ok(code);
    }
    let refused = match ask_to_start(folder, &[], quiet)? {
        Asked::End(code) => return Ok(code),
        Asked::Start { refused, .. } => refused,
    };
    let state = StateFolder::open(environment).map_err(failed)?;
    let live = state.live(&folder.path).map_err(failed)?;
    let runner = SystemRunner::for_environment(environment);
    let program = std::env::current_exe()
        .and_then(std::fs::read)
        .map_err(|_| failed("this program can not be read"))?;
    let turned = System::of_this_computer(&runner, environment).and_then(|system| {
        autostart::turn_on(&system, &state, &folder.path, &program, client::PROGRAM)
    });
    let added = match turned {
        Ok(turned) => turned.added,
        Err(error) => {
            // With no answer, a program counts as there: no window is named then.
            let held = !matches!(live.owner_now(), Ok(None));
            let listed = is_listed(&state, &folder.path).unwrap_or(false);
            for line in refused_start_lines(folder, error, held, listed) {
                ewriteln!("{}", safe_inline(line));
            }
            return Ok(2);
        }
    };

    let lines = Lines {
        folder,
        listed: false,
        quiet,
    };
    match first_pages(&state, &live, &folder.path, added).and_then(report_of_start) {
        Ok(report) => {
            report.tell(&lines, &refused);
            if !quiet {
                ewriteln!(
                    "It starts by itself after you restart the computer. To turn this off, run \
                     {}.",
                    safe_inline(folder.command("stop", ""))
                );
            }
            Ok(0)
        }
        Err(why) => {
            undo(folder, &state, &live, &why)?;
            Ok(2)
        }
    }
}

/// The lines that say why the folder does not start by itself, and how the folders stand.
/// `held`: a program keeps the folder now. `listed`: the folder is in the list.
#[must_use]
fn refused_start_lines(
    folder: &Folder,
    error: AutostartError,
    held: bool,
    listed: bool,
) -> Vec<String> {
    let (error, restored, stopped) = match error {
        AutostartError::Refused { error, after } => match after {
            After::Restored => (*error, true, Vec::new()),
            After::Stopped(stopped) => (*error, false, stopped),
        },
        other => (other, false, Vec::new()),
    };
    let mut first = format!("{}.", safe_inline(error));
    if restored {
        first.push_str(" The earlier version of `mds` keeps its folders again.");
    }
    // The earlier version can take a moment to hold a folder of the list again.
    if !(held || restored && listed) {
        first.push_str(&format!(
            " To keep the pages in a window, run {}.",
            safe_inline(folder.command("start", ""))
        ));
    }
    let stopped = stopped.into_iter().map(|path| {
        let folder = Folder {
            typed: path.clone(),
            path,
        };
        format!(
            "{} is stopped now. It starts again when you run {} again.",
            folder.shown(),
            folder.command("start", " --autostart")
        )
    });
    std::iter::once(first).chain(stopped).collect()
}

/// Wait for the pages that the program of the system made. The error is why no page is
/// live.
fn first_pages(
    state: &StateFolder,
    live: &LiveFolder,
    folder: &Path,
    added: u64,
) -> Result<FolderAnswer, String> {
    let end = Instant::now() + FIRST_PAGES;
    let mut last = None;
    loop {
        if let Some(failure) = autostart::last_failure(state, folder).filter(|why| why.at >= added)
        {
            return Err(failure.why);
        }
        let owner = live.owner_now().ok().flatten();
        if owner.is_some_and(|owner| owner.starter == Starter::Autostart) {
            let answer = client::status(live, &AskLimits::default())
                .ok()
                .filter(|answer| answer.program == client::PROGRAM);
            if let Some(answer) = answer {
                let pending = |page: &PageStatus| {
                    matches!(standing(page, &answer.refused), Standing::Pending)
                };
                if !answer.pages.iter().any(pending) {
                    return Ok(answer);
                }
                last = Some(answer);
            }
        }
        if Instant::now() >= end {
            // A page that is not made yet says so in its line.
            return last.ok_or_else(|| {
                format!(
                    "the program did not answer in {} seconds",
                    FIRST_PAGES.as_secs()
                )
            });
        }
        thread::sleep(FIRST_STEP);
    }
}

/// How a page of the answer stands.
fn standing(page: &PageStatus, refused: &[RefusedPage]) -> Standing {
    if let Some(not_written) = refused.iter().find(|refused| refused.name == page.page) {
        return Standing::NotWritten(not_written.why.clone());
    }
    let why = || page.error.clone().unwrap_or_default();
    match page.state {
        Some(Kind::Now | Kind::Old) => Standing::Live,
        Some(Kind::NeedsYes) => Standing::NeedsYes,
        Some(Kind::NeedsStart) => Standing::NeedsStart(why()),
        Some(Kind::NeedsSecret) => Standing::NeedsSecret(why()),
        Some(Kind::NeedsValue) => Standing::NeedsValue,
        Some(Kind::NoAnswer) => Standing::NoAnswer(why()),
        Some(Kind::Error) => Standing::Broken(why()),
        // The text of an earlier run.
        Some(Kind::Stopped | Kind::Left) => Standing::Pending,
        None => page
            .error
            .clone()
            .map_or(Standing::Pending, Standing::Broken),
    }
}

/// What the start reports.
struct First {
    pages: BTreeMap<String, Standing>,
    answer: FolderAnswer,
}

impl First {
    fn tell(&self, lines: &Lines<'_>, told: &[(String, String)]) {
        lines.report(&self.pages);
        for (name, why) in told {
            ewriteln!("{}: {}", safe_inline(name), safe_inline(why));
        }
        if let Some(limit) = &self.answer.limit {
            ewriteln!("{}", safe_inline(limit));
        }
        for fault in &self.answer.faults {
            ewriteln!("{}", safe_inline(fault));
        }
    }
}

/// The start failed when the folder has pages and the program can write none of them.
fn report_of_start(answer: FolderAnswer) -> Result<First, String> {
    let pages: BTreeMap<String, Standing> = answer
        .pages
        .iter()
        .map(|page| (page.page.clone(), standing(page, &answer.refused)))
        .collect();
    let mut not_written = pages.values().map(|standing| match standing {
        Standing::NotWritten(why) => Some(why),
        _ => None,
    });
    let first = not_written.next().flatten();
    if let Some(why) = first {
        if not_written.all(|why| why.is_some()) {
            return Err(format!("no page can be written: {why}"));
        }
    }
    Ok(First { pages, answer })
}

/// Take a folder whose start failed out again, so that nothing says more than is true.
fn undo(
    folder: &Folder,
    state: &StateFolder,
    live: &LiveFolder,
    why: &str,
) -> Result<(), MdsError> {
    let removed = autostart::unlist(state, &folder.path).map_err(failed)?;
    // Kept for `mds status`, until the next start.
    autostart::record_failure(state, &folder.path, why).map_err(failed)?;
    if let Some(owner) = live.owner_now().map_err(failed)? {
        if owner.starter == Starter::Autostart {
            stop_owner(live, owner)?;
        }
    }
    ewriteln!(
        "{} does not start by itself: {}",
        safe_inline(folder.name()),
        safe_inline(why)
    );
    take_down(state, removed, true)
}

/// Take the folder out of the list of the folders that start by themselves.
pub(super) fn unlist(folder: &Folder) -> Result<Option<(StateFolder, Removed)>, MdsError> {
    let Some(state) = StateFolder::look(environment).map_err(failed)? else {
        return Ok(None);
    };
    let removed = autostart::unlist(&state, &folder.path).map_err(failed)?;
    Ok(Some((state, removed)))
}

/// With no folder left in the list, take the entry and the copy of the program away.
/// `tell`: a folder was turned off now, so a part that stays is news.
pub(super) fn take_down(state: &StateFolder, removed: Removed, tell: bool) -> Result<(), MdsError> {
    if removed.left > 0 {
        return Ok(());
    }
    let runner = SystemRunner::for_environment(environment);
    let system = System::of_this_computer(&runner, environment);
    let Some(system) = for_a_stop(system, tell)? else {
        return Ok(());
    };
    // Also with nothing turned off now: an earlier stop can have left the entry.
    let torn = autostart::tear_down(&system, state, client::PROGRAM).map_err(failed)?;
    if !tell {
        return Ok(());
    }
    if torn.entry == Found::Foreign {
        let what = system
            .entry_file()
            .map_or_else(|| "the task".to_owned(), |file| safe_path(&file));
        ewriteln!(
            "{} is not the entry that mds wrote, so it stays.",
            safe_inline(what)
        );
    }
    for copy in &torn.left {
        ewriteln!(
            "A copy of the program is in use and stays until the next start: {}",
            safe_inline(safe_path(copy))
        );
    }
    Ok(())
}

/// `system`, what this computer has for a start by itself, for a stop. `tell`: a folder
/// was turned off now. With nothing turned off, a computer that can not do this has nothing
/// left to take away.
fn for_a_stop<T>(system: Result<T, AutostartError>, tell: bool) -> Result<Option<T>, MdsError> {
    match system {
        Ok(system) => Ok(Some(system)),
        Err(_) if !tell => Ok(None),
        Err(error) => Err(failed(error)),
    }
}

/// The folder `typed` that is gone and still starts by itself, so that it can be turned
/// off.
pub(super) fn gone(typed: Option<&PathBuf>) -> Option<Folder> {
    let typed = typed?;
    if typed.is_dir() {
        return None;
    }
    let forms = forms_of_gone(typed, std::env::current_dir().ok());
    let state = StateFolder::look(environment).ok()??;
    let list = autostart::listed(&state).ok()?;
    // The path of the list, so that each look for the folder finds it.
    let path = named_in(&list, &forms)?;
    Some(Folder {
        typed: typed.clone(),
        path,
    })
}

/// The path of the list that one of `forms` names, the first form first. `mds status` shows
/// a path without the verbatim prefix of Windows, so both are compared without it.
#[must_use]
fn named_in(list: &[Listed], forms: &[PathBuf]) -> Option<PathBuf> {
    forms.iter().find_map(|form| {
        let form = autostart::plain_path(form);
        list.iter()
            .map(|listed| PathBuf::from(&listed.path))
            .find(|path| autostart::plain_path(path) == form)
    })
}

/// The forms in which the list can name the folder `typed` that is gone, the best first:
/// the nearest folder above that is still there, resolved, with the rest as typed; then the
/// absolute path as typed. A rest with `..` is only taken as typed. With no `current`
/// folder, a relative path has no form.
#[must_use]
fn forms_of_gone(typed: &Path, current: Option<PathBuf>) -> Vec<PathBuf> {
    let absolute = if typed.is_absolute() {
        typed.to_owned()
    } else {
        match current {
            Some(current) => current.join(typed),
            None => return Vec::new(),
        }
    };
    let resolved = absolute
        .ancestors()
        .skip(1)
        .find(|above| above.is_dir())
        .and_then(|above| {
            let rest = absolute.strip_prefix(above).ok()?;
            if rest.components().any(|part| part == Component::ParentDir) {
                return None;
            }
            Some(std::fs::canonicalize(above).ok()?.join(rest))
        });
    resolved.into_iter().chain([absolute]).collect()
}

/// The folders that start by themselves, and whether the entry of the system stands.
pub(super) struct SelfStarts {
    folders: Vec<PathBuf>,
    /// `None`: no folder starts by itself, so the system is not asked.
    entry: Option<Result<bool, AutostartError>>,
}

/// Look one time for a whole command: Windows is asked for its task.
pub(super) fn self_starts(state: &StateFolder) -> Result<SelfStarts, MdsError> {
    let listed = autostart::listed(state).map_err(failed)?;
    let folders: Vec<PathBuf> = listed
        .into_iter()
        .map(|listed| PathBuf::from(listed.path))
        .collect();
    let entry = (!folders.is_empty()).then(|| {
        let runner = SystemRunner::for_environment(environment);
        System::of_this_computer(&runner, environment)
            .and_then(|system| autostart::entry_stands(&system, state, client::PROGRAM))
    });
    Ok(SelfStarts { folders, entry })
}

/// What `mds status` adds for `folder`: how it starts by itself, and why its last start
/// failed. Empty for another folder.
#[must_use]
pub(super) fn status_words(state: &StateFolder, starts: &SelfStarts, folder: &Folder) -> String {
    let mut words = String::new();
    let entry = starts.entry.as_ref();
    if let Some(entry) = entry.filter(|_| starts.folders.contains(&folder.path)) {
        match entry {
            Ok(true) => words.push_str(" It starts by itself after you restart the computer."),
            Ok(false) => words.push_str(&format!(
                " It does not start by itself now: the entry of the system is missing or off. To \
                 repair this, run {}.",
                folder.command("start", " --autostart")
            )),
            Err(error) => words.push_str(&format!(
                " `mds` can not check the entry that starts it after a restart: {}.",
                safe_inline(error)
            )),
        }
    }
    if let Some(failure) = autostart::last_failure(state, &folder.path) {
        words.push_str(" The last start by itself failed: ");
        words.push_str(&failure.why);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(name: &str, state: Option<Kind>) -> PageStatus {
        PageStatus {
            page: name.to_owned(),
            template: format!("_templates/{name}.mds"),
            state,
            end: None,
            error: None,
            answer_errors: 0,
            no_use: Vec::new(),
        }
    }

    fn answer(pages: Vec<PageStatus>, refused: &[(&str, &str)]) -> FolderAnswer {
        FolderAnswer {
            program: client::PROGRAM.to_owned(),
            revision: 1,
            pages,
            refused: refused
                .iter()
                .map(|(name, why)| RefusedPage {
                    name: (*name).to_owned(),
                    why: (*why).to_owned(),
                })
                .collect(),
            limit: None,
            kept: Vec::new(),
            add_to_ignore: Vec::new(),
            faults: Vec::new(),
            watching_off: None,
            gone: false,
            allow_net: false,
        }
    }

    #[test]
    fn a_folder_that_can_not_be_written_fails_the_start_with_its_reason() {
        let pages = || vec![page("a", Some(Kind::Now)), page("b", Some(Kind::Now))];
        let all = answer(
            pages(),
            &[("a", "permission denied"), ("b", "permission denied")],
        );
        let why = report_of_start(all).map(|_| ()).unwrap_err();
        assert_eq!(why, "no page can be written: permission denied");

        // Controls: one page that is written, or a folder with no page, is no failure.
        let one = report_of_start(answer(pages(), &[("a", "permission denied")])).unwrap();
        assert!(matches!(one.pages["a"], Standing::NotWritten(_)));
        assert!(matches!(one.pages["b"], Standing::Live));
        assert!(report_of_start(answer(Vec::new(), &[])).is_ok());
    }

    #[test]
    fn with_no_current_folder_only_an_absolute_path_has_a_form() {
        assert!(forms_of_gone(Path::new("gone/notes"), None).is_empty());
        let temp = tempfile::tempdir().unwrap();
        let typed = temp.path().join("gone").join("notes");
        assert_eq!(forms_of_gone(&typed, None).last(), Some(&typed));
    }

    #[test]
    fn the_printed_path_names_a_path_of_the_list_with_the_prefix_of_windows() {
        let list = [Listed {
            path: r"\\?\C:\a\notes".to_owned(),
            added: 1,
        }];
        let found = named_in(&list, &[PathBuf::from(r"C:\a\notes")]);
        assert_eq!(found, Some(PathBuf::from(&list[0].path)));
        assert_eq!(named_in(&list, &[PathBuf::from(r"C:\b\notes")]), None);
    }

    /// Windows reads `..` in a path before it looks, so there is nothing to keep as typed.
    #[cfg(unix)]
    #[test]
    fn a_rest_with_two_dots_is_only_taken_as_typed() {
        let temp = tempfile::tempdir().unwrap();
        let typed = temp.path().join("gone/../notes");
        assert_eq!(forms_of_gone(&typed, None), std::slice::from_ref(&typed));
        // Control: with no `..` there is a resolved form too.
        assert_eq!(
            forms_of_gone(&temp.path().join("gone/notes"), None).len(),
            2
        );
    }

    #[test]
    fn a_stop_with_nothing_turned_off_is_silent_on_a_computer_that_can_not_do_this() {
        let none = || Err::<(), _>(AutostartError::NoManager);
        assert!(matches!(for_a_stop(none(), false), Ok(None)));
        // Controls: with a folder turned off now it is news, and a system is passed on.
        assert!(for_a_stop(none(), true).is_err());
        assert!(matches!(for_a_stop(Ok(()), false), Ok(Some(()))));
    }

    fn refused(after: After) -> AutostartError {
        let why = "`launchctl bootstrap` failed: no".to_owned();
        AutostartError::Refused {
            error: Box::new(AutostartError::System(why)),
            after,
        }
    }

    #[test]
    fn a_refused_start_says_how_the_folders_stand() {
        let folder = Folder {
            typed: "notes".into(),
            path: "notes".into(),
        };
        let why = "`launchctl bootstrap` failed: no.";
        let back = "The earlier version of `mds` keeps its folders again.";
        let window = "To keep the pages in a window, run `mds start notes`.";

        // A new folder: the earlier version keeps the others again.
        let lines = refused_start_lines(&folder, refused(After::Restored), false, false);
        assert_eq!(lines, [format!("{why} {back} {window}")]);
        // The folder of the command is one of them, so a program keeps it.
        let lines = refused_start_lines(&folder, refused(After::Restored), false, true);
        assert_eq!(lines, [format!("{why} {back}")]);

        let stopped = After::Stopped(vec!["two".into(), "notes".into()]);
        let one = |name: &str| {
            format!(
                "{name} is stopped now. It starts again when you run `mds start {name} \
                 --autostart` again."
            )
        };
        let lines = refused_start_lines(&folder, refused(stopped), false, true);
        assert_eq!(lines, [format!("{why} {window}"), one("two"), one("notes")]);

        // A program keeps the folder: no line names a window.
        let kept = refused(After::Stopped(Vec::new()));
        assert_eq!(refused_start_lines(&folder, kept, true, true), [why]);
        // Before the start, an error is said as it is.
        let lines = refused_start_lines(&folder, AutostartError::NoManager, false, false);
        assert!(
            lines[0].ends_with(&format!("account. {window}")),
            "{lines:?}"
        );
    }

    #[test]
    fn a_page_is_live_only_with_a_value_that_is_on_it() {
        let standing = |state| standing(&page("a", state), &[]);
        assert!(matches!(standing(Some(Kind::Now)), Standing::Live));
        assert!(matches!(standing(Some(Kind::Old)), Standing::Live));
        assert!(matches!(standing(Some(Kind::NeedsYes)), Standing::NeedsYes));
        assert!(matches!(
            standing(Some(Kind::NeedsValue)),
            Standing::NeedsValue
        ));
        assert!(matches!(
            standing(Some(Kind::NoAnswer)),
            Standing::NoAnswer(_)
        ));
        // The stop text of an earlier run is waited out.
        assert!(matches!(standing(Some(Kind::Stopped)), Standing::Pending));
        assert!(matches!(standing(None), Standing::Pending));
    }
}
