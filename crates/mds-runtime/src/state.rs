//! The state folder of the user, and in it the private subfolder of each live folder.
//!
//! The state folder is `<base>/mds`, and all that this module makes is below
//! `<base>/mds/live`. On Windows the response cache of the command line is in
//! `<base>/mds` too; its names are `key`, digests of 64 characters and temporary files,
//! so the two never share a file or a folder.
//!
//! One owner for each folder: a lock in its subfolder, and no lock for a folder inside,
//! around or equal to one that is held. The check and the lock are under one short lock
//! for all starts. The owner is in a second file, because nobody can read a locked file
//! on Windows.
//!
//! No error and no `Debug` shows a path or the content of a file.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::base::absolute_base;
use crate::text::{io_cause, safe_inline};
use crate::write::{
    private_folder, read_capped, remove_proven, replace_private, try_lock_private, CappedRead,
    DirIdentity, Locked, PrivateIo, TryLock, WriteTarget,
};

/// The format of the record of a live folder.
const RECORD_VERSION: u32 = 1;
/// The largest record that is read.
const MAX_RECORD_BYTES: u64 = 64 * 1024;
/// The most folders on the way to a live folder, the folder itself included.
const MAX_DEPTH: usize = 512;
/// The format of the owner file.
const OWNER_VERSION: u32 = 1;
/// The largest owner file that is read.
const MAX_OWNER_BYTES: u64 = 1024;
/// The private file of a request to stop.
const STOP_FILE: &str = "stop.json";
/// Its format.
const STOP_VERSION: u32 = 1;
/// The largest request that is read.
const MAX_STOP_BYTES: u64 = 1024;
/// The most subfolders of live folders that a start reads.
const MAX_FOLDERS: usize = 4096;
/// The tries for a short lock, and the pause between two: 5 seconds in all.
const LOCK_TRIES: u32 = 200;
const LOCK_PAUSE: Duration = Duration::from_millis(25);
/// Keeps the hash of a folder name apart from each other hash.
const NAME_DOMAIN: &[u8] = b"mds-live-folder-1\0";

/// Why the state folder, or the subfolder of a live folder, can not be used.
#[derive(Debug)]
pub enum StateError {
    /// The variable `name` gives no base folder.
    Base {
        name: &'static str,
        why: &'static str,
    },
    /// The state folder or a file in it. The text is the cause, with no path.
    State(String),
    /// The live folder. The text is the cause, with no path.
    Folder(String),
    /// The live folder is inside, around or equal to the state folder.
    Overlap,
    /// A folder that meets this one is held.
    Held {
        relation: Relation,
        /// `None`: the owner is not known. The folder is held all the same.
        owner: Option<Owner>,
    },
    /// A short lock of the state folder was not free in time.
    Busy,
    /// The state folder holds more subfolders than a start reads.
    Full,
}

/// How a held folder stands to the folder of a refused start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    /// The held folder is the folder itself.
    Same,
    /// The folder is inside the held folder.
    Inside,
    /// The held folder is inside the folder.
    Around,
    /// The held folder has no record that can be read, so the two may meet.
    Unknown,
}

/// What started the run that holds a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Starter {
    /// A command in a window.
    Window,
    /// The entry that starts by itself after a restart of the computer.
    Autostart,
}

/// The run that holds a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Owner {
    pub starter: Starter,
    /// The process ID.
    pub pid: u32,
    /// When it took the lock, in seconds since 1970.
    pub started: u64,
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Base { name, why } => {
                write!(f, "the state folder is unavailable: {name} {why}")
            }
            Self::State(cause) => write!(f, "the state folder: {cause}"),
            Self::Folder(cause) => write!(f, "the live folder: {cause}"),
            Self::Overlap => f.write_str(
                "the live folder must not be inside, around or equal to the state folder",
            ),
            Self::Held { relation, owner } => {
                let which = match relation {
                    Relation::Same => "this folder",
                    Relation::Inside => "a folder around this folder",
                    Relation::Around => "a folder inside this folder",
                    Relation::Unknown => "a folder that cannot be checked",
                };
                write!(f, "{which} is in use")?;
                match owner {
                    Some(Owner { starter, pid, .. }) => {
                        let by = match starter {
                            Starter::Window => "a window",
                            Starter::Autostart => "the autostart",
                        };
                        write!(f, " by {by} (process {pid})")
                    }
                    None => f.write_str("; the owner is not known"),
                }
            }
            Self::Busy => f.write_str("another command holds the state folder too long"),
            Self::Full => write!(f, "the state folder holds more than {MAX_FOLDERS} folders"),
        }
    }
}

