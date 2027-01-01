//! The files of the live pages: the record of each page, whose file it is, the order of
//! one publish, and the edits that are kept.
//!
//! A page `name` is the file `<name>.md` below the live folder. Each page has one private
//! record in the state folder: the page, its template, the name of its list page if it is
//! a page of one answer, the hash of the last text and the hash of the intent.
//!
//! The order of a publish: write the new text beside the page, save the intent, look at
//! the file, rename, save the record. After a stop at any point, a file whose hash is one
//! of the two is ours, and the next start sets the record right.
//!
//! A text that a person wrote is never lost: a changed page is kept before it is written
//! again, and each other file stays. A removal takes only a page with our text or our last
//! line.
//!
//! In a repository a page is written and removed only when Git ignores it and tracks no
//! file of its name; until Git said so, the write is answered "later".
//!
//! No lock is held during a read or a write. No error and no `Debug` shows the text of a
//! page or a value.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::answers::parts_of;
use crate::notice::{last_line_template, template_in_last_line};
use crate::publisher::{PageSpec, PageWriter, Ready, WriteRefused};
use crate::repo::{FileStamp, GitProgram};
use crate::state::{read_private, Dir, LiveFolder, StateError};
use crate::text::{io_cause, safe_inline};
use crate::write::{
    read_capped, remove_proven, replace_private_unsynced, write_live_page, write_private,
    CappedRead, DirIdentity, LiveNotWritten, LiveSteps, NotRemoved, PrivateIo, Removal,
    WriteTarget,
};

mod gate;
mod kept;

use self::gate::{Admit, Gate};
use self::kept::Kept;

pub use self::kept::{kept_edits, KeptEdit, MAX_KEPT, MAX_KEPT_BYTES};

/// How long a write waits for one `index.lock` of Git, unless the host says else.
const LOCK_WAIT: Duration = Duration::from_secs(10);
/// The most bytes of a page file that are looked at: above the largest output.
pub(crate) const MAX_LOOK_BYTES: u64 = 64 * 1024 * 1024;
const RECORD_VERSION: u32 = 1;
const MAX_RECORD_BYTES: u64 = 16 * 1024;
/// The most records that a start reads.
const MAX_RECORDS: usize = 8192;
/// The most bytes of the name of a page.
const MAX_NAME_BYTES: usize = 1024;
/// Keeps the hash of a page text, and of a page name, apart from each other hash.
const TEXT_DOMAIN: &[u8] = b"mds-live-text-1\0";
const PAGE_DOMAIN: &[u8] = b"mds-live-page-1\0";

const NOT_OURS: &str = "a file that mds did not write is at the name of the page; it stays";
const NO_RECORD: &str = "the file looks like a live page, but mds has no record of it. \
                         Delete the file, and mds makes it again";
const BUSY: &str = "the page is written or removed now";
const TOO_LARGE: &str = "the file of the page is too large to look at";
const A_LINK: &str = "a link is at the name of the page, or on the way to it";
const NOT_A_FILE: &str = "something that is not a regular file is at the name of the page";
const MOVED: &str = "the live folder is another folder now";
const CHANGED: &str = "the file changed while the page was written";
const NO_SAFE_STEP: &str = "the file system cannot make a new file in one safe step";
const BAD_NAME: &str = "the name of the page is not a file name below the folder";

/// Whose text the file of a page holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ownership {
    /// A text that this program wrote: it is written over.
    Ours,
    /// A change of a person to a page: it is kept, and then written over.
    Edit,
    /// A file of a person: it stays, and the page is refused.
    Person,
}

/// The hashes in the record of a page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hashes {
    /// Of the last text that was written.
    pub text: Option<String>,
    /// Of the text that was about to be written.
    pub intent: Option<String>,
}

/// The hash of a page text, as a record holds it.
#[must_use]
pub fn text_hash(text: &[u8]) -> String {
    mds::sha256_hex(&[TEXT_DOMAIN, text])
}

/// Whose file it is, from its bytes, the record of the page and whether this run wrote
/// the page.
#[must_use]
pub fn ownership(present: &[u8], record: Option<&Hashes>, wrote: bool) -> Ownership {
    if let Some(record) = record {
        let hash = Some(text_hash(present));
        if present.is_empty() || record.text == hash || record.intent == hash {
            return Ownership::Ours;
        }
        if last_line_template(present).is_some() {
            return Ownership::Edit;
        }
    }
    if wrote {
        Ownership::Edit
    } else {
        Ownership::Person
    }
}

