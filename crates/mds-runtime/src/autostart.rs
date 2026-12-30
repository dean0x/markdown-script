//! The start of live folders by themselves after a restart of the computer.
//!
//! One entry of the system for each user of the computer ([`system`], [`entry_text`]), and one
//! copy of the program for all folders, in the state folder: `bin/mds-<version>`, for its
//! owner alone. The entry names only this copy, so a removed or new installation of mds
//! changes nothing until a person starts a folder again. The folders are a list in
//! `autostart/`, which the program that the entry starts reads each few seconds. A folder
//! whose start failed has its reason in a small file there.
//!
//! The order of a turn on is copy, list, entry, start; of a turn off list, folder, entry,
//! copy. So a stop in the middle leaves nothing that says more than is true. A start that the
//! system refuses puts the list back, and the entry of an earlier version. While the system
//! refuses to stop the program of an entry, the entry and the copy stay.

#[cfg(unix)]
mod above;
mod account;
pub mod entry_text;
pub mod system;
#[cfg(windows)]
pub mod windows;

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use self::entry_text::Named;
use self::system::entry_stays;
pub use self::system::{Call, Found, Os, Ran, Runner, System, SystemRunner};
use crate::state::{
    folder_name, wait_for_lock, write_json, Dir, LiveFolder, Owner, Starter, StateError,
    StateFolder,
};
use crate::text::{command_path, io_cause, safe_inline, safe_path};
use crate::write::{self, CappedRead, Locked};

const FOLDER: &str = "autostart";
const BIN: &str = "bin";
const LIST: &str = "folders.json";
const LOCK: &str = "lock";
/// The private copy of the Windows task.
const TASK: &str = "task.xml";
const PROGRAM_PREFIX: &str = "mds-";
const LIST_VERSION: u32 = 1;
const MAX_LIST_BYTES: u64 = 1024 * 1024;
/// The most folders that start by themselves.
const MAX_LISTED: usize = 256;
const MAX_FAILURE_BYTES: u64 = 8 * 1024;
const MAX_WHY: usize = 1000;
const MAX_PROGRAM_BYTES: u64 = 512 * 1024 * 1024;
/// The most entries of `bin` that are looked at.
const MAX_PROGRAMS: usize = 1000;
/// The longest wait for the folders of the program that is replaced.
const OLD_STOP: Duration = Duration::from_secs(10);
const STEP: Duration = Duration::from_millis(100);
/// Windows can hold a program that just ended for a moment.
const REMOVE_TRIES: u32 = if cfg!(windows) { 20 } else { 1 };
const REMOVE_PAUSE: Duration = Duration::from_millis(250);

/// Why the start by itself can not be changed.
#[derive(Debug)]
pub enum AutostartError {
    State(StateError),
    /// The list of the folders can not be used.
    Damaged(PathBuf),
    /// Another user can change this folder, which holds the program or a folder around it.
    Writable {
        folder: PathBuf,
        owner: FolderOwner,
    },
    /// A value of the entry that its format can not hold.
    Value(&'static str),
    /// Linux with no systemd user manager.
    NoManager,
    /// This computer or this run can not start a program by itself.
    Unavailable(String),
    /// Something with the name of the entry that mds did not write.
    Foreign(String),
    /// The copy of the program.
    Program(String),
    /// A program of the system, or the file of the entry.
    System(String),
    /// Windows: the task is gone, and the program that it started still keeps a folder.
    TaskGone,
    /// The system refused the start. `after`: how the folders that started by themselves
    /// before stand now.
    Refused {
        error: Box<AutostartError>,
        after: After,
    },
}

/// How the folders of earlier starts stand after a start that the system refused.
#[derive(Debug, PartialEq, Eq)]
pub enum After {
    /// The entry of the earlier version is back, and it keeps its folders again.
    Restored,
    /// The folders that the program kept before and does not keep now.
    Stopped(Vec<PathBuf>),
}

/// Who owns a folder that another user can change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderOwner {
    /// The user of this run.
    Me,
    Administrator,
    /// Another user: no command of this user repairs the folder.
    Other,
}

