//! The secrets of a user: each has a name, one `https` origin and a value. All are in one
//! file, in a folder of its own in the state folder, for its owner alone. A value is a
//! [`SecretValue`] from the read on, and no message and no `Debug` holds one.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::path::PathBuf;

use mds::{AllowItem, Origin, PolicyError, Scheme, Secret, SecretValue, MAX_HEADER_VALUE_BYTES};
use serde::{Deserialize, Serialize};

use crate::state::{
    root_at, root_below, wait_for_lock, write_json, Dir, LiveFolder, StateError, StateFolder,
};
use crate::text::{io_cause, safe_inline};
use crate::write::{is_temporary_name, read_capped, remove_proven, CappedRead, PrivateIo};

/// The most secrets that one user can set.
pub const MAX_SECRETS: usize = 256;
/// The longest name of a secret.
const MAX_NAME_BYTES: usize = 128;
/// The file, and the lock that each change holds.
/// The folder of the secrets in the state folder. No other writer makes files in it.
const FOLDER: &str = "secrets";
const FILE: &str = "secrets.json";
const LOCK: &str = "secrets.lock";
/// The format of the file.
const VERSION: u32 = 1;
/// The largest file that is read: more than [`MAX_SECRETS`] of the longest secrets.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// The most names of the folder of the secrets that a change reads.
const MAX_NAMES: usize = 4096;

/// A secret as a list shows it: never its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    pub origin: Origin,
}

/// A secret that a request of a page needs and that is not set for its origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Needed {
    pub name: String,
    pub origin: Origin,
    /// The origin that the secret of this name is set for, when it is another one.
    pub set_for: Option<Origin>,
}

impl Needed {
    /// What a person has to do, in whole sentences; with both origins when the secret of
    /// this name is set for another one.
    #[must_use]
    pub fn why(&self) -> String {
        let name = safe_inline(&self.name);
        let is = match &self.set_for {
            None => format!("The secret `{name}` is not set."),
            Some(other) => format!(
                "The secret `{name}` is set for {}, and the page sends it to {}.",
                safe_inline(other),
                safe_inline(&self.origin)
            ),
        };
        format!("{is} A person must run `{}` in a terminal.", self.command())
    }

    /// [`Needed::why`] of each of `needed`.
    #[must_use]
    pub fn why_all(needed: &[Self]) -> String {
        let each: Vec<String> = needed.iter().map(Self::why).collect();
        each.join(" ")
    }

    /// The command that a person runs to set it.
    #[must_use]
    pub fn command(&self) -> String {
        let origin = self.origin.to_string();
        // Each shell reads these characters as they are; others, such as the brackets of
        // an address, need quotes.
        let plain = origin
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".:/-_".contains(c));
        let origin = if plain {
            origin
        } else {
            format!("\"{origin}\"")
        };
        format!(
            "mds secret set {} --for {}",
            safe_inline(&self.name),
            safe_inline(origin)
        )
    }
}

/// Why the secrets were not read or changed. No text holds a value.
#[derive(Debug)]
pub enum SecretError {
    State(StateError),
    /// The file can not be used, with the reason.
    Unusable(String),
    /// A secret of this name is set, for this origin.
    There(Origin),
    /// The secret of this name is not the one that the caller saw.
    Changed,
    /// No secret has this name.
    Unknown,
    Name,
    Origin,
    Value,
    TooLong,
    Full,
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::State(error) => error.fmt(f),
            Self::Unusable(why) => write!(
                f,
                "the file `{FOLDER}/{FILE}` in the state folder can not be used: {why}. Nothing is \
                 changed."
            ),
            Self::There(origin) => write!(
                f,
                "a secret of this name is set, for {}",
                safe_inline(origin)
            ),
            Self::Changed => {
                f.write_str("the secret of this name changed meanwhile. Nothing is changed.")
            }
            Self::Unknown => f.write_str("no secret has this name"),
            Self::Name => write!(
                f,
                "a secret name has letters, digits and `_`, does not start with a digit, and \
                 has at most {MAX_NAME_BYTES} characters"
            ),
            Self::Origin => {
                f.write_str("a secret goes only to an https origin, such as https://api.example")
            }
            Self::Value => {
                f.write_str("a secret value is one or more visible ASCII characters, with no space")
            }
            Self::TooLong => write!(
                f,
                "a secret value has at most {MAX_HEADER_VALUE_BYTES} characters"
            ),
            Self::Full => write!(f, "no more than {MAX_SECRETS} secrets can be set"),
        }
    }
}

impl std::error::Error for SecretError {}

impl From<StateError> for SecretError {
    fn from(error: StateError) -> Self {
        Self::State(error)
    }
}

/// One secret, as it was read.
#[derive(Clone)]
pub(crate) struct One {
    pub(crate) name: String,
    pub(crate) origin: Origin,
    pub(crate) value: SecretValue,
}

impl PartialEq for One {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.origin == other.origin
            && self.value.expose_for_send() == other.value.expose_for_send()
    }
}

