//! A running live folder: its start, the scan of its templates, and its stop.
//!
//! The order of a start: own the folder, open its address, look at it, write the block of
//! the exclude file
//! and ask Git, write `.ignore`, write `LIVE.md`, and only then make the pages. So no page
//! is made with no address, and none
//! exists where Git could report it. The address takes connections at the end.
//!
//! A template is a `.mds` file below `_templates`; `ops/deploy.mds` gives the page
//! `ops/deploy`. A file whose name begins with `_` is a part for imports, as in
//! `mds build`. No link is followed. Each name that can not be a page is named with its
//! reason: no template is left out in silence.
//!
//! `.ignore` names the pages and hides the templates, so that a search finds the first
//! and not the second. It is ours only while its hash is in the state folder. `LIVE.md`
//! is written one time in a folder.
//!
//! No error and no `Debug` shows the text of a page or a value.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use mds::{EntrySends, FileSystem as _, MdsError, NetworkPolicy};
use mds_fetch::{Fetcher, SetupError};
use serde::{Deserialize, Serialize};

use crate::address::{Address, AddressError, Limits, Load, Server, Sources};
use crate::answers::{is_device, MAX_PAGES};
use crate::changes::{
    yes_stamp, Changes, Counts, Looker, SystemWatchers, Watchers, Watching, LOOK_EVERY,
};
use crate::jobs::{entry_of, entry_text, listed_sends};
use crate::publish::{KeptEdit, Options, Writer};
use crate::publisher::{Guard, Host, PageSpec, PageWriter, Permits, Publisher};
use crate::refresh::{Clock, StartError, SystemClock, Values, MAX_REQUESTS, WINDOW};
use crate::repo::FileStamp;
use crate::snapshot::{Files, Published};
use crate::state::{read_private, write_json, FolderLock, LiveFolder, Starter, StateError};
use crate::text::safe_inline;
use crate::trust::Grant;
use crate::write::{
    read_capped, remove_proven, replace_shared, CappedRead, DirIdentity, WriteTarget,
};

/// The folder of the templates, below the live folder.
pub const TEMPLATES: &str = "_templates";
/// The file that keeps a search away from the templates, and lets it find the pages.
const IGNORE: &str = ".ignore";
/// The page about the folder.
const LIVE: &str = "LIVE.md";
const LIVE_TEXT: &str = include_str!("folder/live.md");

/// The most folders below `_templates`, one in the other.
pub const MAX_DEPTH: usize = 16;
/// The most files and folders that one scan looks at.
pub const MAX_ENTRIES: usize = 20_000;
/// The most names that a status gives with their reason.
pub const MAX_REFUSED: usize = 100;
/// The most bytes of the name of a page.
const MAX_NAME_BYTES: usize = 1024;
/// The largest `.ignore` or `LIVE.md` that is looked at.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// The private record of `.ignore`, and of `LIVE.md`.
const IGNORE_RECORD: &str = "ignore.json";
const LIVE_RECORD: &str = "live-md.json";
const MAX_RECORD_BYTES: u64 = 1024;
const RECORD_VERSION: u32 = 1;
const IGNORE_DOMAIN: &[u8] = b"mds-live-ignore-1\0";

const BAD_SIGN: &str = "a page name has letters, digits, space, `.`, `_` and `-` only";
const HIDDEN: &str = "a part of the name begins with `.`";
const BAD_END: &str = "a part of the name ends with a space or `.`";
const DEVICE: &str = "a part of the name is the name of a device of Windows";
const ITS_OWN: &str = "the name `LIVE` is for the page `LIVE.md`";
const IN_TEMPLATES: &str = "a page can not be in the folder of the templates";
const TOO_LONG: &str = "the name is too long";
const CAPITALS: &str = "another template differs from it only in capitals";
const TOO_MANY: &str = "the folder has more templates than a live folder has pages";
const A_LINK: &str = "it is a link, and no link is followed";
const NOT_TEXT: &str = "the name is not text";
const TOO_DEEP: &str = "a folder of templates is too deep, and is not looked at";
const TOO_FULL: &str = "`_templates` has too many files, and not all are looked at";
const UNREADABLE: &str = "a folder of templates can not be read";
const MOVED: &str = "the live folder is another folder now";
const NOT_ALL_WATCHED: &str = "too many files are read; a change of some is seen late";

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why the page `name` can not be a page.
fn why_no_page(name: &str) -> Option<&'static str> {
    if name.len() > MAX_NAME_BYTES {
        return Some(TOO_LONG);
    }
    for (at, part) in name.split('/').enumerate() {
        if part.starts_with('.') {
            return Some(HIDDEN);
        }
        if part.is_empty() || part.ends_with([' ', '.']) {
            return Some(BAD_END);
        }
        if !part
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
        {
            return Some(BAD_SIGN);
        }
        let stem = part.split('.').next().unwrap_or_default().trim_end();
        if is_device(&stem.to_ascii_lowercase()) {
            return Some(DEVICE);
        }
        if at == 0 && part.eq_ignore_ascii_case(TEMPLATES) {
            return Some(IN_TEMPLATES);
        }
    }
    name.eq_ignore_ascii_case("live").then_some(ITS_OWN)
}