/// Why a file of a person keeps the page from its name. A file with our last line and no
/// record is what a moved folder or a new state folder leaves.
fn not_ours(present: &[u8]) -> &'static str {
    if last_line_template(present).is_some() {
        NO_RECORD
    } else {
        NOT_OURS
    }
}

/// A point of a publish where a test can plant a fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Point {
    /// The new text is beside the page, and nothing is recorded.
    Beside,
    /// The intent is saved.
    Intent,
    /// The file is looked at, and the rename comes next.
    Looked,
    /// The page has its new text, and the record does not say so.
    Renamed,
    /// The record is saved.
    Recorded,
    /// An edit is about to be kept.
    Keep,
}

/// What a test plants at a [`Point`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The step fails.
    Io(ErrorKind),
    /// The program stops here: no later step, and nothing is set back.
    Stop,
}

/// The faults of a test. The program has none.
pub trait Faults: Send + Sync + 'static {
    fn at(&self, point: Point, page: &str) -> Option<Fault>;
}

struct NoFaults;

impl Faults for NoFaults {
    fn at(&self, _: Point, _: &str) -> Option<Fault> {
        None
    }
}

/// What a [`Writer`] takes from its host.
pub struct Options {
    pub faults: Arc<dyn Faults>,
    /// The Git that the writer asks.
    pub git: GitProgram,
    /// How long a write waits for one `index.lock` of Git.
    pub lock_wait: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            faults: Arc::new(NoFaults),
            git: GitProgram::default(),
            lock_wait: LOCK_WAIT,
        }
    }
}

/// How the file of a page that this run wrote differs from that text now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnDisk {
    Gone,
    Edited,
    Link,
    /// Not a regular file, or one that can not be read.
    Other,
}

/// The data of `mds status`: the edits that are kept, and the pages that were refused,
/// with the reason.
pub struct Report {
    pub kept: Vec<KeptEdit>,
    pub refused: Vec<(String, String)>,
}

/// The record of a page.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    page: String,
    /// The template as the last line of the page names it.
    template: String,
    /// The list page of a page of one answer.
    list: Option<String>,
    text: Option<String>,
    intent: Option<String>,
}

impl Record {
    fn hashes(&self) -> Hashes {
        Hashes {
            text: self.text.clone(),
            intent: self.intent.clone(),
        }
    }
}

/// The name of the files of the page `page` in the state folder.
fn page_key(page: &str) -> String {
    mds::sha256_hex(&[PAGE_DOMAIN, page.as_bytes()])
}

pub(crate) fn record_name(page: &str) -> String {
    format!("{}.json", page_key(page))
}

/// Whether `page` names a file below the folder: names with `/` between them, none of
/// them empty or hidden, of letters, digits, spaces, `.`, `_` and `-`.
pub(crate) fn names_a_page(page: &str) -> bool {
    page.len() <= MAX_NAME_BYTES
        && page.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
        })
}

/// A file as it was when this run last saw its text: size, time and identity.
#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    bytes: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl Stamp {
    fn of(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt as _;

        Self {
            bytes: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        }
    }
}

/// A page that this run wrote.
#[derive(Clone)]
struct Seen {
    stamp: Option<Stamp>,
    /// How many times this run wrote it.
    times: u64,
    /// What a changed file was at the last look, so that it is read one time.
    differs: Option<(Stamp, OnDisk)>,
    hash: String,
}

/// How long a removal that keeps failing waits for its next try.
const REMOVAL_AGAIN: Duration = Duration::from_secs(60);

/// A removal that did not happen.
#[derive(Clone, Default)]
struct Pending {
    /// Git is asked: the removal is tried at each look.
    later: bool,
    /// The tries that failed.
    failed: u32,
    /// The file and the time at the last of them.
    at: Option<(FileStamp, Instant)>,
}

#[derive(Default)]
struct State {
    /// Each listed page, and its template as the last line of a page names it.
    listed: HashMap<String, String>,
    records: HashMap<String, Record>,
    seen: BTreeMap<String, Seen>,
    /// The pages that are written or removed now.
    busy: HashSet<String>,
    /// The removals that failed.
    removals: BTreeMap<String, Pending>,
    refused: BTreeMap<String, String>,
}

fn guard(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One page for one writer or remover at a time, with no lock held during the work.
struct Claim<'a> {
    state: &'a Mutex<State>,
    page: &'a str,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        guard(self.state).busy.remove(self.page);
    }
}