impl std::error::Error for StateError {}

/// The per-user base folder of the state folder. `var` gives the environment: `HOME` on
/// macOS, `XDG_STATE_HOME` or else `HOME` on Linux, `LOCALAPPDATA` on Windows.
///
/// # Errors
///
/// [`StateError::Base`] when the variable that counts is unset, empty, relative or holds
/// a forbidden character.
pub fn user_base(mut var: impl FnMut(&str) -> Option<OsString>) -> Result<PathBuf, StateError> {
    let named = |name: &'static str, value: Option<OsString>| {
        absolute_base(name, value).map_err(|why| StateError::Base { name, why })
    };
    #[cfg(windows)]
    {
        named("LOCALAPPDATA", var("LOCALAPPDATA"))
    }
    #[cfg(target_os = "macos")]
    {
        named("HOME", var("HOME")).map(|home| home.join("Library/Application Support"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        match var("XDG_STATE_HOME").filter(|value| !value.is_empty()) {
            Some(value) => named("XDG_STATE_HOME", Some(value)),
            None => named("HOME", var("HOME")).map(|home| home.join(".local/state")),
        }
    }
}

/// A folder of the state folder, checked to be private, with its identity.
#[derive(Clone)]
pub(crate) struct Dir {
    path: PathBuf,
    identity: DirIdentity,
}

impl Dir {
    /// The folder `target`, at `path`: made when it is missing, and for its owner alone.
    fn make(target: &WriteTarget, path: PathBuf) -> Result<Self, StateError> {
        let identity = private_folder(target, true)
            .map_err(|failure| state_failure(&failure))?
            .ok_or_else(|| StateError::State("a folder was not made".to_owned()))?;
        Ok(Self { path, identity })
    }

    pub(crate) fn child(&self, name: &str) -> Result<Self, StateError> {
        Self::make(&self.file(name), self.path.join(name))
    }

    /// The folder `name` of this folder, when it is there and for its owner alone.
    /// Nothing is made.
    pub(crate) fn found_child(&self, name: &str) -> Result<Option<Self>, StateError> {
        Self::found(&self.file(name), self.path.join(name))
    }

    /// The folder `target`, at `path`, when it is there and for its owner alone. Nothing
    /// is made.
    fn found(target: &WriteTarget, path: PathBuf) -> Result<Option<Self>, StateError> {
        let identity = private_folder(target, false).map_err(|failure| state_failure(&failure))?;
        Ok(identity.map(|identity| Self { path, identity }))
    }

    /// The names of the entries of this folder that are text, at most `most` of them.
    pub(crate) fn names(&self, most: usize) -> Result<Vec<String>, StateError> {
        let failed = |e: std::io::Error| StateError::State(safe_inline(io_cause(&e)));
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.path).map_err(failed)?.take(most) {
            if let Ok(name) = entry.map_err(failed)?.file_name().into_string() {
                names.push(name);
            }
        }
        Ok(names)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The entry `below` this folder, used only while the folder is the one that was
    /// checked, and through no symlink below it.
    pub(crate) fn file(&self, below: impl AsRef<Path>) -> WriteTarget {
        WriteTarget::below(&self.path, Path::new("state"), below.as_ref()).below_checked_anchor(
            &self.path,
            0,
            self.identity,
        )
    }
}

/// The path of the state folder below [`user_base`].
pub(crate) fn root_below(var: impl FnMut(&str) -> Option<OsString>) -> Result<PathBuf, StateError> {
    Ok(user_base(var)?.join("mds"))
}

/// The state folder at `path`, when it is there and for its owner alone. Nothing is made.
pub(crate) fn root_at(path: &Path) -> Result<Option<Dir>, StateError> {
    let target = WriteTarget::new(path.to_owned(), PathBuf::from("state"));
    Dir::found(&target, path.to_owned())
}

/// The state folder of one user.
pub struct StateFolder {
    root: Dir,
    live: Dir,
}

impl fmt::Debug for StateFolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateFolder").finish_non_exhaustive()
    }
}

impl StateFolder {
    /// The state folder below [`user_base`], made when it is missing.
    ///
    /// # Errors
    ///
    /// [`StateError::Base`], and [`StateError::State`] when the folder can not be made
    /// or is not for its owner alone.
    pub fn open(var: impl FnMut(&str) -> Option<OsString>) -> Result<Self, StateError> {
        let path = root_below(var)?;
        let target = WriteTarget::new(path.clone(), PathBuf::from("state"));
        let root = Dir::make(&target, path)?;
        let live = root.child("live")?;
        Ok(Self { root, live })
    }