/// Of the page names `names`: the pages, in name order, and the refused ones with their
/// reason. Over the limit of pages, those of `known` stay before new ones.
#[must_use]
pub fn select(
    names: Vec<String>,
    known: &BTreeSet<String>,
) -> (Vec<String>, Vec<(String, &'static str)>) {
    let mut refused = Vec::new();
    let mut alike: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for name in names {
        match why_no_page(&name) {
            Some(why) => refused.push((name, why)),
            None => alike.entry(name.to_lowercase()).or_default().push(name),
        }
    }
    let mut pages = Vec::new();
    for mut same in alike.into_values() {
        match (same.pop(), same.is_empty()) {
            (Some(name), true) => pages.push(name),
            (last, _) => refused.extend(same.into_iter().chain(last).map(|name| (name, CAPITALS))),
        }
    }
    if pages.len() > MAX_PAGES {
        pages.sort_by(|a, b| (!known.contains(a), a).cmp(&(!known.contains(b), b)));
        let over = pages.split_off(MAX_PAGES);
        refused.extend(over.into_iter().map(|name| (name, TOO_MANY)));
    }
    pages.sort();
    refused.sort();
    (pages, refused)
}

/// What is below `_templates` now.
#[derive(Default)]
pub struct Scan {
    /// In name order.
    pub pages: Vec<PageSpec>,
    /// The templates that are no page, with the reason.
    pub refused: Vec<(String, String)>,
    /// Why not all was looked at, or not each template is a page.
    pub limit: Option<String>,
    /// Each folder below `_templates` was looked at to its end.
    pub complete: bool,
    /// Each file and link below `_templates`, as it was.
    pub files: HashMap<PathBuf, FileStamp>,
    /// The links of `files`.
    pub links: BTreeSet<PathBuf>,
}

impl fmt::Debug for Scan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scan")
            .field("pages", &self.pages.len())
            .field("refused", &self.refused.len())
            .field("complete", &self.complete)
            .finish_non_exhaustive()
    }
}