/// Why a step of a publish or a removal did not happen.
struct Failed {
    why: String,
    /// The program stops here: nothing is set back.
    stop: bool,
    /// Git is asked first: no failure.
    later: bool,
}

impl Failed {
    fn later() -> Self {
        Self {
            later: true,
            ..Self::from(String::new())
        }
    }
}

impl From<String> for Failed {
    fn from(why: String) -> Self {
        Self {
            why,
            stop: false,
            later: false,
        }
    }
}

impl From<&str> for Failed {
    fn from(why: &str) -> Self {
        Self::from(why.to_owned())
    }
}

/// The writer of the pages of one live folder.
pub struct Writer {
    /// The live folder, and the identity of it when it was opened.
    root: PathBuf,
    identity: DirIdentity,
    records: Dir,
    /// The text that each page keeps for a later run, in its own file.
    texts: Dir,
    /// The record of the identity of the folder, which a kept text names.
    of: String,
    kept: Kept,
    faults: Arc<dyn Faults>,
    state: Mutex<State>,
    gate: Gate,
    /// How many times the file of a page was read.
    reads: AtomicU64,
}

impl fmt::Debug for Writer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Writer").finish_non_exhaustive()
    }
}

impl Writer {
    /// The writer of `folder`, with the records of earlier runs. A record of a publish
    /// that did not end is set right when the file has the text of its intent.
    ///
    /// # Errors
    ///
    /// [`StateError`].
    pub fn open(folder: Arc<LiveFolder>, options: Options) -> Result<Self, StateError> {
        let root = folder.path().to_owned();
        let identity = DirIdentity::of(&root)
            .filter(|now| now.record_text().as_deref() == Some(folder.identity()))
            .ok_or_else(|| StateError::Folder(MOVED.to_owned()))?;
        let gate = Gate::new(root.clone(), folder.id(), options.git, options.lock_wait);
        let writer = Self {
            gate,
            root,
            identity,
            records: folder.pages_folder()?,
            texts: folder.texts_folder()?,
            of: folder.identity().to_owned(),
            kept: Kept::in_state(&folder)?,
            faults: options.faults,
            state: Mutex::default(),
            reads: AtomicU64::new(0),
        };
        writer.load()?;
        writer.gate.set_block(writer.named_in_the_block());
        Ok(writer)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        guard(&self.state)
    }