impl fmt::Display for AutostartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const HERE: &str = "the start by itself is not possible here";
        match self {
            Self::State(error) => error.fmt(f),
            Self::Damaged(list) => write!(
                f,
                "the list of the folders that start by themselves is damaged: {}. Delete this \
                 file, then run `mds start <folder> --autostart` for each folder",
                safe_path(list)
            ),
            Self::Writable { folder, owner } => {
                let shown = safe_path(folder);
                if *owner == FolderOwner::Other {
                    return write!(
                        f,
                        "another user owns the folder {shown}, so nothing is registered"
                    );
                }
                write!(
                    f,
                    "another user can possibly write the folder {shown}, so nothing is \
                     registered. "
                )?;
                // Words follow the command, so no mark of a sentence is copied with it.
                let sudo = if *owner == FolderOwner::Administrator {
                    "sudo "
                } else {
                    ""
                };
                match command_path(folder) {
                    Some(word) => write!(f, "Run {sudo}chmod go-w {word} to repair this"),
                    None => f.write_str(
                        "Take the write right of the group and of all users away from this folder",
                    ),
                }
            }
            Self::Value(why) => write!(f, "a value of the entry {why}"),
            Self::NoManager => write!(
                f,
                "{HERE}: this computer has no systemd user manager for your account"
            ),
            Self::Unavailable(why) => write!(f, "{HERE}: {why}"),
            Self::Foreign(entry) => write!(
                f,
                "{entry} is there already, and mds did not write it for this state folder. It \
                 is not changed"
            ),
            Self::Program(why) | Self::System(why) => f.write_str(why),
            Self::TaskGone => f.write_str(
                "the task that starts mds is gone, and its program still runs. Sign out of \
                 Windows, sign in again, then run this command again",
            ),
            Self::Refused { error, .. } => error.fmt(f),
        }
    }
}

impl std::error::Error for AutostartError {}

impl From<StateError> for AutostartError {
    fn from(error: StateError) -> Self {
        Self::State(error)
    }
}

/// A folder that starts by itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listed {
    /// The canonical path of the folder.
    pub path: String,
    /// When it was put in the list, in milliseconds since 1970: a new value asks for a
    /// new start of the folder.
    pub added: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListFile {
    version: u32,
    folders: Vec<Listed>,
}

/// Why the last start of a folder by itself failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    pub why: String,
    /// In milliseconds since 1970.
    pub at: u64,
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// The path without the verbatim prefix of Windows, which the system of the entry does
/// not read, and which a person does not type.
#[must_use]
pub fn plain_path(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_owned();
    };
    match (text.strip_prefix(r"\\?\UNC\"), text.strip_prefix(r"\\?\")) {
        (Some(share), _) => PathBuf::from(format!(r"\\{share}")),
        (None, Some(local)) => PathBuf::from(local),
        (None, None) => path.to_owned(),
    }
}

fn as_text(path: &Path) -> Result<&str, AutostartError> {
    path.to_str()
        .ok_or(AutostartError::Value("is a path that is not text"))
}

/// The name of the copy of the version `version`.
fn program_name(version: &str) -> String {
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    format!("{PROGRAM_PREFIX}{version}{suffix}")
}

/// Where the state folder `root` has the copy of the version `version`.
#[must_use]
fn copy_at(root: &Path, version: &str) -> PathBuf {
    root.join(BIN).join(program_name(version))
}

/// What the entry of the state folder `root` names for the copy `copy` of mds `version`.
fn named_for<'a>(
    root: &'a Path,
    copy: &'a Path,
    version: &'a str,
) -> Result<Named<'a>, AutostartError> {
    Ok(Named {
        program: as_text(copy)?,
        state: as_text(root)?,
        version,
    })
}

// ── The list ────────────────────────────────────────────────────────────────

fn read_list(dir: &Dir) -> Result<Vec<Listed>, AutostartError> {
    let target = dir.file(LIST);
    let damaged = || AutostartError::Damaged(dir.path().join(LIST));
    let bytes = match write::read_capped(&target, MAX_LIST_BYTES) {
        Ok(None) => return Ok(Vec::new()),
        Ok(Some(CappedRead::Bytes {
            bytes,
            private: true,
        })) => bytes,
        _ => return Err(damaged()),
    };
    serde_json::from_slice::<ListFile>(&bytes)
        .ok()
        .filter(|list| list.version == LIST_VERSION && list.folders.len() <= MAX_LISTED)
        .map(|list| list.folders)
        .ok_or_else(damaged)
}

fn write_list(dir: &Dir, folders: &[Listed]) -> Result<(), AutostartError> {
    if folders.len() > MAX_LISTED {
        return Err(AutostartError::Program(format!(
            "no more than {MAX_LISTED} folders can start by themselves"
        )));
    }
    let list = ListFile {
        version: LIST_VERSION,
        folders: folders.to_vec(),
    };
    Ok(write_json(&dir.file(LIST), &list, MAX_LIST_BYTES)?)
}