/// What one walk below `_templates` found.
struct Walk {
    names: Vec<String>,
    refused: Vec<(String, &'static str)>,
    files: HashMap<PathBuf, FileStamp>,
    links: BTreeSet<PathBuf>,
    limit: Option<&'static str>,
}

fn walk_templates(templates: &Path) -> Walk {
    let mut found = Walk {
        names: Vec::new(),
        refused: Vec::new(),
        files: HashMap::new(),
        links: BTreeSet::new(),
        limit: None,
    };
    let mut pending = vec![(templates.to_owned(), String::new(), 0)];
    let mut entries = 0;
    while let Some((folder, prefix, depth)) = pending.pop() {
        let Ok(listed) = fs::read_dir(&folder) else {
            found.limit = Some(UNREADABLE);
            continue;
        };
        for entry in listed {
            entries += 1;
            if entries > MAX_ENTRIES {
                found.limit = Some(TOO_FULL);
                return found;
            }
            // The metadata of the entry itself: a link is not followed.
            let Ok((entry, meta)) = entry.and_then(|e| e.metadata().map(|meta| (e, meta))) else {
                found.limit = Some(UNREADABLE);
                continue;
            };
            let name = entry.file_name();
            let path = entry.path();
            let shown = format!("{prefix}{}", name.to_string_lossy());
            let template = Path::new(&name).extension().is_some_and(|ext| ext == "mds");
            if meta.is_symlink() {
                if template || path.is_dir() {
                    found.refused.push((shown, A_LINK));
                }
                found.files.insert(path.clone(), FileStamp::of_meta(&meta));
                found.links.insert(path);
            } else if meta.is_dir() {
                match name.to_str() {
                    Some(_) if depth == MAX_DEPTH => found.limit = Some(TOO_DEEP),
                    Some(_) => pending.push((path, format!("{shown}/"), depth + 1)),
                    None => found.refused.push((shown, NOT_TEXT)),
                }
            } else {
                found.files.insert(path, FileStamp::of_meta(&meta));
                match name.to_str() {
                    _ if !template => {}
                    Some(name) if name.starts_with('_') => {}
                    Some(_) => {
                        let page = shown.strip_suffix(".mds").unwrap_or(&shown);
                        found.names.push(page.to_owned());
                    }
                    None => found.refused.push((shown, NOT_TEXT)),
                }
            }
        }
    }
    found
}

/// The path of the template of the page `name`, below the live folder.
fn template_of(name: &str) -> String {
    format!("{TEMPLATES}/{name}.mds")
}

/// Whether the template of the page `name` is gone, for a scan that did not look at each
/// folder: only a look that finds nothing says so. A look that fails for another reason,
/// such as a folder with no rights, takes no page.
fn template_gone(root: &Path, name: &str) -> bool {
    let looked = fs::symlink_metadata(root.join(template_of(name)));
    matches!(looked, Err(e) if e.kind() == ErrorKind::NotFound)
}

/// Look at the templates of the live folder `root`. `known` are the pages that it has.
#[must_use]
pub fn scan(root: &Path, known: &BTreeSet<String>) -> Scan {
    let templates = root.join(TEMPLATES);
    let walk = match fs::symlink_metadata(&templates) {
        Ok(meta) if meta.is_dir() => walk_templates(&templates),
        other => Walk {
            names: Vec::new(),
            refused: match &other {
                Ok(meta) if meta.is_symlink() => vec![(TEMPLATES.to_owned(), A_LINK)],
                _ => Vec::new(),
            },
            files: HashMap::new(),
            links: BTreeSet::new(),
            limit: match other {
                Err(e) if e.kind() != ErrorKind::NotFound => Some(UNREADABLE),
                _ => None,
            },
        },
    };
    let (mut pages, mut refused) = select(walk.names, known);
    refused.extend(walk.refused);
    refused.sort();
    let complete = walk.limit.is_none();
    // What was not looked at is not gone.
    if !complete {
        let there = |name: &&String| !pages.contains(name) && !template_gone(root, name);
        let kept: Vec<String> = known.iter().filter(there).cloned().collect();
        pages.extend(kept);
        pages.sort();
    }
    let too_many = refused.iter().any(|(_, why)| *why == TOO_MANY);
    let limit = walk
        .limit
        .or(too_many.then_some(TOO_MANY))
        .map(str::to_owned);
    Scan {
        pages: pages
            .into_iter()
            .map(|name| PageSpec {
                template: template_of(&name),
                name,
            })
            .collect(),
        refused: refused
            .into_iter()
            .map(|(name, why)| (safe_inline(&name), why.to_owned()))
            .collect(),
        limit,
        complete,
        files: walk.files,
        links: walk.links,
    }
}

// ── Before a start ──────────────────────────────────────────────────────────

/// What the template of one page sends, asked before the folder starts.
pub struct PageSends {
    pub page: String,
    /// The path of the template below the live folder, with `/`.
    pub template: String,
    pub sends: Result<Sends, NotListed>,
}

/// The records of one page, as a compile of it asks them.
pub struct Sends {
    /// The name of the template in the records; a record of an imported file has another.
    pub module: String,
    pub records: Vec<EntrySends>,
}

/// Why a page has no list.
#[derive(Debug)]
pub enum NotListed {
    /// The error of the template.
    Error(MdsError),
    /// The guard of the host caught a panic.
    Panicked,
}

/// What each page of `pages`, those of [`scan`] of the live folder `root`, sends. No
/// request is sent and nothing is written. An error or a panic of one page does not stop
/// the others.
#[must_use]
pub fn list_pages(root: &Path, pages: &[PageSpec], guard: &dyn Guard) -> Vec<PageSends> {
    let files = Files::new(root, Arc::new(SystemClock));
    // As in a running folder: no template reads the file of a page.
    files.set_live(pages.iter().map(|page| &page.name));
    let list = |page: &PageSpec| {
        let entry = entry_of(root, &page.template);
        let mut listed = None;
        let panicked = guard.run(&page.name, &mut || listed = Some(sends_of(&files, &entry)));
        PageSends {
            page: page.name.clone(),
            template: page.template.clone(),
            sends: match listed.filter(|_| !panicked) {
                Some(listed) => listed.map_err(NotListed::Error),
                None => Err(NotListed::Panicked),
            },
        }
    };
    pages.iter().map(list).collect()
}

fn sends_of(files: &Files, entry: &Path) -> Result<Sends, MdsError> {
    let text = entry_text(entry)?;
    let page = files.page(entry)?;
    let key = page.resolve_entry(text)?;
    let module = label(&key, page.source_root());
    let records = listed_sends(page, text)?;
    Ok(Sends { module, records })
}

/// The name of the file `key` in the records: its path below the root of its project,
/// with `/`.
fn label(key: &str, root: Option<String>) -> String {
    let below = root.and_then(|root| Path::new(key).strip_prefix(root).ok());
    let Some(below) = below else {
        return key.to_owned();
    };
    let parts: Vec<_> = below.iter().map(|part| part.to_string_lossy()).collect();
    parts.join("/")
}

// ── The two files beside the pages ──────────────────────────────────────────

/// The live folder, written and removed only while it is the folder that was checked.
#[derive(Clone)]
pub(crate) struct Root {
    pub(crate) path: PathBuf,
    identity: DirIdentity,
}

impl Root {
    fn of(folder: &LiveFolder) -> Result<Self, StateError> {
        let path = folder.path().to_owned();
        let identity = DirIdentity::of(&path)
            .filter(|now| now.record_text().as_deref() == Some(folder.identity()))
            .ok_or_else(|| StateError::Folder(MOVED.to_owned()))?;
        Ok(Self { path, identity })
    }

