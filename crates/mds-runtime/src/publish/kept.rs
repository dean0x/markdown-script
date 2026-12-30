//! The edits of pages that are kept in the state folder.
//!
//! An edit is the private file `<page hash>-<number>-<text hash>.md`, and the file
//! `<page hash>.page` holds the name of the page. The numbers of one page only grow, so
//! the smallest one is the oldest edit.

use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

use crate::publish::{page_key, text_hash};
use crate::state::{read_private, Dir, LiveFolder, StateError};
use crate::text::{io_cause, safe_inline};
use crate::write::{create_new_private, remove_proven, replace_private, PrivateIo};

/// The most kept edits of one page; one more drops the oldest.
pub const MAX_KEPT: usize = 10;
/// The largest edit that is kept.
pub const MAX_KEPT_BYTES: u64 = 10 * 1024 * 1024;
/// The most files of kept edits that are read, of all pages.
const MAX_FILES: usize = 1 << 17;
/// The most bytes of the file that names a page.
const MAX_PAGE_BYTES: u64 = 4096;
/// The numbers that a new edit tries when another file has its name.
const TRIES: u64 = 16;

/// One kept edit.
#[derive(Debug)]
pub struct KeptEdit {
    pub page: String,
    /// The private file that holds the text.
    pub file: PathBuf,
    pub at: SystemTime,
    pub bytes: u64,
}

/// The parts of the name of the file of a kept edit.
struct Entry {
    key: String,
    number: u64,
    hash: String,
    file: String,
}

impl Entry {
    fn parse_name(file: String) -> Option<Self> {
        let mut parts = file.strip_suffix(".md")?.split('-');
        let (key, number, hash) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            key: key.to_owned(),
            number: number.parse().ok()?,
            hash: hash.to_owned(),
            file,
        })
    }
}

/// The kept edits of `folder`, in the order of their pages and times. Nothing is made.
///
/// # Errors
///
/// [`StateError`].
pub fn kept_edits(folder: &LiveFolder) -> Result<Vec<KeptEdit>, StateError> {
    match folder.found_edits_folder()? {
        Some(folder) => Kept { folder }.list(),
        None => Ok(Vec::new()),
    }
}

/// The folder of the kept edits.
pub(super) struct Kept {
    folder: Dir,
}

impl Kept {
    pub(super) fn in_state(folder: &LiveFolder) -> Result<Self, StateError> {
        Ok(Self {
            folder: folder.edits_folder()?,
        })
    }

    /// The edits, by page hash and then by number.
    fn entries(&self) -> Result<Vec<Entry>, StateError> {
        let names = self.folder.names(MAX_FILES)?;
        let mut entries: Vec<Entry> = names.into_iter().filter_map(Entry::parse_name).collect();
        entries.sort_by(|a, b| (&a.key, a.number).cmp(&(&b.key, b.number)));
        Ok(entries)
    }

    /// Keep `text`, an edit of the page `page`, as the newest one. A text that is kept
    /// already is there one time.
    ///
    /// # Errors
    ///
    /// The reason why it is not kept.
    pub(super) fn keep(&self, page: &str, text: &[u8]) -> Result<(), String> {
        if text.len() as u64 > MAX_KEPT_BYTES {
            return Err("it is larger than 10 MiB".to_owned());
        }
        let (key, hash) = (page_key(page), text_hash(text));
        let mut entries = self.entries().map_err(|error| error.to_string())?;
        entries.retain(|entry| entry.key == key);
        let is_kept = |entry: &Entry| {
            entry.hash == hash
                && read_private(&self.folder.file(&entry.file), MAX_KEPT_BYTES)
                    .is_some_and(|kept| text_hash(&kept) == hash)
        };
        if entries.last().is_some_and(is_kept) {
            return Ok(());
        }
        let named = self.folder.file(format!("{key}.page"));
        if read_private(&named, MAX_PAGE_BYTES).as_deref() != Some(page.as_bytes()) {
            replace_private(&named, page.as_bytes()).map_err(cause)?;
        }
        let first = entries
            .last()
            .map_or(1, |last| last.number.saturating_add(1));
        let new = |number: u64| {
            let file = format!("{key}-{number:010}-{hash}.md");
            create_new_private(&self.folder.file(file), text)
        };
        let mut written = new(first);
        for number in (1..TRIES).map(|step| first.saturating_add(step)) {
            if !matches!(written, Err(PrivateIo::Exists)) {
                break;
            }
            written = new(number);
        }
        written.map_err(cause)?;
        // The new file is there, so an older one with the same text can go.
        let (same, others): (Vec<Entry>, Vec<Entry>) = entries.into_iter().partition(is_kept);
        let over = (others.len() + 1).saturating_sub(MAX_KEPT);
        for old in same.iter().chain(others.iter().take(over)) {
            // One more file than the limit stays until the next edit.
            let _ = remove_proven(&self.folder.file(&old.file), |_| Ok(true));
        }
        Ok(())
    }

    pub(super) fn list(&self) -> Result<Vec<KeptEdit>, StateError> {
        let mut kept = Vec::new();
        for entry in self.entries()? {
            let named = self.folder.file(format!("{}.page", entry.key));
            let page = read_private(&named, MAX_PAGE_BYTES)
                .and_then(|bytes| String::from_utf8(bytes).ok());
            let file = self.folder.path().join(&entry.file);
            let (Some(page), Ok(meta)) = (page, fs::symlink_metadata(&file)) else {
                continue;
            };
            kept.push(KeptEdit {
                page,
                at: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                bytes: meta.len(),
                file,
            });
        }
        kept.sort_by(|a, b| (&a.page, a.at).cmp(&(&b.page, b.at)));
        Ok(kept)
    }
}

fn cause(failure: PrivateIo) -> String {
    match failure {
        PrivateIo::Io(e) | PrivateIo::NotSynced(e) => safe_inline(io_cause(&e)),
        PrivateIo::Link => "an entry of the state folder is a link".to_owned(),
        PrivateIo::AnchorMoved => "the state folder changed".to_owned(),
        _ => "the file of the edit can not be made".to_owned(),
    }
}
