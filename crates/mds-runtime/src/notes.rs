//! The private notes about the compiles of a folder, for a program that ends in one.
//!
//! A compile can end the whole program (no stack, no memory), which no guard catches.
//! So each compile has a note on disk while it runs: the page, and the hash of its
//! template and of the files that its last good compile read. The next start reads
//! the notes. Exactly one note of a compile that ran names the bad page: it is not
//! compiled until one of its files changes. Of more than one, no note does: each of
//! those pages is a suspect, compiled alone and before the others, so that a program
//! that dies again leaves one note. A compile whose note can not be written is not made:
//! the publisher tries again after a wait.
//!
//! A note is for a program that died, not for a computer that lost its power, so it is
//! not synced. A note that is damaged, or that this version did not write, counts as
//! none.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::state::{read_private, Dir, LiveFolder, StateError};
use crate::write;

const VERSION: u32 = 1;
const MAX_NOTES: usize = 4096;
const MAX_NOTE_BYTES: u64 = 1 << 20;

/// The number of a note, one for each compile of the program.
static NOTES: AtomicU64 = AtomicU64::new(0);

/// A file, from the live folder or with its full path, and the hash of its bytes: empty
/// for a file that can not be read.
pub(crate) type Hashed = (String, String);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Running,
    Suspect,
    Blocked,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Note {
    version: u32,
    page: String,
    kind: Kind,
    files: Vec<Hashed>,
}

/// What earlier runs say about a page.
pub(crate) enum Earlier {
    /// It was the one compile that ran when the program ended.
    Blocked(Vec<Hashed>),
    /// It was one of the compiles that ran then.
    Suspect(Vec<Hashed>),
}

pub(crate) struct Notes {
    /// `None`: no note is kept, and no file is read or written.
    folder: Option<Dir>,
    root: PathBuf,
    /// The names of the notes of the compiles that run now.
    running: Mutex<HashSet<String>>,
}

impl Notes {
    pub(crate) fn of_folder(live: &LiveFolder) -> Result<Self, StateError> {
        Ok(Self {
            folder: Some(live.notes_folder()?),
            root: live.path().to_owned(),
            running: Mutex::default(),
        })
    }

    /// Notes that are nowhere, for a publisher that writes nothing on disk.
    pub(crate) fn in_memory(root: &Path) -> Self {
        Self {
            folder: None,
            root: root.to_owned(),
            running: Mutex::default(),
        }
    }

    fn running(&self) -> MutexGuard<'_, HashSet<String>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Write the note of a compile of `page`, which reads `files`. Returns its name.
    pub(crate) fn begin(&self, page: &str, files: &[String]) -> Result<String, StateError> {
        if self.folder.is_none() {
            return Ok(String::new());
        }
        let number = NOTES.fetch_add(1, Ordering::SeqCst);
        let name = format!("{}.{number}.json", key(page));
        // Named before it is written, so that a stop at this time removes it.
        self.running().insert(name.clone());
        let files = files
            .iter()
            .map(|file| (file.clone(), self.file_sha(file)))
            .collect();
        self.write(&name, page, Kind::Running, files)
            // No compile is made, and the next try has another name.
            .inspect_err(|_| {
                self.running().remove(&name);
            })?;
        Ok(name)
    }

    /// The compile of the note `name` is over.
    pub(crate) fn end(&self, name: &str) {
        self.running().remove(name);
        self.remove(name);
    }

    /// The publisher stops: this is not the end of a program that died.
    pub(crate) fn end_all(&self) {
        let names: Vec<String> = self.running().drain().collect();
        for name in names {
            self.remove(&name);
        }
    }

    /// What the notes of earlier runs say, by page. Each note of a compile that ran
    /// becomes one that stays.
    pub(crate) fn earlier(&self) -> Result<HashMap<String, Earlier>, StateError> {
        let mut earlier = HashMap::new();
        let mut ran: BTreeMap<String, Vec<Hashed>> = BTreeMap::new();
        let mut over = Vec::new();
        let names = match &self.folder {
            Some(folder) => folder.names(MAX_NOTES)?,
            None => Vec::new(),
        };
        for name in names {
            let Some(note) = self.read(&name) else {
                continue;
            };
            match note.kind {
                Kind::Running => {
                    ran.entry(note.page).or_default().extend(note.files);
                    over.push(name);
                }
                Kind::Suspect => {
                    earlier
                        .entry(note.page)
                        .or_insert(Earlier::Suspect(note.files));
                }
                Kind::Blocked => {
                    earlier.insert(note.page, Earlier::Blocked(note.files));
                }
            }
        }
        let one = ran.len() == 1;
        for (page, mut files) in ran {
            files.sort();
            files.dedup_by(|a, b| a.0 == b.0);
            let kind = if one { Kind::Blocked } else { Kind::Suspect };
            // Written before the other notes go, so no end between the two loses it.
            self.write(&held_name(&page), &page, kind, files.clone())?;
            let said = if one {
                Earlier::Blocked(files)
            } else {
                Earlier::Suspect(files)
            };
            earlier.insert(page, said);
        }
        for name in over {
            self.remove(&name);
        }
        Ok(earlier)
    }

    /// The page needs no note of an earlier run any more.
    pub(crate) fn release(&self, page: &str) {
        self.remove(&held_name(page));
    }

    /// A file of `files` is not as the note says.
    pub(crate) fn changed(&self, files: &[Hashed]) -> bool {
        files
            .iter()
            .any(|(file, hash)| self.file_sha(file) != *hash)
    }

    fn file_sha(&self, file: &str) -> String {
        let path = self.root.join(Path::new(file));
        // Only a plain file is opened: another kind could wait for ever.
        if !fs::metadata(&path).is_ok_and(|found| found.is_file()) {
            return String::new();
        }
        let mut bytes = Vec::new();
        let read = fs::File::open(path).and_then(|file| {
            file.take(mds::MAX_FILE_SIZE.saturating_add(1))
                .read_to_end(&mut bytes)
        });
        match read {
            Ok(_) => mds::sha256_hex(&[&bytes]),
            Err(_) => String::new(),
        }
    }

    fn read(&self, name: &str) -> Option<Note> {
        let bytes = read_private(&self.folder.as_ref()?.file(name), MAX_NOTE_BYTES)?;
        serde_json::from_slice::<Note>(&bytes)
            .ok()
            .filter(|note| note.version == VERSION)
    }

    fn write(
        &self,
        name: &str,
        page: &str,
        kind: Kind,
        files: Vec<Hashed>,
    ) -> Result<(), StateError> {
        let failed = || StateError::State("the note of a compile can not be written".to_owned());
        let note = Note {
            version: VERSION,
            page: page.to_owned(),
            kind,
            files,
        };
        let bytes = serde_json::to_vec(&note).map_err(|_| failed())?;
        if bytes.len() as u64 > MAX_NOTE_BYTES {
            return Err(failed());
        }
        let folder = self.folder.as_ref().ok_or_else(failed)?;
        write::write_private(&folder.file(name), &bytes).map_err(|_| failed())
    }

    /// A note that can not be removed is read by the next start, which then says less.
    fn remove(&self, name: &str) {
        if let Some(folder) = &self.folder {
            let _ = write::remove_proven(&folder.file(name), |_| Ok(true));
        }
    }
}

/// The part of the name of each note of `page`.
fn key(page: &str) -> String {
    let mut key = mds::sha256_hex(&[page.as_bytes()]);
    key.truncate(32);
    key
}

fn held_name(page: &str) -> String {
    format!("{}.held.json", key(page))
}