/// The folders that start by themselves. Nothing is made.
///
/// # Errors
///
/// [`AutostartError::Damaged`] and [`AutostartError::State`].
pub fn listed(state: &StateFolder) -> Result<Vec<Listed>, AutostartError> {
    match state.found_child(FOLDER)? {
        Some(dir) => read_list(&dir),
        None => Ok(Vec::new()),
    }
}

/// The folder of the list, held so that one command at a time changes it.
struct Change {
    dir: Dir,
    _lock: Locked,
}

fn hold_list(state: &StateFolder) -> Result<Change, AutostartError> {
    let dir = state.child(FOLDER)?;
    let lock = wait_for_lock(&dir.file(LOCK))?;
    Ok(Change { dir, _lock: lock })
}

/// What [`unlist`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Removed {
    /// The folder was in the list.
    pub was: bool,
    /// The folders that are left.
    pub left: usize,
}

/// Take the folder at the canonical path `folder` out of the list, and forget why its
/// last start failed. A list that was never made stays so.
///
/// # Errors
///
/// [`AutostartError::Damaged`] and [`AutostartError::State`]; the list is not changed.
pub fn unlist(state: &StateFolder, folder: &Path) -> Result<Removed, AutostartError> {
    let path = as_text(folder)?;
    if state.found_child(FOLDER)?.is_none() {
        return Ok(Removed {
            was: false,
            left: 0,
        });
    }
    let change = hold_list(state)?;
    let mut list = read_list(&change.dir)?;
    let before = list.len();
    list.retain(|listed| listed.path != path);
    let was = list.len() != before;
    if was {
        write_list(&change.dir, &list)?;
    }
    drop_failure(&change.dir, folder);
    Ok(Removed {
        was,
        left: list.len(),
    })
}

// ── Why a start failed ──────────────────────────────────────────────────────

fn failure_file(folder: &Path) -> String {
    format!("failed-{}.json", folder_name(folder))
}

fn drop_failure(dir: &Dir, folder: &Path) {
    // One that stays is replaced by the next failure, and a new start removes it again.
    let _ = write::remove_proven(&dir.file(failure_file(folder)), |_| Ok(true));
}

/// Why the last start of the folder by itself failed; `None` when it did not.
#[must_use]
pub fn last_failure(state: &StateFolder, folder: &Path) -> Option<Failure> {
    let dir = state.found_child(FOLDER).ok()??;
    let target = dir.file(failure_file(folder));
    match write::read_capped(&target, MAX_FAILURE_BYTES) {
        Ok(Some(CappedRead::Bytes {
            bytes,
            private: true,
        })) => serde_json::from_slice(&bytes).ok(),
        _ => None,
    }
}

/// Keep why the start of the folder failed, in place of an earlier reason.
///
/// # Errors
///
/// [`AutostartError::State`].
pub fn record_failure(state: &StateFolder, folder: &Path, why: &str) -> Result<(), AutostartError> {
    let dir = state.child(FOLDER)?;
    let record = Failure {
        why: why.chars().take(MAX_WHY).collect(),
        at: now_millis(),
    };
    Ok(write_json(
        &dir.file(failure_file(folder)),
        &record,
        MAX_FAILURE_BYTES,
    )?)
}

/// Forget why an earlier start of the folder failed.
pub fn clear_failure(state: &StateFolder, folder: &Path) {
    if let Ok(Some(dir)) = state.found_child(FOLDER) {
        drop_failure(&dir, folder);
    }
}

// ── The copy of the program ─────────────────────────────────────────────────

/// Whether the file holds `bytes`, is for its owner alone and can run.
fn same_program(target: &write::WriteTarget, bytes: &[u8]) -> bool {
    let holds = matches!(
        write::read_capped(target, MAX_PROGRAM_BYTES),
        Ok(Some(CappedRead::Bytes { bytes: found, private: true })) if found == bytes
    );
    #[cfg(unix)]
    let runs = {
        use std::os::unix::fs::PermissionsExt as _;
        fs::symlink_metadata(&target.path)
            .is_ok_and(|meta| meta.permissions().mode() & 0o700 == 0o700)
    };
    #[cfg(not(unix))]
    let runs = true;
    holds && runs
}