    /// The state folder below [`user_base`] as it is, for a reader: nothing is made.
    /// `None`: no program made one.
    ///
    /// # Errors
    ///
    /// As [`StateFolder::open`].
    pub fn look(var: impl FnMut(&str) -> Option<OsString>) -> Result<Option<Self>, StateError> {
        Self::look_at(root_below(var)?)
    }

    /// [`StateFolder::look`] for the state folder at `path`.
    pub(crate) fn look_at(path: PathBuf) -> Result<Option<Self>, StateError> {
        let target = WriteTarget::new(path.clone(), PathBuf::from("state"));
        let Some(root) = Dir::found(&target, path)? else {
            return Ok(None);
        };
        let live = Dir::found(&root.file("live"), root.path.join("live"))?;
        Ok(live.map(|live| Self { root, live }))
    }

    /// The state folder at `root`, which is there: the program that starts by itself is
    /// given it, because the system can start it with another environment.
    ///
    /// # Errors
    ///
    /// [`StateError::State`], also when there is no state folder at `root`.
    pub(crate) fn opened_at(root: &Path) -> Result<Self, StateError> {
        let target = WriteTarget::new(root.to_owned(), PathBuf::from("state"));
        let root = Dir::found(&target, root.to_owned())?.ok_or_else(missing)?;
        let live = root.child("live")?;
        Ok(Self { root, live })
    }

    pub(crate) fn root_path(&self) -> &Path {
        self.root.path()
    }

    /// The private folder `name` of the state folder, made when it is missing.
    pub(crate) fn child(&self, name: &str) -> Result<Dir, StateError> {
        self.root.child(name)
    }

    /// The private folder `name` of the state folder when it is there.
    pub(crate) fn found_child(&self, name: &str) -> Result<Option<Dir>, StateError> {
        Dir::found(&self.root.file(name), self.root.path.join(name))
    }

    /// The live folder at `folder` that a start recorded here; a link to it is the folder.
    /// `None`: no folder is there, or no start recorded it. Nothing is made.
    ///
    /// # Errors
    ///
    /// [`StateError::State`].
    pub fn recorded(&self, folder: &Path) -> Result<Option<LiveFolder>, StateError> {
        let Ok(path) = fs::canonicalize(folder) else {
            return Ok(None);
        };
        let name = folder_name(&path);
        let Some(state) = Dir::found(&self.live.file(&name), self.live.path.join(&name))? else {
            return Ok(None);
        };
        Ok(
            read_record(&state.file("record.json")).map(|record| LiveFolder {
                path,
                identity: identity_of(&record.identity).to_owned(),
                state,
                all: self.live.clone(),
                yes_reads: AtomicU64::new(0),
                secret_reads: AtomicU64::new(0),
            }),
        )
    }

    /// What a claim of `folder` would say about other runs. Nothing is made, so a command
    /// can ask before it asks a person.
    ///
    /// # Errors
    ///
    /// [`StateError::Held`] when this folder, a folder inside it or a folder around it has
    /// an owner; [`StateError::Busy`], [`StateError::Full`], [`StateError::Folder`] and
    /// [`StateError::State`].
    pub fn held_against(&self, folder: &Path) -> Result<(), StateError> {
        let (path, chain) = chain(folder)?;
        // With no lock of the starts no program ever held a folder.
        let Some(_starts) = waited_lock(&self.live.file("starts"), false)? else {
            return Ok(());
        };
        let name = folder_name(&path);
        if let Some(own) = Dir::found(&self.live.file(&name), self.live.path.join(&name))? {
            if matches!(try_lock(&own.file("lock"), false)?, TryLock::Held) {
                return Err(StateError::Held {
                    relation: Relation::Same,
                    owner: read_owner(&own.file("owner.json")),
                });
            }
        }
        refuse_a_held_folder_that_meets(&self.live, OsStr::new(&name), &chain)
    }