    fn load(&self) -> Result<(), StateError> {
        let mut unfinished = Vec::new();
        for name in self.records.names(MAX_RECORDS)? {
            // A record that can not be read counts as none.
            let Some(record) = read_private(&self.records.file(&name), MAX_RECORD_BYTES)
                .and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok())
                .filter(|record| {
                    record.version == RECORD_VERSION
                        && names_a_page(&record.page)
                        && record_name(&record.page) == name
                })
            else {
                continue;
            };
            if record.intent.is_some() {
                unfinished.push(record.clone());
            }
            self.state().records.insert(record.page.clone(), record);
        }
        for mut record in unfinished {
            let present = self.present(&record.page).ok().flatten();
            if present.map(|bytes| text_hash(&bytes)) == record.intent {
                record.text = record.intent.take();
                // The next publish of the page sets it right, if this write fails.
                let _ = self.save(&record);
            }
        }
        Ok(())
    }

    /// The pages that the folder lists now. Without them no page is taken for the page of
    /// an answer.
    pub fn set_pages(&self, pages: &[PageSpec]) {
        self.state().listed = pages
            .iter()
            .map(|page| (page.name.clone(), template_in_last_line(&page.template)))
            .collect();
        self.gate.set_block(self.named_in_the_block());
    }

    /// The pages that Git is not to report: each listed one and each with a record, but
    /// never one whose file is a file of a person with no last line of a live page.
    fn named_in_the_block(&self) -> BTreeSet<String> {
        let mut named: BTreeSet<String> = {
            let state = self.state();
            let pages = state.listed.keys().chain(state.records.keys());
            pages.filter(|page| names_a_page(page)).cloned().collect()
        };
        named.retain(|page| self.of_a_person(page) != Some(true));
        named
    }

    /// Whether what is at the name of the page is not ours and no live page; `None`
    /// when nothing is there.
    fn of_a_person(&self, page: &str) -> Option<bool> {
        let (record, wrote) = {
            let state = self.state();
            (
                state.records.get(page).map(Record::hashes),
                state.seen.contains_key(page),
            )
        };
        match self.present(page) {
            Ok(None) => None,
            Ok(Some(bytes)) => Some(
                ownership(&bytes, record.as_ref(), wrote) == Ownership::Person
                    && last_line_template(&bytes).is_none(),
            ),
            // What can not be read is ours only with a record.
            Err(_) => Some(record.is_none()),
        }
    }

    /// Whether Git lets the page be written or removed now.
    fn admitted(&self, page: &str) -> Result<(), Failed> {
        match self.gate.admit(page) {
            Admit::Yes => Ok(()),
            Admit::Later => Err(Failed::later()),
            Admit::No(why) => Err(why.into()),
        }
    }

    /// Bring the block of the exclude file up to date and ask Git, now.
    ///
    /// # Errors
    ///
    /// The reason why no page can be written.
    pub fn prepare(&self) -> Result<(), String> {
        self.gate.ask_at_start()
    }

    /// Each page that has a record, with the list page of a page of one answer.
    #[must_use]
    pub fn recorded(&self) -> Vec<(String, Option<String>)> {
        let state = self.state();
        let mut recorded: Vec<(String, Option<String>)> = state
            .records
            .values()
            .map(|record| (record.page.clone(), record.list.clone()))
            .collect();
        recorded.sort();
        recorded
    }

    /// The file of the page `page`, written and removed only in the folder that was
    /// checked.
    fn target(&self, page: &str) -> Result<WriteTarget, Failed> {
        if !names_a_page(page) {
            return Err(BAD_NAME.into());
        }
        let file = format!("{page}.md");
        Ok(
            WriteTarget::below(&self.root, Path::new(""), Path::new(&file)).below_checked_anchor(
                &self.root,
                0,
                self.identity,
            ),
        )
    }

    fn claim<'a>(&'a self, page: &'a str) -> Result<Claim<'a>, Failed> {
        if !self.state().busy.insert(page.to_owned()) {
            return Err(BUSY.into());
        }
        Ok(Claim {
            state: &self.state,
            page,
        })
    }

    /// The bytes of the file of the page; `None` when there is none.
    fn present(&self, page: &str) -> Result<Option<Vec<u8>>, Failed> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        match read_capped(&self.target(page)?, MAX_LOOK_BYTES) {
            Ok(None) => Ok(None),
            Ok(Some(CappedRead::Bytes { bytes, .. })) => Ok(Some(bytes)),
            Ok(Some(CappedRead::TooLarge)) => Err(TOO_LARGE.into()),
            Err(PrivateIo::Link) => Err(A_LINK.into()),
            Err(PrivateIo::NotAFile) => Err(NOT_A_FILE.into()),
            Err(PrivateIo::AnchorMoved) => Err(MOVED.into()),
            Err(PrivateIo::Io(e)) => Err(safe_inline(io_cause(&e)).into()),
            Err(_) => Err("the file of the page can not be read".into()),
        }
    }

    fn fault(&self, point: Point, page: &str) -> Result<(), Failed> {
        match self.faults.at(point, page) {
            None => Ok(()),
            Some(Fault::Io(kind)) => Err(safe_inline(io_cause(&kind.into())).into()),
            Some(Fault::Stop) => Err(Failed {
                why: "the program stopped here".to_owned(),
                stop: true,
                later: false,
            }),
        }
    }

    fn save(&self, record: &Record) -> Result<(), Failed> {
        let failed = || Failed::from("the record of the page can not be saved");
        let bytes = serde_json::to_vec(record).map_err(|_| failed())?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(failed());
        }
        write_private(&self.records.file(record_name(&record.page)), &bytes)
            .map_err(|_| failed())?;
        self.state()
            .records
            .insert(record.page.clone(), record.clone());
        Ok(())
    }

    fn forget(&self, page: &str) -> Result<(), Failed> {
        let _ = remove_proven(&self.records.file(record_name(page)), |_| Ok(true))
            .map_err(|_| "the record of the page can not be removed")?;
        let mut state = self.state();
        state.records.remove(page);
        state.seen.remove(page);
        Ok(())
    }

    /// The template that the last line of `text` names, and the list page when the page
    /// is one of its answers.
    fn described(&self, page: &str, text: &str) -> (String, Option<String>) {
        let template = last_line_template(text.as_bytes())
            .map(|template| String::from_utf8_lossy(template).into_owned())
            .unwrap_or_default();
        let state = self.state();
        let list = page
            .rsplit_once('/')
            .filter(|(list, _)| {
                !state.listed.contains_key(page)
                    && parts_of(list, page).is_some()
                    && state.listed.get(*list) == Some(&template)
            })
            .map(|(list, _)| list.to_owned());
        (template, list)
    }

    /// Whether nothing is at the path of `template`, a path below the live folder.
    fn template_gone(&self, template: &str) -> bool {
        let looked = fs::symlink_metadata(self.root.join(template));
        matches!(looked, Err(e) if e.kind() == ErrorKind::NotFound)
    }

    fn keep(&self, page: &str, edit: &[u8]) -> Result<(), Failed> {
        self.fault(Point::Keep, page)
            .and_then(|()| Ok(self.kept.keep(page, edit)?))
            .map_err(|failed| Failed {
                why: format!("the edited text is not kept: {}", failed.why),
                ..failed
            })
    }

    /// One publish of the page, in the order that the module names.
    fn publish(&self, page: &str, text: &str) -> Result<(), Failed> {
        let target = self.target(page)?;
        let _claim = self.claim(page)?;
        let (before, wrote) = {
            let mut state = self.state();
            state.removals.remove(page);
            (
                state.records.get(page).cloned(),
                state.seen.contains_key(page),
            )
        };
        let (template, list) = self.described(page, text);
        // A person can move the template to the name of its page: that text is no edit.
        let wrote = wrote && !self.template_gone(&template);
        let present = self.present(page)?;
        let hashes = before.as_ref().map(Record::hashes);
        let owner = present
            .as_deref()
            .map(|bytes| ownership(bytes, hashes.as_ref(), wrote));
        // A file of a person gets no intent: an intent would make a record for it.
        if let (Some(bytes), Some(Ownership::Person)) = (&present, owner) {
            // Git must not report an old page, and with it its values.
            if last_line_template(bytes).is_none() {
                self.gate.leave(page);
            }
            return Err(not_ours(bytes).into());
        }
        self.admitted(page)?;
        let new = text_hash(text.as_bytes());
        let current = match (&present, owner) {
            (Some(bytes), Some(Ownership::Ours)) => Some(text_hash(bytes)),
            _ => before.as_ref().and_then(|record| record.text.clone()),
        };
        let next = Record {
            version: RECORD_VERSION,
            page: page.to_owned(),
            template,
            list,
            text: current,
            intent: Some(new.clone()),
        };
        let mut steps = Steps {
            writer: self,
            next: &next,
            hashes,
            wrote,
            saved: false,
            failed: None,
        };
        let written = write_live_page(&target, text.as_bytes(), MAX_LOOK_BYTES, &mut steps);
        let (saved, failed) = (steps.saved, steps.failed.take());
        if let Err(error) = written {
            let failed = failed.unwrap_or_else(|| not_written(error));
            // A record of a page that has no file of ours makes no file of a person ours.
            if saved && before.is_none() && !failed.stop {
                self.forget(page)?;
            }
            return Err(failed);
        }
        let stamp = fs::symlink_metadata(&target.path)
            .ok()
            .filter(|meta| meta.len() == text.len() as u64)
            .map(|meta| Stamp::of(&meta));
        {
            let mut state = self.state();
            let times = state.seen.get(page).map_or(0, |seen| seen.times);
            let seen = Seen {
                stamp,
                hash: new.clone(),
                times: times + 1,
                differs: None,
            };
            state.seen.insert(page.to_owned(), seen);
        }
        self.fault(Point::Renamed, page)?;
        self.save(&Record {
            text: Some(new),
            intent: None,
            ..next
        })?;
        self.fault(Point::Recorded, page)
    }

    /// Remove the file of the page while it is ours, and then its record. A file of a
    /// person stays, and only the record goes.
    fn take_away(&self, page: &str) -> Result<(), Failed> {
        let target = self.target(page)?;
        let _claim = self.claim(page)?;
        // With no record, no file of the page is ours.
        let Some(record) = self.state().records.get(page).cloned() else {
            return Ok(());
        };
        let hashes = record.hashes();
        // A removal needs no name back, so that this run wrote the page does not count.
        let owner = |bytes: &[u8]| ownership(bytes, Some(&hashes), false);
        // Git is not needed to leave a file of a person, also one that Git tracks now.
        if let Ok(Some(bytes)) = self.present(page) {
            if owner(&bytes) == Ownership::Person {
                return self.forget(page);
            }
        }
        // Git is asked only where there is something to remove.
        if !matches!(
            fs::symlink_metadata(&target.path),
            Err(e) if e.kind() == ErrorKind::NotFound
        ) {
            self.admitted(page)?;
        }
        let (mut person, mut failed) = (false, None);
        let removed = remove_proven(&target, |file| {
            let size = file.metadata()?.len();
            let bytes = mds::read_at_most(file, MAX_LOOK_BYTES, size)?;
            if bytes.len() as u64 != size {
                failed = Some(Failed::from(TOO_LARGE));
                return Ok(false);
            }
            Ok(match owner(&bytes) {
                Ownership::Ours => true,
                Ownership::Edit => self
                    .keep(page, &bytes)
                    .map_err(|e| failed = Some(e))
                    .is_ok(),
                Ownership::Person => {
                    person = true;
                    false
                }
            })
        });
        match removed {
            Ok(Removal::Removed | Removal::Missing) => self.forget(page),
            Ok(Removal::Kept) if person => self.forget(page),
            Ok(Removal::Kept) => Err(failed.unwrap_or_else(|| TOO_LARGE.into())),
            // A link or a folder that a person put at the name stays.
            Err(NotRemoved::Link | NotRemoved::NotAFile) => self.forget(page),
            Err(error) => Err(safe_inline(error.cause()).into()),
        }
    }

    /// Try each removal that failed: one more time at once, then only when the file
    /// changed, Git says another thing or some time passed.
    pub fn retry_removals(&self) {
        let pending: Vec<(String, Pending)> = {
            let state = self.state();
            if state.removals.is_empty() {
                return;
            }
            let one = |(page, pending): (&String, &Pending)| (page.clone(), pending.clone());
            state.removals.iter().map(one).collect()
        };
        let changed = self.gate.changed_answers();
        for (page, pending) in pending {
            let due = pending.later
                || pending.failed <= 1
                || changed.contains(&page)
                || pending.at.is_none_or(|(stamp, at)| {
                    at.elapsed() >= REMOVAL_AGAIN || stamp != self.stamp_of(&page)
                });
            // One that fails again stays in the list.
            if due {
                let _ = self.remove(&page);
            }
        }
    }

    /// Whether a removal of the page failed, so that [`Writer::retry_removals`] owns
    /// its next try.
    pub(crate) fn removal_waits(&self, page: &str) -> bool {
        self.state().removals.contains_key(page)
    }

    fn stamp_of(&self, page: &str) -> FileStamp {
        FileStamp::of(&self.root.join(format!("{page}.md")))
    }

    /// How many times this run wrote the page.
    #[must_use]
    pub fn times_written(&self, page: &str) -> u64 {
        self.state().seen.get(page).map_or(0, |seen| seen.times)
    }

    /// How many times the writer read the file of a page.
    #[must_use]
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }

    /// The pages that Git refused, and whose answer of Git no longer holds: the host lets
    /// the publisher write them again.
    #[must_use]
    pub fn to_try_again(&self) -> Vec<String> {
        self.gate.changed_answers()
    }

    /// The pages of this run whose file does not have the text that was written, in name
    /// order. A file is read only when its size, time or identity changed.
    #[must_use]
    pub fn not_on_disk(&self) -> Vec<(String, OnDisk)> {
        let seen: Vec<(String, Seen)> = {
            let state = self.state();
            state
                .seen
                .iter()
                .map(|(page, seen)| (page.clone(), seen.clone()))
                .collect()
        };
        let mut folders = HashMap::new();
        seen.iter()
            .filter_map(|(page, seen)| {
                self.on_disk(page, seen, &mut folders)
                    .map(|differs| (page.clone(), differs))
            })
            .collect()
    }

    fn on_disk<'a>(
        &self,
        page: &'a str,
        seen: &Seen,
        folders: &mut HashMap<&'a str, Option<OnDisk>>,
    ) -> Option<OnDisk> {
        // Each folder on the way is looked at one time.
        for (end, _) in page.match_indices('/') {
            let folder = &page[..end];
            let differs = *folders.entry(folder).or_insert_with(|| {
                match fs::symlink_metadata(self.root.join(folder)) {
                    Ok(meta) if meta.is_dir() => None,
                    Ok(meta) if meta.is_symlink() => Some(OnDisk::Link),
                    _ => Some(OnDisk::Gone),
                }
            });
            if differs.is_some() {
                return differs;
            }
        }
        let meta = match fs::symlink_metadata(self.root.join(format!("{page}.md"))) {
            Ok(meta) => meta,
            Err(e) if e.kind() == ErrorKind::NotFound => return Some(OnDisk::Gone),
            Err(_) => return Some(OnDisk::Other),
        };
        if meta.is_symlink() {
            return Some(OnDisk::Link);
        }
        if !meta.is_file() {
            return Some(OnDisk::Other);
        }
        let stamp = Stamp::of(&meta);
        if seen.stamp.as_ref() == Some(&stamp) {
            return None;
        }
        if let Some((then, differs)) = &seen.differs {
            if *then == stamp {
                return Some(*differs);
            }
        }
        let differs = match self.present(page) {
            Ok(Some(bytes)) if text_hash(&bytes) == seen.hash => {
                if let Some(seen) = self.state().seen.get_mut(page) {
                    seen.stamp = Some(stamp);
                }
                return None;
            }
            Ok(Some(_)) => OnDisk::Edited,
            Ok(None) => OnDisk::Gone,
            Err(_) => OnDisk::Other,
        };
        if let Some(seen) = self.state().seen.get_mut(page) {
            seen.differs = Some((stamp, differs));
        }
        Some(differs)
    }

    /// The kept edits and the refused pages.
    ///
    /// # Errors
    ///
    /// [`StateError`].
    pub fn report(&self) -> Result<Report, StateError> {
        let kept = self.kept.list()?;
        let refused = self
            .state()
            .refused
            .iter()
            .map(|(page, why)| (page.clone(), why.clone()))
            .collect();
        Ok(Report { kept, refused })
    }

    /// Keep the reason for status, and give it with the name of the page.
    fn refuse(&self, page: &str, failed: Failed) -> WriteRefused {
        // A page that waits for Git keeps the reason that it had.
        if failed.later {
            return WriteRefused::Later;
        }
        let line = format!("{}: {}", safe_inline(page), failed.why);
        self.state().refused.insert(page.to_owned(), failed.why);
        WriteRefused::Failed(line)
    }
}