/// Why the file gives no secrets.
enum Fault {
    /// The system can not read it now.
    Now(String),
    /// It is not one to use.
    Not(&'static str),
}

impl From<Fault> for SecretError {
    fn from(fault: Fault) -> Self {
        Self::Unusable(match fault {
            Fault::Now(cause) => format!("it can not be read ({cause})"),
            Fault::Not(why) => why.to_owned(),
        })
    }
}

/// The file as it is read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFile {
    version: u32,
    secrets: Vec<ReadOne>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadOne {
    name: String,
    origin: String,
    value: String,
}

/// The file as it is written.
#[derive(Serialize)]
struct WrittenFile<'a> {
    version: u32,
    secrets: Vec<WrittenOne<'a>>,
}

#[derive(Serialize)]
struct WrittenOne<'a> {
    name: &'a str,
    origin: String,
    value: &'a str,
}

/// The secrets of one state folder.
pub struct SecretStore {
    root: PathBuf,
}

impl SecretStore {
    #[must_use]
    pub fn of(state: &StateFolder) -> Self {
        Self {
            root: state.root_path().to_owned(),
        }
    }

    /// The secrets of the state folder of the user, when that folder is there. Nothing is
    /// made, and the state folder needs no folder of live pages in it.
    ///
    /// # Errors
    ///
    /// [`SecretError::State`].
    pub fn found(var: impl FnMut(&str) -> Option<OsString>) -> Result<Option<Self>, SecretError> {
        let root = root_below(var)?;
        Ok(root_at(&root)?.map(|_| Self { root }))
    }

    /// The secrets of the state folder that holds the state of `folder`.
    #[must_use]
    pub fn beside(folder: &LiveFolder) -> Self {
        Self {
            root: folder.state_root().to_owned(),
        }
    }

    /// Each secret, by its name, in the order of the names.
    ///
    /// # Errors
    ///
    /// [`SecretError::State`] and [`SecretError::Unusable`].
    pub fn list(&self) -> Result<Vec<Listed>, SecretError> {
        let Some(folder) = self.folder()? else {
            return Ok(Vec::new());
        };
        let mut listed: Vec<Listed> = read(&folder)?
            .into_iter()
            .map(|one| Listed {
                name: one.name,
                origin: one.origin,
            })
            .collect();
        listed.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(listed)
    }

    /// Set the secret `name` for `origin`. `replaces` is the origin of the secret of this
    /// name that the person saw and agreed to replace; `None` for a new name.
    ///
    /// # Errors
    ///
    /// [`SecretError`]. Then nothing is changed, with one exception: a [`SecretError::State`]
    /// can also come after the new file is in place, when the system can not sync it. Then
    /// a crash can bring back the old file.
    pub fn set_secret(
        &self,
        name: &str,
        origin: &Origin,
        value: SecretValue,
        replaces: Option<&Origin>,
    ) -> Result<(), SecretError> {
        usable(name, origin, &value)?;
        if value.expose_for_send().len() > MAX_HEADER_VALUE_BYTES {
            return Err(SecretError::TooLong);
        }
        let new = One {
            name: name.to_owned(),
            origin: origin.clone(),
            value,
        };
        self.change_secrets(true, |secrets| {
            let there = secrets.iter().position(|one| one.name == name);
            match (there.and_then(|at| secrets.get(at)), replaces) {
                (Some(one), None) => return Err(SecretError::There(one.origin.clone())),
                (Some(one), Some(seen)) if one.origin != *seen => return Err(SecretError::Changed),
                (None, Some(_)) => return Err(SecretError::Changed),
                _ => {}
            }
            match there {
                Some(at) => {
                    secrets.remove(at);
                }
                None if secrets.len() >= MAX_SECRETS => return Err(SecretError::Full),
                None => {}
            }
            secrets.push(new);
            Ok(())
        })
    }

    /// Remove the secret `name`.
    ///
    /// # Errors
    ///
    /// [`SecretError`]. Then nothing is changed, with one exception: a [`SecretError::State`]
    /// can also come after the new file is in place, when the system can not sync it. Then
    /// a crash can bring back the old file.
    pub fn remove_secret(&self, name: &str) -> Result<(), SecretError> {
        self.change_secrets(false, |secrets| {
            let before = secrets.len();
            secrets.retain(|one| one.name != name);
            if secrets.len() == before {
                return Err(SecretError::Unknown);
            }
            Ok(())
        })
    }

    /// The secrets of the names `names`, as they are now. A file that is not one to use
    /// gives none.
    ///
    /// # Errors
    ///
    /// The system can not read the file now.
    pub(crate) fn secrets_named(&self, names: &[&str]) -> io::Result<Vec<One>> {
        let failed = |cause: String| io::Error::other(cause);
        let Some(folder) = self.folder().map_err(|error| failed(error.to_string()))? else {
            return Ok(Vec::new());
        };
        match read(&folder) {
            Ok(secrets) => Ok(secrets
                .into_iter()
                .filter(|one| names.contains(&one.name.as_str()))
                .collect()),
            Err(Fault::Not(_)) => Ok(Vec::new()),
            Err(Fault::Now(cause)) => Err(failed(cause)),
        }
    }