    /// Each live folder that a start recorded here, in the order of the paths, at most
    /// [`MAX_FOLDERS`] of them. A folder whose record can not be used is in
    /// [`Known::damaged`], and does not stop the others. Nothing is made.
    ///
    /// # Errors
    ///
    /// [`StateError::State`].
    pub fn known(&self) -> Result<Known, StateError> {
        let failed = |e: std::io::Error| StateError::State(safe_inline(io_cause(&e)));
        let mut names = Vec::new();
        let mut more = false;
        // One entry more than the folders: the file of the starts lock.
        for (index, entry) in fs::read_dir(&self.live.path).map_err(failed)?.enumerate() {
            if index > MAX_FOLDERS {
                more = true;
                break;
            }
            let entry = entry.map_err(failed)?;
            if entry.file_type().map_err(failed)?.is_dir() {
                names.push(entry.file_name());
            }
        }
        names.sort();
        let mut folders = Vec::new();
        let mut damaged = Vec::new();
        for name in names {
            match self.known_folder(&name) {
                Some(folder) => {
                    let gone = folder.identity_now().as_deref() != Some(folder.identity());
                    folders.push(KnownFolder { folder, gone });
                }
                None => damaged.push(self.live.path.join(name)),
            }
        }
        folders.sort_by(|a, b| a.folder.path.cmp(&b.folder.path));
        Ok(Known {
            folders,
            damaged,
            more,
        })
    }

    /// The folder of the subfolder `name`, when its record can be read and names the path
    /// that the subfolder is named after.
    fn known_folder(&self, name: &OsStr) -> Option<LiveFolder> {
        let name = name.to_str()?;
        let state = Dir::found(&self.live.file(name), self.live.path.join(name)).ok()??;
        let record = read_record(&state.file("record.json"))?;
        let path = PathBuf::from(record.path?);
        (folder_name(&path) == name).then(|| LiveFolder {
            path,
            identity: identity_of(&record.identity).to_owned(),
            state,
            all: self.live.clone(),
            yes_reads: AtomicU64::new(0),
            secret_reads: AtomicU64::new(0),
        })
    }

    /// The live folder `folder` with its subfolder here, whose record says which folder
    /// it is.
    ///
    /// # Errors
    ///
    /// [`StateError::Folder`] when `folder` is no folder that can be read,
    /// [`StateError::Overlap`] when it meets the state folder, and [`StateError::State`].
    pub fn live(&self, folder: &Path) -> Result<LiveFolder, StateError> {
        let (path, chain) = chain(folder)?;
        let (_, state_chain) = self::chain(&self.root.path)?;
        if relation(&state_chain, &chain).is_some() {
            return Err(StateError::Overlap);
        }
        let state = self.live.child(&folder_name(&path))?;
        write_record(&state, &path, &chain)?;
        let mark = chain.first().ok_or_else(unidentified)?;
        let identity = identity_of(mark).to_owned();
        Ok(LiveFolder {
            path,
            identity,
            state,
            all: self.live.clone(),
            yes_reads: AtomicU64::new(0),
            secret_reads: AtomicU64::new(0),
        })
    }
}

/// The live folders that a state folder knows.
#[derive(Debug)]
pub struct Known {
    /// In the order of their paths.
    pub folders: Vec<KnownFolder>,
    /// The subfolders of the state folder whose record can not be used.
    pub damaged: Vec<PathBuf>,
    /// There are more subfolders than were looked at.
    pub more: bool,
}

/// One folder of [`Known`].
#[derive(Debug)]
pub struct KnownFolder {
    pub folder: LiveFolder,
    /// Nothing is at its path now, or another folder is.
    pub gone: bool,
}

/// A live folder and its private subfolder of the state folder.
pub struct LiveFolder {
    path: PathBuf,
    /// The identity of the folder when it was opened here.
    identity: String,
    state: Dir,
    /// The folder that holds each subfolder.
    all: Dir,
    /// The reads of the yes file, which the tests count.
    yes_reads: AtomicU64,
    secret_reads: AtomicU64,
}

impl fmt::Debug for LiveFolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveFolder").finish_non_exhaustive()
    }
}

impl LiveFolder {
    /// The folder at the canonical path `path` that no start recorded, for a reader that
    /// writes nothing: it has no yes. Its records would be below `state`.
    pub(crate) fn unrecorded(path: PathBuf, state: &Path) -> Result<Self, StateError> {
        let identity = DirIdentity::of(&path).ok_or_else(unidentified)?;
        let record = identity.record_text().ok_or_else(unidentified)?;
        // No file below is read: the identity is not that of a folder of the state.
        let all = state.join("live");
        let below = all.join(folder_name(&path));
        Ok(Self {
            path,
            identity: record,
            state: Dir {
                path: below,
                identity,
            },
            all: Dir {
                path: all,
                identity,
            },
            yes_reads: AtomicU64::new(0),
            secret_reads: AtomicU64::new(0),
        })
    }

    /// The canonical path of the folder.
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn identity(&self) -> &str {
        &self.identity
    }