/// The steps of one publish around the look at the file.
struct Steps<'a> {
    writer: &'a Writer,
    next: &'a Record,
    /// The hashes of the record before the intent.
    hashes: Option<Hashes>,
    wrote: bool,
    saved: bool,
    failed: Option<Failed>,
}

impl Steps<'_> {
    fn say(&mut self, step: Result<(), Failed>) -> Result<(), String> {
        step.map_err(|failed| {
            let why = failed.why.clone();
            self.failed = Some(failed);
            why
        })
    }
}

impl LiveSteps for Steps<'_> {
    fn beside(&mut self) -> Result<(), String> {
        let page = &self.next.page;
        let step = self
            .writer
            .fault(Point::Beside, page)
            .and_then(|()| self.writer.save(self.next))
            .and_then(|()| {
                self.saved = true;
                self.writer.fault(Point::Intent, page)
            });
        self.say(step)
    }

    fn accepts(&mut self, present: &[u8]) -> bool {
        match ownership(present, self.hashes.as_ref(), self.wrote) {
            Ownership::Ours => true,
            Ownership::Edit => {
                let kept = self.writer.keep(&self.next.page, present);
                self.say(kept).is_ok()
            }
            Ownership::Person => {
                self.failed = Some(not_ours(present).into());
                false
            }
        }
    }

    fn looked(&mut self) -> Result<(), String> {
        let step = self.writer.fault(Point::Looked, &self.next.page);
        self.say(step)
    }
}

