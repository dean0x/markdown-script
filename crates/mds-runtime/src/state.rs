//! The state folder of the user, and in it the private subfolder of each live folder.
//!
//! The state folder is `<base>/mds`, and all that this module makes is below
//! `<base>/mds/live`. On Windows the response cache of the command line is in
//! `<base>/mds` too; its names are `key`, digests of 64 characters and temporary files,
//! so the two never share a file or a folder.
//!
//! No error and no `Debug` shows a path or the content of a file.

use std::ffi::OsString;
use std::fmt;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::base::absolute_base;
use crate::text::{io_cause, safe_inline};
use crate::write::{
    private_folder, read_capped, replace_private, CappedRead, DirIdentity, PrivateIo, WriteTarget,
};

/// The format of the record of a live folder.
const RECORD_VERSION: u32 = 1;
/// The largest record that is read.
const MAX_RECORD_BYTES: u64 = 64 * 1024;
/// The most folders on the way to a live folder, the folder itself included.
const MAX_DEPTH: usize = 512;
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

    fn child(&self, name: &str) -> Result<Self, StateError> {
        Self::make(&self.file(name), self.path.join(name))
    }

    /// The entry `name` of this folder, written only while the folder is the one that
    /// was checked.
    pub(crate) fn file(&self, name: &str) -> WriteTarget {
        WriteTarget::new(self.path.join(name), PathBuf::from("state")).below_checked_anchor(
            &self.path,
            0,
            self.identity,
        )
    }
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
        let path = user_base(var)?.join("mds");
        let target = WriteTarget::new(path.clone(), PathBuf::from("state"));
        let root = Dir::make(&target, path)?;
        let live = root.child("live")?;
        Ok(Self { root, live })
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
        if meets(&state_chain, &chain) {
            return Err(StateError::Overlap);
        }
        let state = self.live.child(&folder_name(&path))?;
        write_record(&state, &chain)?;
        Ok(LiveFolder { path })
    }
}

/// A live folder and its private subfolder of the state folder.
pub struct LiveFolder {
    path: PathBuf,
}

impl fmt::Debug for LiveFolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveFolder").finish_non_exhaustive()
    }
}

impl LiveFolder {
    /// The canonical path of the folder.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// What the subfolder of a live folder says about it.
#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    /// [`DirIdentity::record_text`] of the live folder.
    identity: String,
    /// The same of each folder around it, the nearest first.
    parents: Vec<String>,
}

fn read_record(state: &Dir) -> Option<Record> {
    let bytes = read_private(&state.file("record.json"), MAX_RECORD_BYTES)?;
    serde_json::from_slice::<Record>(&bytes)
        .ok()
        .filter(|record| record.version == RECORD_VERSION)
}

/// Write the record of the folder whose identity and parents `chain` holds, unless it is
/// there already.
fn write_record(state: &Dir, chain: &[String]) -> Result<(), StateError> {
    let (identity, parents) = chain
        .split_first()
        .ok_or_else(|| StateError::Folder("cannot identify the folder".to_owned()))?;
    let record = Record {
        version: RECORD_VERSION,
        identity: identity.clone(),
        parents: parents.to_vec(),
    };
    if read_record(state).as_ref() == Some(&record) {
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
    match read_capped(target, cap) {
        Ok(Some(CappedRead::Bytes {
            bytes,
            private: true,
        })) => Some(bytes),
        _ => None,
    }
}

/// The canonical form of the folder `path`, and the identity of it and of each folder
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
        chain.push(identity);
    }
    Ok((path, chain))
}

/// The two folders of the chains are equal, or one is inside the other.
fn meets(a: &[String], b: &[String]) -> bool {
    a.first().is_some_and(|folder| b.contains(folder))
        || b.first().is_some_and(|folder| a.contains(folder))
}

/// The name of the subfolder of the folder at the canonical path `path`.
fn folder_name(path: &Path) -> String {
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    context.update(NAME_DOMAIN);
    context.update(path.as_os_str().as_encoded_bytes());
    let mut name = String::new();
    for byte in context.finish().as_ref() {
        // A write to a String does not fail.
        let _ = write!(name, "{byte:02x}");
    }
    name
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