    /// The state folder that holds the state of this folder.
    pub(crate) fn state_root(&self) -> &Path {
        let all = self.all.path();
        all.parent().unwrap_or(all)
    }

    /// How often the yes of this folder was read from the disk.
    #[doc(hidden)]
    #[must_use]
    pub fn yes_reads(&self) -> u64 {
        self.yes_reads.load(Ordering::SeqCst)
    }

    /// How often the secrets were read from the disk for this folder.
    #[doc(hidden)]
    #[must_use]
    pub fn secret_reads(&self) -> u64 {
        self.secret_reads.load(Ordering::SeqCst)
    }

    pub(crate) fn count_secret_read(&self) {
        self.secret_reads.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn count_yes_read(&self) {
        self.yes_reads.fetch_add(1, Ordering::SeqCst);
    }

    /// The identity of what is at the path now; `None` when it is no folder.
    pub(crate) fn identity_now(&self) -> Option<String> {
        self.try_identity_now().ok().flatten()
    }

    /// [`LiveFolder::identity_now`], with the error of a system that can not say now.
    pub(crate) fn try_identity_now(&self) -> io::Result<Option<String>> {
        Ok(DirIdentity::identity_at(&self.path)?.and_then(|folder| folder.record_text()))
    }

    /// The name of the folder in places that other live folders share.
    pub(crate) fn id(&self) -> String {
        folder_name(&self.path)
    }

    /// The file `name` of the subfolder of this folder.
    pub(crate) fn state_file(&self, name: &str) -> WriteTarget {
        self.state.file(name)
    }

    /// The folder of the values of this folder, made when it is missing.
    pub(crate) fn values_folder(&self) -> Result<Dir, StateError> {
        self.state.child("values")
    }

    /// The folder of the notes about compiles, made when it is missing.
    pub(crate) fn notes_folder(&self) -> Result<Dir, StateError> {
        self.state.child("notes")
    }

    /// The folder of the records of the pages, made when it is missing.
    pub(crate) fn pages_folder(&self) -> Result<Dir, StateError> {
        self.state.child("pages")
    }

    /// The folder of the texts that pages keep for a later run, made when it is missing.
    pub(crate) fn texts_folder(&self) -> Result<Dir, StateError> {
        self.state.child("texts")
    }

    /// The folder of the records of changes, made when it is missing.
    pub(crate) fn history_folder(&self) -> Result<Dir, StateError> {
        self.state.child("history")
    }

    /// The folder of the records of changes when it is there; for a reader, so nothing is
    /// made.
    pub(crate) fn found_history_folder(&self) -> Result<Option<Dir>, StateError> {
        Dir::found(&self.state.file("history"), self.state.path.join("history"))
    }

    /// The folder of the kept edits, made when it is missing.
    pub(crate) fn edits_folder(&self) -> Result<Dir, StateError> {
        self.state.child("edits")
    }

    /// The folder of the kept edits when it is there; for a reader, so nothing is made.
    pub(crate) fn found_edits_folder(&self) -> Result<Option<Dir>, StateError> {
        Dir::found(&self.state.file("edits"), self.state.path.join("edits"))
    }

    /// The run that wrote the owner file of the folder last, held or not.
    pub(crate) fn recorded_owner(&self) -> Option<Owner> {
        read_owner(&self.state.file("owner.json"))
    }

    /// The run that holds the folder now; `None` when no program does. The lock of the
    /// folder is taken for the look alone, under the lock of the starts, so a look makes no
    /// start fail.
    ///
    /// # Errors
    ///
    /// [`StateError::Busy`] and [`StateError::State`], also for a held folder whose owner
    /// can not be read.
    pub fn owner_now(&self) -> Result<Option<Owner>, StateError> {
        // With no lock of the starts no program ever held a folder. The look does not make
        // the file: a start that makes it at the same moment could fail.
        let Some(_starts) = waited_lock(&self.all.file("starts"), false)? else {
            return Ok(None);
        };
        let own = try_lock(&self.state.file("lock"), false)?;
        let held = matches!(own, TryLock::Held);
        // Freed before the lock of the starts, which a start waits for.
        drop(own);
        if !held {
            return Ok(None);
        }
        let unknown = || StateError::State("the owner of the folder is not known".to_owned());
        self.recorded_owner().map(Some).ok_or_else(unknown)
    }

    /// Ask the run `owner` of this folder to stop. A run takes no other request.
    ///
    /// # Errors
    ///
    /// [`StateError::State`].
    pub fn ask_to_stop(&self, owner: &Owner) -> Result<(), StateError> {
        let request = StopFile {
            version: STOP_VERSION,
            pid: owner.pid,
            started: owner.started,
        };
        write_json(&self.state.file(STOP_FILE), &request, MAX_STOP_BYTES)
    }

    /// Whether a request to stop names the run `owner`. A cheap look: one small file.
    #[must_use]
    pub fn stop_asked(&self, owner: &Owner) -> bool {
        read_private(&self.state.file(STOP_FILE), MAX_STOP_BYTES)
            .and_then(|bytes| serde_json::from_slice::<StopFile>(&bytes).ok())
            .is_some_and(|request| {
                (request.version, request.pid, request.started)
                    == (STOP_VERSION, owner.pid, owner.started)
            })
    }

    /// Become the one owner of the folder, until the lock is dropped or the process
    /// ends.
    ///
    /// # Errors
    ///
    /// [`StateError::Held`] when this folder, a folder inside it or a folder around it
    /// has an owner; [`StateError::Busy`], [`StateError::Full`], [`StateError::Folder`]
    /// and [`StateError::State`].
    pub fn claim(&self, starter: Starter) -> Result<FolderLock, StateError> {
        // One start at a time: else two starts could each find the other's folder free.
        let _starts = wait_for_lock(&self.all.file("starts"))?;
        let (_, chain) = chain(&self.path)?;
        let own = match try_lock(&self.state.file("lock"), true)? {
            TryLock::Locked(file) => file,
            TryLock::Held => {
                return Err(StateError::Held {
                    relation: Relation::Same,
                    owner: read_owner(&self.state.file("owner.json")),
                })
            }
            TryLock::Missing => return Err(missing()),
        };
        let name = self.id();
        refuse_a_held_folder_that_meets(&self.all, OsStr::new(&name), &chain)?;
        write_record(&self.state, &self.path, &chain)?;
        let owner = OwnerFile {
            version: OWNER_VERSION,
            starter,
            pid: std::process::id(),
            started: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs()),
        };
        write_json(&self.state.file("owner.json"), &owner, MAX_OWNER_BYTES)?;
        let lock = FolderLock {
            stop: self.state.file(STOP_FILE),
            owner: Owner {
                starter,
                pid: owner.pid,
                started: owner.started,
            },
            _file: own,
        };
        lock.drop_stop_request();
        Ok(lock)
    }
}