fn not_written(error: LiveNotWritten) -> Failed {
    Failed::from(match error {
        LiveNotWritten::Stopped(why) => why,
        LiveNotWritten::Link => A_LINK.to_owned(),
        LiveNotWritten::NotAFile => NOT_A_FILE.to_owned(),
        LiveNotWritten::Refused => NOT_OURS.to_owned(),
        LiveNotWritten::TooLarge => TOO_LARGE.to_owned(),
        LiveNotWritten::Changed => CHANGED.to_owned(),
        LiveNotWritten::FolderMoved => MOVED.to_owned(),
        LiveNotWritten::NoSafeStep => NO_SAFE_STEP.to_owned(),
        LiveNotWritten::Failed(cause) => safe_inline(cause),
    })
}

/// The text that a page shows when it has to wait for a yes, with the time of its
/// values.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LastText {
    version: u32,
    identity: String,
    page: String,
    /// Seconds since 1970.
    from: u64,
    text: String,
}

impl PageWriter for Writer {
    fn set_last_text(&self, page: &str, text: Option<(&str, SystemTime)>) {
        let target = self.texts.file(record_name(page));
        let saved = text.is_some_and(|(text, from)| {
            let kept = LastText {
                version: RECORD_VERSION,
                identity: self.of.clone(),
                page: page.to_owned(),
                from: from
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |since| since.as_secs()),
                text: text.to_owned(),
            };
            // No sync: a crash may take the text. A JSON object that is cut or holds
            // a zero byte does not parse, so its reader gets no part of it.
            serde_json::to_vec(&kept).is_ok_and(|bytes| {
                bytes.len() as u64 <= MAX_LOOK_BYTES
                    && replace_private_unsynced(&target, &bytes).is_ok()
            })
        });
        // A text that is not the one of now must not come back.
        if !saved {
            let _ = remove_proven(&target, |_| Ok(true));
        }
    }

    fn last_text(&self, page: &str) -> Option<(String, SystemTime)> {
        // Only for a page whose file is still there.
        if !self.holds(page) {
            return None;
        }
        let bytes = read_private(&self.texts.file(record_name(page)), MAX_LOOK_BYTES)?;
        let kept: LastText = serde_json::from_slice(&bytes).ok()?;
        let ours = kept.version == RECORD_VERSION && kept.identity == self.of && kept.page == page;
        let from = UNIX_EPOCH.checked_add(Duration::from_secs(kept.from))?;
        ours.then_some((kept.text, from))
    }

    fn write(&self, page: &str, text: &str) -> Result<(), WriteRefused> {
        match self.publish(page, text) {
            Ok(()) => {
                self.state().refused.remove(page);
                Ok(())
            }
            Err(failed) => Err(self.refuse(page, failed)),
        }
    }

    fn holds(&self, page: &str) -> bool {
        names_a_page(page)
            && self.state().records.contains_key(page)
            && fs::symlink_metadata(self.root.join(format!("{page}.md"))).is_ok()
    }

    fn shows_a_live_page(&self, page: &str) -> bool {
        self.of_a_person(page) == Some(false)
    }

    fn answers_of(&self, page: &str) -> Vec<String> {
        let state = self.state();
        state
            .records
            .values()
            .filter(|record| record.list.as_deref() == Some(page))
            .map(|record| record.page.clone())
            .collect()
    }

    fn on_ready(&self, ready: Ready) {
        self.gate.set_ready(ready);
    }

    fn await_later(&self, pages: &[String], limit: Duration) {
        self.gate.wait_for_answers(pages, limit);
    }

    fn remove(&self, page: &str) -> Result<(), WriteRefused> {
        self.set_last_text(page, None);
        let removed = self.take_away(page);
        if removed.is_ok() {
            self.gate.leave(page);
        }
        let stamp = self.stamp_of(page);
        let mut state = self.state();
        match removed {
            Ok(()) => {
                state.removals.remove(page);
                state.refused.remove(page);
                Ok(())
            }
            Err(failed) => {
                let pending = state.removals.entry(page.to_owned()).or_default();
                pending.later = failed.later;
                if !failed.later {
                    pending.failed = pending.failed.saturating_add(1);
                    pending.at = Some((stamp, Instant::now()));
                }
                drop(state);
                Err(self.refuse(page, failed))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// A page can write its kept text at each change, and a text that a crash takes is
    /// only lost until the next one. So it has no sync, unlike a record.
    #[cfg(all(unix, debug_assertions))]
    #[test]
    fn a_kept_text_is_written_with_no_sync() {
        use super::*;
        use crate::state::StateFolder;
        use crate::write::sync_probe::directory_syncs;

        let temp = tempfile::tempdir().unwrap();
        let (base, notes) = (temp.path().join("base"), temp.path().join("notes"));
        fs::create_dir(&base).unwrap();
        fs::create_dir(&notes).unwrap();
        let state = StateFolder::open(|name| {
            matches!(name, "HOME" | "XDG_STATE_HOME").then(|| base.clone().into())
        })
        .unwrap();
        let folder = Arc::new(state.live(&notes).unwrap());
        let writer = Writer::open(folder, Options::default()).unwrap();

        let before = directory_syncs();
        writer.set_last_text("node", Some(("text", UNIX_EPOCH)));
        assert_eq!(directory_syncs() - before, 0);
        let kept = writer.texts.file(record_name("node"));
        assert!(read_private(&kept, MAX_LOOK_BYTES).is_some(), "control");
    }
}