/// Put the program `bytes` at the name `name` of `bin`, and check what is there after.
fn put_program(bin: &Dir, name: &str, bytes: &[u8]) -> Result<(), AutostartError> {
    let target = bin.file(name);
    if same_program(&target, bytes) {
        return Ok(());
    }
    write::replace_program(&target, bytes).map_err(|_| {
        AutostartError::Program("the copy of the program can not be written".to_owned())
    })?;
    if same_program(&target, bytes) {
        Ok(())
    } else {
        Err(AutostartError::Program(
            "the copy of the program is not the same as the program".to_owned(),
        ))
    }
}

/// Remove each copy but `keep`. The result holds each copy that stays.
fn remove_programs(bin: &Dir, keep: Option<&str>) -> Result<Vec<PathBuf>, AutostartError> {
    let mut left = Vec::new();
    for name in bin.names(MAX_PROGRAMS)? {
        if !name.starts_with(PROGRAM_PREFIX) || Some(name.as_str()) == keep {
            continue;
        }
        let target = bin.file(&name);
        let gone = (0..REMOVE_TRIES).any(|attempt| {
            if attempt > 0 {
                thread::sleep(REMOVE_PAUSE);
            }
            write::remove_proven(&target, |_| Ok(true)).is_ok()
        });
        if !gone {
            left.push(bin.path().join(name));
        }
    }
    Ok(left)
}

// ── On and off ──────────────────────────────────────────────────────────────

fn canonical_root(state: &StateFolder) -> Result<PathBuf, AutostartError> {
    let root = fs::canonicalize(state.root_path())
        .map_err(|e| AutostartError::Program(safe_inline(io_cause(&e))))?;
    Ok(plain_path(&root))
}

/// The run of the program of the entry that keeps `live` now.
fn run_of_the_program(live: &LiveFolder) -> Option<Owner> {
    let owner = live.owner_now().ok().flatten()?;
    (owner.starter == Starter::Autostart).then_some(owner)
}

/// Each folder of `list` that the program of the entry keeps now, with that run.
fn kept_by_the_program(state: &StateFolder, list: &[Listed]) -> Vec<(LiveFolder, Owner)> {
    list.iter()
        .filter_map(|listed| {
            let live = state.recorded(Path::new(&listed.path)).ok()??;
            let owner = run_of_the_program(&live)?;
            Some((live, owner))
        })
        .collect()
}

/// Ask the folders that the program of the entry holds now to stop, so that their pages
/// say so before a new program replaces it. The wait is bounded.
fn stop_old(state: &StateFolder, folders: &[Listed]) {
    let mut asked = kept_by_the_program(state, folders);
    asked.retain(|(live, owner)| live.ask_to_stop(owner).is_ok());
    let end = Instant::now() + OLD_STOP;
    while Instant::now() < end
        && asked
            .iter()
            .any(|(live, owner)| live.owner_now().is_ok_and(|now| now == Some(*owner)))
    {
        thread::sleep(STEP);
    }
}

/// What [`turn_on`] did.
#[derive(Debug)]
pub struct TurnedOn {
    /// The mark of the folder in the list.
    pub added: u64,
    /// The copy that the entry names.
    pub program: PathBuf,
}

/// Put the list and the entry of an earlier version back after a refused start, and load
/// the entry again; `true`: it is loaded. `before`: the list as it was. `earlier`: the text
/// of that entry. Each folder gets a new mark, so that an old program that still runs
/// starts again the folders that were stopped for the new one.
fn put_back(
    system: &System<'_>,
    dir: &Dir,
    before: &[Listed],
    earlier: Option<Vec<u8>>,
    record: &write::WriteTarget,
) -> Result<bool, AutostartError> {
    let now = now_millis();
    let marked: Vec<Listed> = before
        .iter()
        .map(|listed| Listed {
            path: listed.path.clone(),
            added: now.max(listed.added.saturating_add(1)),
        })
        .collect();
    write_list(dir, &marked)?;
    let Some(earlier) = earlier else {
        // The copy of a task must not say that a task, which was perhaps not made, is
        // current.
        if system.entry_file().is_none() {
            let _ = system.put_entry_bytes(&[], record);
        }
        return Ok(false);
    };
    Ok(system
        .put_entry_bytes(&earlier, record)
        .and_then(|()| system.load(true, &record.path))
        .is_ok())
}