/// Refuse when another subfolder is held and its folder meets the folder of `chain`.
fn refuse_a_held_folder_that_meets(
    all: &Dir,
    own: &OsStr,
    chain: &[String],
) -> Result<(), StateError> {
    for name in other_subfolders(all, own)? {
        let entry = |file: &str| all.file(Path::new(&name).join(file));
        // A lock that is free is taken here and freed at once.
        if !matches!(try_lock(&entry("lock"), false)?, TryLock::Held) {
            continue;
        }
        let relation = match read_record(&entry("record.json")) {
            None => Relation::Unknown,
            Some(record) => {
                let mut held = vec![record.identity];
                held.extend(record.parents);
                match relation(&held, chain) {
                    Some(relation) => relation,
                    None => continue,
                }
            }
        };
        return Err(StateError::Held {
            relation,
            owner: read_owner(&entry("owner.json")),
        });
    }
    Ok(())
}

/// The names of the subfolders of the other live folders, at most [`MAX_FOLDERS`].
fn other_subfolders(all: &Dir, own: &OsStr) -> Result<Vec<OsString>, StateError> {
    let failed = |e: std::io::Error| StateError::State(safe_inline(io_cause(&e)));
    let mut names = Vec::new();
    // One entry more than the folders: the file of the starts lock.
    for (index, entry) in fs::read_dir(&all.path).map_err(failed)?.enumerate() {
        if index > MAX_FOLDERS {
            return Err(StateError::Full);
        }
        let entry = entry.map_err(failed)?;
        let name = entry.file_name();
        if name.as_os_str() != own && entry.file_type().map_err(failed)?.is_dir() {
            names.push(name);
        }
    }
    Ok(names)
}

/// The one ownership of a live folder. A drop frees it.
pub struct FolderLock {
    owner: Owner,
    /// The request to stop, which goes with the run that it names.
    stop: WriteTarget,
    _file: Locked,
}

impl Drop for FolderLock {
    // The lock is still held here: the file field is dropped after this.
    fn drop(&mut self) {
        self.drop_stop_request();
    }
}

impl FolderLock {
    /// This run, as the owner file says it.
    #[must_use]
    pub fn owner(&self) -> Owner {
        self.owner
    }