    fn file(&self, name: &str) -> WriteTarget {
        WriteTarget::below(&self.path, Path::new(""), Path::new(name)).below_checked_anchor(
            &self.path,
            0,
            self.identity,
        )
    }
}

/// The bytes of a file of the folder: `Ok(None)` when there is none, and `Err` when
/// something is there that is not looked at.
fn present(target: &WriteTarget) -> Result<Option<Vec<u8>>, ()> {
    match read_capped(target, MAX_FILE_BYTES) {
        Ok(None) => Ok(None),
        Ok(Some(CappedRead::Bytes { bytes, .. })) => Ok(Some(bytes)),
        _ => Err(()),
    }
}

/// The hashes of the `.ignore` that this program wrote: the last one, and the one before
/// it, in case the program stopped between the two writes.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IgnoreRecord {
    version: u32,
    hashes: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LiveRecord {
    version: u32,
    /// Of the folder that got the file: another folder at the same path has none.
    identity: String,
}

fn ignore_hash(text: &[u8]) -> String {
    mds::sha256_hex(&[IGNORE_DOMAIN, text])
}

fn ignore_record(folder: &LiveFolder) -> IgnoreRecord {
    read_private(&folder.state_file(IGNORE_RECORD), MAX_RECORD_BYTES)
        .and_then(|bytes| serde_json::from_slice::<IgnoreRecord>(&bytes).ok())
        .filter(|record| record.version == RECORD_VERSION)
        .unwrap_or_default()
}

/// The lines of `.ignore` for the pages `pages`.
fn ignore_lines(pages: &BTreeSet<String>) -> Vec<String> {
    let pages = pages.iter().map(|page| format!("!/{page}.md"));
    pages.chain([format!("/{TEMPLATES}/")]).collect()
}

/// Make `.ignore` name the pages `pages`. A file of a person stays: then the lines that
/// it does not have are given.
pub(crate) fn write_ignore(
    root: &Root,
    folder: &LiveFolder,
    pages: &BTreeSet<String>,
) -> Result<Vec<String>, String> {
    let lines = ignore_lines(pages);
    let new: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let target = root.file(IGNORE);
    let failed = || "`.ignore` can not be written".to_owned();
    let Ok(old) = present(&target) else {
        return Ok(lines);
    };
    let ours = ignore_record(folder).hashes;
    if let Some(old) = &old {
        let written = ours.contains(&ignore_hash(old));
        if old.as_slice() == new.as_bytes() && written {
            return Ok(Vec::new());
        }
        if !written {
            let has: BTreeSet<&[u8]> = old.split(|byte| *byte == b'\n').collect();
            let missing = lines
                .into_iter()
                .filter(|line| !has.contains(line.as_bytes()));
            return Ok(missing.collect());
        }
    }
    let record = IgnoreRecord {
        version: RECORD_VERSION,
        hashes: std::iter::once(ignore_hash(new.as_bytes()))
            .chain(old.as_deref().map(ignore_hash))
            .collect(),
    };
    write_json(&folder.state_file(IGNORE_RECORD), &record, MAX_RECORD_BYTES)
        .map_err(|_| failed())?;
    match replace_shared(&target, old.as_deref(), new.as_bytes()) {
        Ok(true) => Ok(Vec::new()),
        _ => Err(failed()),
    }
}

/// Remove `.ignore` while it is the one that this program wrote.
fn remove_ignore(root: &Root, folder: &LiveFolder) {
    let ours = ignore_record(folder).hashes;
    // One that stays does no harm: the next start takes it over.
    let _ = remove_proven(&root.file(IGNORE), |file| {
        let size = file.metadata()?.len();
        let bytes = mds::read_at_most(file, MAX_FILE_BYTES, size)?;
        Ok(ours.contains(&ignore_hash(&bytes)))
    });
}

/// Write `LIVE.md`, if this program never did in this folder and no file has the name.
fn write_live_md(root: &Root, folder: &LiveFolder) -> Result<(), String> {
    let record = folder.state_file(LIVE_RECORD);
    let done = read_private(&record, MAX_RECORD_BYTES)
        .and_then(|bytes| serde_json::from_slice::<LiveRecord>(&bytes).ok())
        .is_some_and(|done| done.version == RECORD_VERSION && done.identity == folder.identity());
    if done {
        return Ok(());
    }
    let target = root.file(LIVE);
    let failed = || "`LIVE.md` can not be written".to_owned();
    match present(&target) {
        Ok(None) => {
            replace_shared(&target, None, LIVE_TEXT.as_bytes()).map_err(|_| failed())?;
        }
        // Written, and the program stopped before it noted it.
        Ok(Some(text)) if text == LIVE_TEXT.as_bytes() => {}
        _ => return Ok(()),
    }
    let done = LiveRecord {
        version: RECORD_VERSION,
        identity: folder.identity().to_owned(),
    };
    write_json(&record, &done, MAX_RECORD_BYTES).map_err(|_| failed())
}

// ── The running folder ──────────────────────────────────────────────────────

/// What makes the sender of a policy.
pub type Fetchers = Box<dyn Fn(Arc<NetworkPolicy>) -> Result<Fetcher, SetupError> + Send + Sync>;

/// What a host gives a live folder that it starts.
pub struct Setup {
    pub starter: Starter,
    pub clock: Arc<dyn Clock>,
    pub guard: Arc<dyn Guard>,
    pub permits: Arc<Permits>,
    /// The limits of the address of the folder.
    pub address: Limits,
    /// The yes of a run with a list of addresses; `None` for the stored yes.
    pub grant: Option<Grant>,
    pub fetcher: Fetchers,
    pub writer: Options,
    /// The time between two looks.
    pub look_every: Duration,
    /// What makes the watchers; `None` switches the watch off.
    pub watchers: Option<Box<dyn Watchers>>,
    /// The last step of a start. A test puts here a thread that does not start.
    serve: fn(Address, Sources, Limits) -> Result<Server, AddressError>,
}

impl Setup {
    /// The setup of a program with the clocks of the computer and the stored yes.
    pub fn new(
        starter: Starter,
        guard: Arc<dyn Guard>,
        permits: Arc<Permits>,
        fetcher: Fetchers,
    ) -> Self {
        Self {
            starter,
            clock: Arc::new(SystemClock),
            guard,
            permits,
            address: Limits::default(),
            grant: None,
            fetcher,
            writer: Options::default(),
            look_every: LOOK_EVERY,
            watchers: Some(Box::new(SystemWatchers)),
            serve: Address::serve,
        }
    }
}

/// Why a live folder does not start. No page was made.
///
/// The last step, the start of the threads of the address, can fail after the pages: they
/// then get their stop texts.
#[derive(Debug)]
pub enum FolderError {
    /// The folder or its state can not be used; another program may own it.
    State(StateError),
    Values(StartError),
    /// No address can be opened.
    Address(AddressError),
    /// The exclude file of Git can not be written, or Git can not answer.
    Git(String),
}

impl fmt::Display for FolderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::State(error) => error.fmt(f),
            Self::Values(error) => error.fmt(f),
            Self::Address(error) => error.fmt(f),
            Self::Git(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for FolderError {}

impl From<StateError> for FolderError {
    fn from(error: StateError) -> Self {
        Self::State(error)
    }
}

/// The data of `mds status` about one running folder. The errors of the pages are in the
/// snapshot.
#[derive(Debug)]
pub struct Status {
    /// The pages of the templates, without the pages of answers.
    pub pages: Vec<PageSpec>,
    /// Templates that are no page, and pages that were not written, with the reason.
    pub refused: Vec<(String, String)>,
    /// Why not each template was looked at, or is a page.
    pub limit: Option<String>,
    pub kept: Vec<KeptEdit>,
    /// The lines that `.ignore` of a person does not have.
    pub add_to_ignore: Vec<String>,
    /// Faults of the folder itself.
    pub faults: Vec<String>,
    pub watching: Watching,
    /// The live folder is not there, or is another folder: no page is made now.
    pub gone: bool,
    /// The run has a list of addresses, so it does not use the stored yes.
    pub allow_net: bool,
}

/// What a status says besides the writer.
#[derive(Default)]
pub(crate) struct Notes {
    pub(crate) pages: Vec<PageSpec>,
    pub(crate) refused: Vec<(String, String)>,
    pub(crate) limit: Option<String>,
    add_to_ignore: Vec<String>,
    /// Why `.ignore` could not be written, and then `LIVE.md`.
    ignore_fault: Option<String>,
    guide_fault: Option<String>,
    pub(crate) gone: bool,
    /// Not each file that a page read is watched.
    pub(crate) full: bool,
}

impl Notes {
    /// Keep what a write of `.ignore` gave.
    pub(crate) fn ignore(&mut self, written: Result<Vec<String>, String>) {
        (self.add_to_ignore, self.ignore_fault) = match written {
            Ok(missing) => (missing, None),
            Err(why) => (Vec::new(), Some(why)),
        };
    }
}

/// What the status of a folder is made from.
#[derive(Clone)]
struct Report {
    writer: Arc<Writer>,
    notes: Arc<Mutex<Notes>>,
    watching: Arc<Mutex<Watching>>,
    publisher: Arc<Publisher>,
    /// The run has a list of addresses; it holds for the whole run.
    allow_net: bool,
}

impl Report {
    fn status(&self) -> Status {
        let notes = held(&self.notes);
        let (kept, not_written) = match self.writer.report() {
            Ok(report) => (report.kept, report.refused),
            Err(_) => (Vec::new(), Vec::new()),
        };
        let mut refused: Vec<(String, String)> =
            notes.refused.iter().cloned().chain(not_written).collect();
        let over = refused.len().saturating_sub(MAX_REFUSED);
        refused.truncate(MAX_REFUSED);
        if over > 0 {
            refused.push((String::new(), format!("and {over} more")));
        }
        let mut faults = faults(&notes);
        if self.publisher.needs_too_many() {
            faults.push(too_many_values());
        }
        Status {
            pages: notes.pages.clone(),
            refused,
            limit: notes.limit.clone(),
            kept,
            add_to_ignore: notes.add_to_ignore.clone(),
            faults,
            watching: held(&self.watching).clone(),
            gone: notes.gone,
            allow_net: self.allow_net,
        }
    }
}

/// What a status says while the values need more requests than the folder may send.
fn too_many_values() -> String {
    format!(
        "The values of this folder need more than {MAX_REQUESTS} requests in {} minutes, which \
         is the limit. Some values are late. A longer `cache:` helps.",
        WINDOW.as_secs() / 60
    )
}

/// The faults of the folder itself.
fn faults(notes: &Notes) -> Vec<String> {
    let mut faults: Vec<String> = [&notes.ignore_fault, &notes.guide_fault]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    if notes.gone {
        faults.push(MOVED.to_owned());
    }
    if notes.full {
        faults.push(NOT_ALL_WATCHED.to_owned());
    }
    faults
}

/// One live folder that is made current, until [`Running::stop`].
pub struct Running {
    folder: Arc<LiveFolder>,
    root: Root,
    publisher: Arc<Publisher>,
    changes: Changes,
    report: Report,
    server: Server,
    stopped: OnceLock<Vec<String>>,
    /// Freed last: no other program owns the folder while this one can write.
    lock: FolderLock,
}

impl fmt::Debug for Running {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Running").finish_non_exhaustive()
    }
}

/// The folder of a start that wrote `.ignore` and can still fail; its drop removes ours.
struct Unfinished(Option<(Root, Arc<LiveFolder>)>);

impl Drop for Unfinished {
    fn drop(&mut self) {
        if let Some((root, folder)) = &self.0 {
            remove_ignore(root, folder);
        }
    }
}

/// The pages of `pages` and of the records, by name.
pub(crate) fn named_pages(pages: &[PageSpec], writer: &Writer) -> BTreeSet<String> {
    let listed = pages.iter().map(|page| page.name.clone());
    listed
        .chain(writer.recorded().into_iter().map(|(page, _)| page))
        .collect()
}

/// The recorded pages that no template gives, and that are no answer page of one that a
/// template gives.
pub(crate) fn left_over(
    root: &Path,
    pages: &[PageSpec],
    complete: bool,
    writer: &Writer,
) -> Vec<String> {
    let listed: BTreeSet<&str> = pages.iter().map(|page| page.name.as_str()).collect();
    let stays = |name: &str| listed.contains(name) || (!complete && !template_gone(root, name));
    writer
        .recorded()
        .into_iter()
        .filter(|(page, list)| !stays(page) && !list.as_deref().is_some_and(stays))
        .map(|(page, _)| page)
        .collect()
}

impl Running {
    /// Start the live folder `folder`: own it, then make its pages.
    ///
    /// # Errors
    ///
    /// [`FolderError`]; then no page was made, or each page that was made got its stop
    /// text.
    pub fn start_folder(folder: Arc<LiveFolder>, setup: Setup) -> Result<Self, FolderError> {
        let lock = folder.claim(setup.starter)?;
        // Before the policy, which refuses the port of this program.
        let address = Address::open(&folder, &lock).map_err(FolderError::Address)?;
        let root = Root::of(&folder)?;
        let writer = Arc::new(Writer::open(Arc::clone(&folder), setup.writer)?);
        let known = writer
            .recorded()
            .into_iter()
            .map(|(page, _)| page)
            .collect();
        let scan = scan(&root.path, &known);
        writer.set_pages(&scan.pages);
        writer.prepare().map_err(FolderError::Git)?;

        // Taken before the yes is read: a later change then shows.
        let stamp = yes_stamp(&folder);
        let (grant, yes) = match setup.grant {
            Some(grant) => (grant, None),
            // A yes that can not be read now is read again at a look.
            None => match Grant::read(&folder) {
                Ok(grant) => (grant, Some(Some(stamp))),
                Err(_) => (Grant::nothing(), Some(None)),
            },
        };
        let allow_net = grant.has_run_list();
        let mut notes = Notes::default();
        let ignored = named_pages(&scan.pages, &writer);
        notes.ignore(write_ignore(&root, &folder, &ignored));
        // A failure from here on leaves what a stop leaves. The locals drop in reverse
        // order: the looks end first, as their drop waits for them, then the last `Arc`
        // of the publisher writes the stop texts, then our `.ignore` goes, and the lock
        // of the folder is free last.
        let mut unfinished = Unfinished(Some((root.clone(), Arc::clone(&folder))));
        notes.guide_fault = write_live_md(&root, &folder).err();
        // A template that was deleted while nothing ran leaves a record.
        for page in left_over(&root.path, &scan.pages, scan.complete, &writer) {
            // One that can not be removed is tried again by the writer.
            let _ = writer.remove(&page);
        }

        let values = Values::open(Arc::clone(&folder), Arc::clone(&setup.clock), setup.fetcher)
            .map_err(FolderError::Values)?;
        let host = Host {
            clock: Arc::clone(&setup.clock),
            writer: writer.clone(),
            guard: Arc::clone(&setup.guard),
            permits: setup.permits,
            own_port: address.port(),
        };
        let publisher = Publisher::launch(Arc::clone(&folder), values, grant, host)
            .map_err(FolderError::Values)?;
        publisher.set_pages(scan.pages.clone());
        let publisher = Arc::new(publisher);
        notes.pages.clone_from(&scan.pages);
        notes.refused = scan.refused;
        notes.limit = scan.limit;
        let notes = Arc::new(Mutex::new(notes));
        let looker = Looker {
            folder: Arc::clone(&folder),
            root: root.clone(),
            writer: Arc::clone(&writer),
            publisher: Arc::clone(&publisher),
            clock: setup.clock,
            notes: Arc::clone(&notes),
            pages: scan.pages,
            complete: scan.complete,
            files: scan.files,
            yes,
            ignored,
        };
        let changes = Changes::begin_looks(looker, setup.look_every, setup.watchers)
            .map_err(|error| FolderError::Values(StartError::Thread(error)))?;
        let report = Report {
            writer,
            notes,
            watching: changes.watching_now(),
            publisher: Arc::clone(&publisher),
            allow_net,
        };
        let status = report.clone();
        let asked = Arc::clone(&publisher);
        // The publisher is there, so the address takes connections from now on.
        let sources = Sources {
            published: publisher.published(),
            status: Box::new(move || status.status()),
            answers: Box::new(move |page, answers, until| asked.ask_answer(page, answers, until)),
            guard: setup.guard,
        };
        let server =
            (setup.serve)(address, sources, setup.address).map_err(FolderError::Address)?;
        unfinished.0 = None;
        Ok(Self {
            folder,
            root,
            publisher,
            changes,
            report,
            server,
            stopped: OnceLock::new(),
            lock,
        })
    }