/// Turn the start by itself on for the folder at the canonical path `folder`: put the
/// copy of `program`, the bytes of mds `version`, in the state folder, the folder in the
/// list and the entry in the system, and start the program of the entry. When the system
/// refuses the start, the list goes back to what it was, and the entry of an earlier
/// version is put back and loaded again. With an empty list, the entry and the copy go.
///
/// # Errors
///
/// [`AutostartError`], [`AutostartError::Refused`] for a refused start; the entry of
/// another state folder is left as it is, and nothing is registered where another user can
/// change a folder above the copy.
pub fn turn_on(
    system: &System<'_>,
    state: &StateFolder,
    folder: &Path,
    program: &[u8],
    version: &str,
) -> Result<TurnedOn, AutostartError> {
    system.possible()?;
    let root = canonical_root(state)?;
    // On Windows the folders are in the folder of the account, whose rights the system
    // sets.
    #[cfg(unix)]
    above::closed_to_others(&root)?;
    let path = as_text(folder)?.to_owned();
    let change = hold_list(state)?;
    let before = read_list(&change.dir)?;
    let name = program_name(version);
    let copy = copy_at(&root, version);
    let named = named_for(&root, &copy, version)?;
    let copy_of = |version: &str| copy_at(&root, version);
    let entry = system.entry_of(&named)?;
    let record = change.dir.file(TASK);
    let found = system.standing_entry(&named, copy_of, &record)?;
    if found == Found::Foreign {
        let what = system.entry_file().map_or_else(
            || format!("the task {}", safe_inline(system.task_name())),
            |file| safe_path(&file),
        );
        return Err(AutostartError::Foreign(what));
    }
    // Looked at before any change: a refused start can leave these folders stopped.
    let kept = kept_by_the_program(state, &before);
    // A new task would start a second program beside the one that runs. On the other
    // systems the start replaces the program.
    if system.os == Os::Windows && found == Found::Nothing && !kept.is_empty() {
        return Err(AutostartError::TaskGone);
    }

    let bin = state.child(BIN)?;
    put_program(&bin, &name, program)?;
    let added = now_millis();
    let mut list = before.clone();
    list.retain(|listed| listed.path != path);
    list.push(Listed {
        path: path.clone(),
        added,
    });
    write_list(&change.dir, &list)?;
    drop_failure(&change.dir, folder);

    let changed = found != Found::Ours { current: true };
    // The entry of an earlier version, which goes back when the new one is refused.
    let replaces = found == Found::Ours { current: false };
    let earlier = replaces.then(|| system.entry_bytes(&record)).flatten();
    if replaces {
        stop_old(state, &before);
    }
    let written = if changed {
        system.put_entry(&entry, &record)
    } else {
        Ok(())
    };
    if let Err(error) = written.and_then(|()| system.load(changed, &record.path)) {
        let restored = if before.is_empty() {
            write_list(&change.dir, &before)?;
            // The failure of the start is what the person gets.
            let _ = remove_entry(system, &named, copy_of, &record);
            // An entry that stays keeps its copy: the next `mds stop` removes both.
            if entry_went(system, &record) {
                let _ = remove_programs(&bin, None);
            }
            false
        } else if replaces {
            // Its copy is still there: only a start that is good removes copies.
            put_back(system, &change.dir, &before, earlier, &record)?
        } else {
            write_list(&change.dir, &before)?;
            false
        };
        let after = if restored {
            After::Restored
        } else {
            let stopped = kept
                .iter()
                .filter(|(live, _)| run_of_the_program(live).is_none());
            After::Stopped(stopped.map(|(live, _)| live.path().to_owned()).collect())
        };
        return Err(AutostartError::Refused {
            error: Box::new(error),
            after,
        });
    }
    // One that stays is removed at the next start.
    let _ = remove_programs(&bin, Some(&name));
    Ok(TurnedOn {
        added,
        program: copy,
    })
}

/// Take the entry of this state folder away. Another entry stays.
fn remove_entry(
    system: &System<'_>,
    named: &Named<'_>,
    copy_of: impl Fn(&str) -> PathBuf,
    record: &write::WriteTarget,
) -> Result<Found, AutostartError> {
    // Windows has no file of the entry: with no private copy of a task, none was made,
    // and the system is not asked.
    if system.entry_file().is_none()
        && matches!(write::read_capped(record, MAX_LIST_BYTES), Ok(None))
    {
        return Ok(Found::Nothing);
    }
    let found = system
        .standing_entry(named, copy_of, record)
        .map_err(entry_stays)?;
    if let Found::Ours { .. } = found {
        system.take_out(record)?;
    }
    let _ = write::remove_proven(record, |_| Ok(true));
    Ok(found)
}