    /// The folder of the secrets, when it is there. Nothing is made.
    fn folder(&self) -> Result<Option<Dir>, SecretError> {
        let Some(root) = root_at(&self.root)? else {
            return Ok(None);
        };
        Ok(root.found_child(FOLDER)?)
    }

    /// Read, change and write the file under its lock. No file that a write left behind
    /// keeps a value after it. With `make`, a missing folder of the secrets is made; else
    /// there is no secret to change.
    fn change_secrets(
        &self,
        make: bool,
        change: impl FnOnce(&mut Vec<One>) -> Result<(), SecretError>,
    ) -> Result<(), SecretError> {
        let Some(root) = root_at(&self.root)? else {
            return Err(SecretError::State(StateError::State(
                "it is not there".to_owned(),
            )));
        };
        let folder = if make {
            root.child(FOLDER)?
        } else {
            root.found_child(FOLDER)?.ok_or(SecretError::Unknown)?
        };
        let _lock = wait_for_lock(&folder.file(LOCK))?;
        sweep(&folder)?;
        let mut secrets = read(&folder)?;
        change(&mut secrets)?;
        let file = WrittenFile {
            version: VERSION,
            secrets: secrets
                .iter()
                .map(|one| WrittenOne {
                    name: &one.name,
                    origin: one.origin.to_string(),
                    value: one.value.expose_for_send(),
                })
                .collect(),
        };
        write_json(&folder.file(FILE), &file, MAX_FILE_BYTES)?;
        Ok(())
    }
}

/// Remove each temporary file that an ended write left in the folder of the secrets. Only
/// the writes of this file are there, and each holds the lock.
fn sweep(folder: &Dir) -> Result<(), SecretError> {
    for name in folder.names(MAX_NAMES)? {
        if is_temporary_name(OsStr::new(&name)) {
            let _ = remove_proven(&folder.file(&name), |_| Ok(true)).map_err(|_| {
                SecretError::Unusable(
                    "a file that an ended write left can not be removed".to_owned(),
                )
            })?;
        }
    }
    Ok(())
}

/// The secrets of the file. The error of the JSON reader goes into no message: it can
/// repeat a part of the text.
fn read(folder: &Dir) -> Result<Vec<One>, Fault> {
    const OTHER_FORM: &str = "it is not a secrets file of this version";
    let bytes = match read_capped(&folder.file(FILE), MAX_FILE_BYTES) {
        Ok(None) => return Ok(Vec::new()),
        Ok(Some(CappedRead::Bytes {
            bytes,
            private: true,
        })) => bytes,
        Ok(Some(CappedRead::Bytes { .. })) => {
            return Err(Fault::Not("it is not for its owner alone"))
        }
        Ok(Some(CappedRead::TooLarge)) => return Err(Fault::Not("it is too large")),
        Err(PrivateIo::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(PrivateIo::Io(e)) => return Err(Fault::Now(safe_inline(io_cause(&e)))),
        Err(_) => return Err(Fault::Not("it is not a regular file of this folder")),
    };
    let file: ReadFile = serde_json::from_slice(&bytes).map_err(|_| Fault::Not(OTHER_FORM))?;
    if file.version != VERSION || file.secrets.len() > MAX_SECRETS {
        return Err(Fault::Not(OTHER_FORM));
    }
    let mut secrets: Vec<One> = Vec::with_capacity(file.secrets.len());
    for read in file.secrets {
        let origin = https_origin(&read.origin).ok_or(Fault::Not(OTHER_FORM))?;
        let value = SecretValue::new(read.value).map_err(|_| Fault::Not(OTHER_FORM))?;
        usable(&read.name, &origin, &value).map_err(|_| Fault::Not(OTHER_FORM))?;
        if secrets.iter().any(|one| one.name == read.name) {
            return Err(Fault::Not(OTHER_FORM));
        }
        secrets.push(One {
            name: read.name,
            origin,
            value,
        });
    }
    Ok(secrets)
}

/// The core takes a secret of this name and origin.
fn usable(name: &str, origin: &Origin, value: &SecretValue) -> Result<(), SecretError> {
    if name.len() > MAX_NAME_BYTES {
        return Err(SecretError::Name);
    }
    match Secret::new(name, value.clone(), origin.clone()) {
        Ok(_) => Ok(()),
        Err(PolicyError::SecretName) => Err(SecretError::Name),
        Err(PolicyError::SecretScheme) => Err(SecretError::Origin),
        Err(_) => Err(SecretError::Value),
    }
}

/// Whether a secret can have the name `name`, as [`SecretStore::set_secret`] checks it.
#[must_use]
pub fn is_name(name: &str) -> bool {
    let probe = SecretValue::new("x".to_owned()).ok();
    probe
        .zip(https_origin("https://a.invalid"))
        .is_some_and(|(value, origin)| usable(name, &origin, &value).is_ok())
}

/// The origin of `text`, which is an `https` origin and nothing more.
#[must_use]
pub fn https_origin(text: &str) -> Option<Origin> {
    if !text.starts_with("https://") {
        return None;
    }
    let origin = AllowItem::parse(text).ok()?.origin();
    (origin.scheme() == Scheme::Https).then_some(origin)
}