    /// Where the readers get the pages of the folder.
    #[must_use]
    pub fn published(&self) -> Arc<Published> {
        self.publisher.published()
    }

    /// Wait until no compile is queued or runs. `false`: not within `limit`.
    #[must_use]
    pub fn settle(&self, limit: Duration) -> bool {
        self.publisher.settle(limit)
    }

    #[must_use]
    pub fn status(&self) -> Status {
        self.report.status()
    }

    /// The connections of the address now, and those that wait for a change.
    #[must_use]
    pub fn address_load(&self) -> Load {
        self.server.load()
    }

    /// What the looks of the folder did so far.
    #[must_use]
    pub fn counts(&self) -> Counts {
        self.changes.counts()
    }

    /// Look at the folder now, and wait at most `limit` for the end of the look.
    #[must_use]
    pub fn look_now(&self, limit: Duration) -> bool {
        self.changes.look_now(limit)
    }

    /// Whether a request to stop names this run.
    #[must_use]
    pub fn stop_asked(&self) -> bool {
        self.folder.stop_asked(&self.lock.owner())
    }

    /// The pages of the templates now, without the pages of answers. Cheaper than a
    /// status.
    #[must_use]
    pub fn template_pages(&self) -> Vec<PageSpec> {
        held(&self.report.notes).pages.clone()
    }