/// Whether the file of the entry, or the private copy of the task, is not there now.
fn entry_went(system: &System<'_>, record: &write::WriteTarget) -> bool {
    let entry = system.entry_file().unwrap_or_else(|| record.path.clone());
    fs::symlink_metadata(entry).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// What [`tear_down`] did.
#[derive(Debug)]
pub struct TornDown {
    /// What stood at the place of the entry.
    pub entry: Found,
    /// The copies of the program that stay for the next start.
    pub left: Vec<PathBuf>,
}

/// With no folder in the list, take the entry and the copy of the program away. With a
/// folder in the list, or when nothing was ever turned on, nothing is done.
///
/// # Errors
///
/// [`AutostartError`].
pub fn tear_down(
    system: &System<'_>,
    state: &StateFolder,
    version: &str,
) -> Result<TornDown, AutostartError> {
    let nothing = TornDown {
        entry: Found::Nothing,
        left: Vec::new(),
    };
    if state.found_child(FOLDER)?.is_none() {
        return Ok(nothing);
    }
    let change = hold_list(state)?;
    if !read_list(&change.dir)?.is_empty() {
        return Ok(nothing);
    }
    let root = canonical_root(state)?;
    let copy = copy_at(&root, version);
    let named = named_for(&root, &copy, version)?;
    let copy_of = |version: &str| copy_at(&root, version);
    let entry = remove_entry(system, &named, copy_of, &change.dir.file(TASK))?;
    let left = match state.found_child(BIN)? {
        Some(bin) => remove_programs(&bin, None)?,
        None => Vec::new(),
    };
    Ok(TornDown { entry, left })
}

/// For a folder that the program keeps and that is in the list: when the entry of mds
/// `version` stands with the text of now, switch it on again. A person can have switched it
/// off. `false`: the entry is gone or not current, so a turn on follows. The list is not
/// changed.
///
/// # Errors
///
/// [`AutostartError`] when the system can not be asked or refuses.
pub fn switch_on_again(
    system: &System<'_>,
    state: &StateFolder,
    version: &str,
) -> Result<bool, AutostartError> {
    system.possible()?;
    let root = canonical_root(state)?;
    let copy = copy_at(&root, version);
    let named = named_for(&root, &copy, version)?;
    let change = hold_list(state)?;
    let record = change.dir.file(TASK);
    let found = system.standing_entry(&named, |version| copy_at(&root, version), &record)?;
    if found != (Found::Ours { current: true }) {
        return Ok(false);
    }
    system.load(false, &record.path)?;
    Ok(true)
}

/// Whether the entry of this state folder stands: it is there, mds of any version wrote it,
/// and it is switched on as far as a read tells. It changes nothing. On macOS and Linux it
/// calls no program; on Windows it asks for the task one time.
///
/// # Errors
///
/// [`AutostartError`] when that can not be checked.
pub fn entry_stands(
    system: &System<'_>,
    state: &StateFolder,
    version: &str,
) -> Result<bool, AutostartError> {
    let Some(dir) = state.found_child(FOLDER)? else {
        return Ok(false);
    };
    let root = canonical_root(state)?;
    let copy = copy_at(&root, version);
    let named = named_for(&root, &copy, version)?;
    system.stands(&named, |version| copy_at(&root, version), &dir.file(TASK))
}

/// The state folder `root`, when `program` is a copy that it holds. The program of the
/// entry takes no other state folder.
///
/// # Errors
///
/// [`AutostartError::Program`] and [`AutostartError::State`].
pub fn state_of_copy(root: &Path, program: &Path) -> Result<StateFolder, AutostartError> {
    let other = || {
        AutostartError::Program(
            "this program is not the copy that the state folder holds".to_owned(),
        )
    };
    let root = fs::canonicalize(root).map_err(|_| other())?;
    let program = fs::canonicalize(program).map_err(|_| other())?;
    let ours = program.parent() == Some(root.join(BIN).as_path())
        && program.file_name().is_some_and(|name| {
            name.as_encoded_bytes()
                .starts_with(PROGRAM_PREFIX.as_bytes())
        });
    if !ours {
        return Err(other());
    }
    let state = StateFolder::opened_at(&root)?;
    state.found_child(BIN)?.ok_or_else(other)?;
    Ok(state)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_verbatim_prefix_of_windows_goes() {
        for (given, plain) in [
            (r"\\?\C:\Users\a", r"C:\Users\a"),
            (r"\\?\UNC\host\share", r"\\host\share"),
            ("/home/a", "/home/a"),
        ] {
            assert_eq!(plain_path(Path::new(given)), Path::new(plain));
        }
    }
}