    fn drop_stop_request(&self) {
        // One that stays names a run that is gone, and no run takes it.
        let _ = remove_proven(&self.stop, |_| Ok(true));
    }
}

impl fmt::Debug for FolderLock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FolderLock").finish_non_exhaustive()
    }
}

/// A request to stop.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StopFile {
    version: u32,
    pid: u32,
    started: u64,
}

/// The owner file of a subfolder.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerFile {
    version: u32,
    starter: Starter,
    pid: u32,
    started: u64,
}

fn read_owner(target: &WriteTarget) -> Option<Owner> {
    let bytes = read_private(target, MAX_OWNER_BYTES)?;
    let file = serde_json::from_slice::<OwnerFile>(&bytes)
        .ok()
        .filter(|file| file.version == OWNER_VERSION)?;
    Some(Owner {
        starter: file.starter,
        pid: file.pid,
        started: file.started,
    })
}

fn try_lock(target: &WriteTarget, create: bool) -> Result<TryLock, StateError> {
    try_lock_private(target, create).map_err(|failure| state_failure(&failure))
}

fn missing() -> StateError {
    StateError::State("a folder of the state is not there".to_owned())
}

/// The lock of the file `target`, waited for a fixed time.
pub(crate) fn wait_for_lock(target: &WriteTarget) -> Result<Locked, StateError> {
    waited_lock(target, true)?.ok_or_else(missing)
}

/// [`wait_for_lock`], which makes the file only when `create` is set. `None`: nothing is
/// there.
fn waited_lock(target: &WriteTarget, create: bool) -> Result<Option<Locked>, StateError> {
    for attempt in 0..LOCK_TRIES {
        if attempt > 0 {
            std::thread::sleep(LOCK_PAUSE);
        }
        match try_lock(target, create)? {
            TryLock::Locked(file) => return Ok(Some(file)),
            TryLock::Held => {}
            TryLock::Missing => return Ok(None),
        }
    }
    Err(StateError::Busy)
}

/// What the subfolder of a live folder says about it.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    /// The mark of the live folder ([`mark_of`]).
    identity: String,
    /// The same of each folder around it, the nearest first.
    parents: Vec<String>,
    /// The path of the live folder; `None` for a path that is not text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
}

fn read_record(target: &WriteTarget) -> Option<Record> {
    let bytes = read_private(target, MAX_RECORD_BYTES)?;
    serde_json::from_slice::<Record>(&bytes)
        .ok()
        .filter(|record| record.version == RECORD_VERSION)
}

/// Write the record of the folder at `path`, whose identity and parents `chain` holds,
/// unless it is there already.
fn write_record(state: &Dir, path: &Path, chain: &[String]) -> Result<(), StateError> {
    let (identity, parents) = chain.split_first().ok_or_else(unidentified)?;
    let record = Record {
        version: RECORD_VERSION,
        identity: identity.clone(),
        parents: parents.to_vec(),
        path: path.to_str().map(str::to_owned),
    };
    if read_record(&state.file("record.json")).as_ref() == Some(&record) {
        return Ok(());
    }
    write_json(&state.file("record.json"), &record, MAX_RECORD_BYTES)
}

/// Replace the private file `target` with `value` and sync it. A value that is too large
/// to be read again is not written.
pub(crate) fn write_json(
    target: &WriteTarget,
    value: &impl Serialize,
    cap: u64,
) -> Result<(), StateError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| StateError::State("cannot write a record".to_owned()))?;
    if bytes.len() as u64 > cap {
        return Err(StateError::State("a record is too large".to_owned()));
    }
    replace_private(target, &bytes).map_err(|failure| state_failure(&failure))
}

/// The bytes of a private file. `None` for each file that can not be trusted: not there,
/// a link, not a regular file, not for its owner alone, larger than `cap` or not
/// readable.
pub(crate) fn read_private(target: &WriteTarget, cap: u64) -> Option<Vec<u8>> {
    try_read_private(target, cap).ok().flatten()
}

/// [`read_private`], with the error of a system that can not read the file now: too many
/// open files, no right or an input error. A file that is not there, or that can not be
/// trusted, is `Ok(None)`.
pub(crate) fn try_read_private(target: &WriteTarget, cap: u64) -> io::Result<Option<Vec<u8>>> {
    match read_capped(target, cap) {
        Ok(Some(CappedRead::Bytes {
            bytes,
            private: true,
        })) => Ok(Some(bytes)),
        Err(PrivateIo::Io(e)) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(None),
    }
}

fn unidentified() -> StateError {
    StateError::Folder("cannot identify the folder".to_owned())
}