    /// Whether the last look found the live folder not there, or another folder.
    #[must_use]
    pub fn is_gone(&self) -> bool {
        held(&self.report.notes).gone
    }

    /// Whether the stop wrote at least one page; `false` before a stop.
    #[must_use]
    pub fn told_a_page(&self) -> bool {
        self.publisher.told_a_page()
    }

    /// Write the stop texts, and remove `.ignore` if it is ours. Returns the pages that
    /// got no stop text. No compile and no question of Git is waited for without end. A
    /// second call changes nothing.
    pub fn stop(&self) -> Vec<String> {
        self.stopped
            .get_or_init(|| {
                self.changes.stop();
                let failed = self.publisher.stop();
                // After the stop texts, so that a reader that waits reads one.
                self.server.stop();
                remove_ignore(&self.root, &self.folder);
                failed
            })
            .clone()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::sync::Weak;
    use std::time::Instant;

    use super::*;
    use crate::snapshot::Waited;
    use crate::state::StateFolder;

    /// The longest wait of the test.
    const LIMIT: Duration = Duration::from_secs(8);

    thread_local! {
        /// The pages of the start that failed, while something holds them.
        static SHOWN: RefCell<Option<Weak<Published>>> = const { RefCell::new(None) };
    }

    struct Plain;

    impl Guard for Plain {
        fn run(&self, _: &str, compile: &mut dyn FnMut()) -> bool {
            compile();
            false
        }
    }

    /// The thread of the address does not start, once the page is there.
    fn no_thread(_: Address, sources: Sources, _: Limits) -> Result<Server, AddressError> {
        let until = Instant::now() + LIMIT;
        let first = sources.published.wait("a", None, until);
        assert!(matches!(first, Waited::Changed(_)), "{first:?}");
        SHOWN.with(|shown| *shown.borrow_mut() = Some(Arc::downgrade(&sources.published)));
        Err(AddressError("a thread does not start".to_owned()))
    }

    fn setup(guard: Arc<dyn Guard>) -> Setup {
        let fetcher: Fetchers = Box::new(|policy| Fetcher::new(policy, &[]));
        let mut setup = Setup::new(Starter::Window, guard, Permits::new(), fetcher);
        setup.watchers = None;
        setup
    }

    #[test]
    fn a_start_that_fails_at_its_last_step_leaves_what_a_stop_leaves() {
        let temp = tempfile::tempdir().unwrap();
        let notes = temp.path().join("notes");
        fs::create_dir_all(notes.join(TEMPLATES)).unwrap();
        fs::write(notes.join(TEMPLATES).join("a.mds"), "page a\n").unwrap();
        let base = temp.path().join("base");
        fs::create_dir(&base).unwrap();
        let state = StateFolder::open(|name| {
            matches!(name, "HOME" | "XDG_STATE_HOME" | "LOCALAPPDATA").then(|| base.clone().into())
        })
        .unwrap();
        let folder = Arc::new(state.live(&notes).unwrap());
        let guard: Arc<dyn Guard> = Arc::new(Plain);
        let mut failing = setup(Arc::clone(&guard));
        failing.serve = no_thread;

        let failed = Running::start_folder(Arc::clone(&folder), failing);

        assert!(matches!(failed, Err(FolderError::Address(_))), "{failed:?}");
        // The publisher and the looks are gone, and with them their threads.
        let shown = SHOWN.with(|shown| shown.borrow_mut().take()).unwrap();
        assert!(shown.upgrade().is_none(), "the publisher runs");
        let page = fs::read_to_string(notes.join("a.md")).unwrap();
        assert!(page.contains("NOT LIVE since"), "{page}");
        assert!(!notes.join(IGNORE).exists(), "our `.ignore` stays");
        // A compile thread ends on its own, and then holds the guard no more.
        let until = Instant::now() + LIMIT;
        while Arc::strong_count(&guard) > 1 {
            assert!(Instant::now() < until, "a thread of the folder still runs");
            std::thread::sleep(Duration::from_millis(5));
        }
        // The folder is free at once.
        Running::start_folder(folder, setup(guard)).unwrap().stop();
    }
}