/// Refuse the live folder `folder` when it is inside, around or equal to the state folder
/// at `state`, which can be missing.
pub(crate) fn apart_from_state(folder: &Path, state: &Path) -> Result<(), StateError> {
    let (_, folder) = chain(folder)?;
    // A missing state folder would be made below the nearest folder that is there.
    let there = state
        .ancestors()
        .find(|above| above.is_dir())
        .ok_or_else(missing)?;
    let (_, above) = chain(there)?;
    match relation(&above, &folder) {
        None => Ok(()),
        Some(Relation::Inside) if there != state => Ok(()),
        Some(_) => Err(StateError::Overlap),
    }
}

/// The canonical form of the folder `path`, and the mark of it and of each folder
/// around it.
fn chain(path: &Path) -> Result<(PathBuf, Vec<String>), StateError> {
    let path = fs::canonicalize(path).map_err(|e| StateError::Folder(safe_inline(io_cause(&e))))?;
    let mut chain = Vec::new();
    for folder in path.ancestors() {
        if chain.len() >= MAX_DEPTH {
            return Err(StateError::Folder("the path is too deep".to_owned()));
        }
        let identity = DirIdentity::of(folder)
            .and_then(|identity| identity.record_text())
            .ok_or_else(|| {
                StateError::Folder("it is not a folder that can be identified".to_owned())
            })?;
        chain.push(mark_of(identity, folder));
    }
    Ok((path, chain))
}

/// How the folder of the chain `held` stands to the folder of the chain `new`, by the
/// mark of each folder and of each folder around it. `None`: they do not meet.
fn relation(held: &[String], new: &[String]) -> Option<Relation> {
    let (held_folder, new_folder) = (held.first()?, new.first()?);
    if held_folder == new_folder {
        Some(Relation::Same)
    } else if new.contains(held_folder) {
        Some(Relation::Inside)
    } else if held.contains(new_folder) {
        Some(Relation::Around)
    } else {
        None
    }
}

/// The mark of the folder at the canonical path `path` with the identity `identity`, by
/// which two folders are told to meet.
fn mark_of(identity: String, path: &Path) -> String {
    if cfg!(windows) {
        timed_mark(&identity, path)
    } else {
        identity
    }
}

/// The mark where the identity is only the time the folder was made, as on Windows:
/// folders made in one clock tick share it, so the path is a part of the mark.
fn timed_mark(identity: &str, path: &Path) -> String {
    format!("{identity}|{}", folder_name(path))
}

/// The identity in a mark.
fn identity_of(mark: &str) -> &str {
    mark.split_once('|').map_or(mark, |(identity, _)| identity)
}

/// The name of the subfolder of the folder at the canonical path `path`.
pub(crate) fn folder_name(path: &Path) -> String {
    mds::sha256_hex(&[NAME_DOMAIN, path.as_os_str().as_encoded_bytes()])
}

fn state_failure(failure: &PrivateIo) -> StateError {
    StateError::State(match failure {
        PrivateIo::Exists => "a file is already there".to_owned(),
        PrivateIo::AnchorMoved => "a folder changed".to_owned(),
        PrivateIo::Link => "an entry must not be a link".to_owned(),
        PrivateIo::NotAFile => "an entry is not a regular file".to_owned(),
        #[cfg(unix)]
        PrivateIo::FolderNotPrivate => {
            "a folder must belong to you and be closed to other users".to_owned()
        }
        PrivateIo::Io(e) | PrivateIo::NotSynced(e) => safe_inline(io_cause(e)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows gives a folder no number: folders made in one clock tick have one
    /// identity. So its marks alone must tell how two folders stand to each other.
    #[test]
    fn folders_made_at_one_time_meet_only_by_their_paths() {
        let chain = |path: &str| -> Vec<String> {
            Path::new(path)
                .ancestors()
                .map(|folder| timed_mark("7.000000000", folder))
                .collect()
        };
        let notes = chain("/a/notes");
        assert_eq!(relation(&chain("/a/state"), &notes), None);
        assert_eq!(relation(&notes, &notes), Some(Relation::Same));
        assert_eq!(
            relation(&notes, &chain("/a/notes/sub")),
            Some(Relation::Inside)
        );
        assert_eq!(
            relation(&chain("/a/notes/sub"), &notes),
            Some(Relation::Around)
        );
        // A folder that was made again at the same path is another folder.
        assert_ne!(timed_mark("8.000000000", Path::new("/a/notes")), notes[0]);
        assert_eq!(identity_of(&notes[0]), "7.000000000");
    }
}
