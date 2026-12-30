//! One moment for every face of a live folder: the bytes of one revision, and what a
//! reader sees.
//!
//! [`Files`] reads each file and each folder list from the disk one time, and then gives
//! the kept bytes, so each compile of one revision sees the same files. The path rules
//! stay those of [`NativeFs`]. A change of files makes a new [`Files`] without them.
//!
//! A [`Snapshot`] does not change after it is made. A reader takes one from
//! [`Published`], so all that it reads is from one revision.
//!
//! No thread holds two locks of this module at one time, but one: the lock of one file is
//! held while the file is read, and the lock of the file map is taken before it and freed.
//!
//! No `Debug` shows the text of a file or of a page.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Instant, SystemTime};

use mds::{CompileResult, Date, DirEntry, FileSystem, MdsError, NativeFs};

use crate::page::State;
use crate::publisher::Answered;
use crate::question::Question;
use crate::refresh::Clock;
use crate::repo::FileStamp;
use crate::text::safe_inline;

/// The most bytes that one [`Files`] keeps.
pub const MAX_KEPT_BYTES: u64 = 256 * 1024 * 1024;

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

// ── The files of one revision ───────────────────────────────────────────────

/// A file that was read.
#[derive(Clone)]
struct Text {
    text: Arc<str>,
    /// The clock before the read.
    read_at: SystemTime,
}

type Slot = Arc<Mutex<Option<Text>>>;

/// A module and a data file have other rules of the file system.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Module,
    Data,
}

#[derive(Default)]
struct Map {
    texts: HashMap<(Kind, String), Slot>,
    lists: HashMap<String, Arc<Vec<DirEntry>>>,
    /// The key of each listed file that was read, by folder and name.
    listed: HashMap<(String, String), String>,
    /// One [`NativeFs`] for the pages of each folder: its project root is from the
    /// first page that it resolves.
    realms: HashMap<PathBuf, Arc<Realm>>,
}

struct Realm {
    fs: NativeFs,
    /// The folders that `fs` listed itself, so it can read their files.
    listed: Mutex<HashSet<String>>,
}

struct Kept {
    root: PathBuf,
    clock: Arc<dyn Clock>,
    limit: u64,
    bytes: AtomicU64,
    map: Mutex<Map>,
    live: LivePages,
    watched: Arc<Watched>,
}

/// The pages of the folder, each under its name in small letters: no compile reads the file
/// of one.
type LivePages = Arc<Mutex<HashMap<String, String>>>;

// ── What a compile read or looked for ───────────────────────────────────────

/// The most files and folders that are watched.
pub const MAX_WATCHED: usize = 40_000;

/// Each file and folder that a compile read or looked for, as it was before that.
/// All revisions of the files of one folder share it.
#[derive(Default)]
pub struct Watched {
    /// `None`: two reads found two states, so one compile has old text.
    files: Mutex<HashMap<PathBuf, Option<FileStamp>>>,
    reads: AtomicU64,
    full: AtomicBool,
}

impl Watched {
    fn note(&self, path: &Path, stamp: FileStamp) {
        let mut files = held(&self.files);
        let room = files.len() < MAX_WATCHED;
        match files.get_mut(path) {
            Some(known) => {
                if known.as_ref() != Some(&stamp) {
                    *known = None;
                }
            }
            None if room => {
                files.insert(path.to_owned(), Some(stamp));
            }
            None => self.full.store(true, Ordering::SeqCst),
        }
    }

    /// Note the file `path` as it is now, for a compile that is not made now.
    pub(crate) fn note_now(&self, path: &Path) {
        self.note(path, FileStamp::of(path));
    }

    /// Each noted path with its state; `None` when it has to be read again anyway.
    #[must_use]
    pub fn list(&self) -> Vec<(PathBuf, Option<FileStamp>)> {
        let files = held(&self.files);
        files
            .iter()
            .map(|(path, stamp)| (path.clone(), stamp.clone()))
            .collect()
    }

    /// Forget `paths`, which changed: the compile that reads one notes it again.
    pub fn forget<'a>(&self, paths: impl IntoIterator<Item = &'a PathBuf>) {
        let mut files = held(&self.files);
        for path in paths {
            files.remove(path);
        }
    }

    /// How many times the content of a file was read from the disk.
    #[must_use]
    pub fn reads(&self) -> u64 {
        self.reads.load(Ordering::SeqCst)
    }

    /// Whether a file was not noted, because [`MAX_WATCHED`] files are.
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.full.load(Ordering::SeqCst)
    }
}

// ── The files of one revision ───────────────────────────────────────────────

/// The files of one revision of the live folder `root`. A clone shares what was read.
#[derive(Clone)]
pub struct Files(Arc<Kept>);

impl fmt::Debug for Files {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Files")
            .field("bytes", &self.0.bytes.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

fn over_limit(limit: u64) -> MdsError {
    MdsError::ResourceLimit {
        message: format!("the files of this folder are over the {limit} bytes that are kept"),
    }
}

impl Files {
    #[must_use]
    pub fn new(root: &Path, clock: Arc<dyn Clock>) -> Self {
        Self::with_limit(root, clock, MAX_KEPT_BYTES)
    }

    /// [`Files::new`] with another limit of the kept bytes.
    #[must_use]
    pub fn with_limit(root: &Path, clock: Arc<dyn Clock>, limit: u64) -> Self {
        Self(Arc::new(Kept {
            root: root.to_owned(),
            clock,
            limit,
            bytes: AtomicU64::new(0),
            map: Mutex::default(),
            live: Arc::default(),
            watched: Arc::default(),
        }))
    }

    /// The file system of a compile of the page whose template is `entry`.
    ///
    /// # Errors
    ///
    /// The live folder is not a directory now.
    pub fn page(&self, entry: &Path) -> Result<PageFiles, MdsError> {
        let folder = entry.parent().unwrap_or(&self.0.root).to_owned();
        let known = held(&self.0.map).realms.get(&folder).cloned();
        let realm = match known {
            Some(realm) => realm,
            None => {
                let realm = Arc::new(Realm {
                    fs: NativeFs::new().with_default_root(&self.0.root)?,
                    listed: Mutex::default(),
                });
                Arc::clone(held(&self.0.map).realms.entry(folder).or_insert(realm))
            }
        };
        Ok(PageFiles {
            files: self.clone(),
            realm,
            noted: None,
        })
    }

    /// [`Files::page`], which also puts into `noted` each file and folder that the page
    /// reads.
    pub(crate) fn page_noting(&self, entry: &Path, noted: &Noted) -> Result<PageFiles, MdsError> {
        let mut page = self.page(entry)?;
        page.noted = Some(Arc::clone(noted));
        Ok(page)
    }

    /// The next files: all that was read, but not the files `changed`, the files below
    /// them and the lists of their folders. A compile with the old files keeps them.
    #[must_use]
    pub fn without(&self, changed: &[PathBuf]) -> Self {
        let gone = |key: &str| changed.iter().any(|path| Path::new(key).starts_with(path));
        let list_gone = |folder: &str| {
            gone(folder)
                || changed
                    .iter()
                    .any(|path| path.parent() == Some(Path::new(folder)))
        };
        let next = Self(Arc::new(Kept {
            root: self.0.root.clone(),
            clock: Arc::clone(&self.0.clock),
            limit: self.0.limit,
            bytes: AtomicU64::new(0),
            map: Mutex::default(),
            live: Arc::clone(&self.0.live),
            watched: Arc::clone(&self.0.watched),
        }));
        {
            let old = held(&self.0.map);
            let mut map = held(&next.0.map);
            for (name, slot) in old.texts.iter().filter(|((_, key), _)| !gone(key)) {
                // A file that an old compile reads now is not taken: its slot is empty.
                let Ok(text) = slot.try_lock().map(|text| text.clone()) else {
                    continue;
                };
                if let Some(text) = text {
                    next.0
                        .bytes
                        .fetch_add(text.text.len() as u64, Ordering::SeqCst);
                    map.texts
                        .insert(name.clone(), Arc::new(Mutex::new(Some(text))));
                }
            }
            map.lists = old
                .lists
                .iter()
                .filter(|(folder, _)| !list_gone(folder))
                .map(|(folder, list)| (folder.clone(), Arc::clone(list)))
                .collect();
            map.listed = old
                .listed
                .iter()
                .filter(|(_, key)| !gone(key))
                .map(|(name, key)| (name.clone(), key.clone()))
                .collect();
        }
        next
    }

    /// The pages of the folder are `pages` from now on. No compile of these files or of
    /// the next ones reads the file of one of them.
    pub(crate) fn set_live<'a>(&self, pages: impl Iterator<Item = &'a String>) {
        *held(&self.0.live) = pages
            .map(|page| (page.to_lowercase(), page.clone()))
            .collect();
    }

    /// The name of the live page whose file is `path`.
    fn live_page(&self, path: &Path) -> Option<String> {
        let below = lexical(path);
        let below = below.strip_prefix(&self.0.root).ok()?;
        if !below.extension()?.eq_ignore_ascii_case("md") {
            return None;
        }
        let name = below.with_extension("");
        let parts: Vec<_> = name.iter().map(|part| part.to_string_lossy()).collect();
        let name = parts.join("/");
        held(&self.0.live)
            .contains_key(&name.to_lowercase())
            .then_some(name)
    }

    /// The first live page whose file is below the folder `folder`.
    fn live_page_below(&self, folder: &Path) -> Option<String> {
        let small = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
        let (folder, root) = (small(&lexical(folder)), small(&self.0.root));
        held(&self.0.live)
            .iter()
            .filter(|(name, _)| root.join(format!("{name}.md")).starts_with(&folder))
            .map(|(_, name)| name)
            .min()
            .cloned()
    }

    /// What these files and the next ones noted.
    #[must_use]
    pub fn watched(&self) -> Arc<Watched> {
        Arc::clone(&self.0.watched)
    }

    /// The next files, with nothing that was read.
    #[must_use]
    pub(crate) fn forgotten(&self) -> Self {
        self.without(std::slice::from_ref(&self.0.root))
    }

    /// When the file `key` was read first; `None` for a file that was not read.
    #[must_use]
    pub fn read_at(&self, key: &str) -> Option<SystemTime> {
        let slots: Vec<Slot> = {
            let map = held(&self.0.map);
            [Kind::Module, Kind::Data]
                .into_iter()
                .filter_map(|kind| map.texts.get(&(kind, key.to_owned())).cloned())
                .collect()
        };
        slots
            .iter()
            .filter_map(|slot| held(slot).as_ref().map(|text| text.read_at))
            .min()
    }

    /// The kept text of `key`, or what `read` gives, which is kept from then on. The
    /// limit is checked with the size of the file before the read.
    fn text(
        &self,
        kind: Kind,
        key: &str,
        read: impl FnOnce() -> Result<String, MdsError>,
    ) -> Result<String, MdsError> {
        let name = (kind, key.to_owned());
        let slot = Arc::clone(held(&self.0.map).texts.entry(name).or_default());
        let mut kept = held(&slot);
        if let Some(text) = kept.as_ref() {
            return Ok(text.text.to_string());
        }
        // Noted before the read: a later change then shows.
        let stamp = FileStamp::of(Path::new(key));
        let size = stamp.bytes().unwrap_or(0);
        self.0.watched.note(Path::new(key), stamp);
        self.0.watched.reads.fetch_add(1, Ordering::SeqCst);
        let limit = self.0.limit;
        if self.0.bytes.load(Ordering::SeqCst).saturating_add(size) > limit {
            return Err(over_limit(limit));
        }
        let read_at = self.0.clock.wall();
        let text = read()?;
        let length = text.len() as u64;
        // The file can grow between the two, and other compiles read at the same time.
        if self.0.bytes.fetch_add(length, Ordering::SeqCst) + length > limit {
            self.0.bytes.fetch_sub(length, Ordering::SeqCst);
            return Err(over_limit(limit));
        }
        *kept = Some(Text {
            text: text.as_str().into(),
            read_at,
        });
        Ok(text)
    }
}

/// What one compile read or looked for. A page keeps that of its last round: a change of
/// one of these can give another result, and a change of no other path can.
#[derive(Default)]
pub(crate) struct Sights {
    /// The keys of the files that it read and of the folders that it listed.
    pub(crate) read: BTreeSet<String>,
    /// The files and folders that it looked for and did not get.
    missed: BTreeSet<PathBuf>,
    /// The folders that it listed: a new entry of one counts too.
    folders: BTreeSet<PathBuf>,
}

impl Sights {
    /// Add the paths that the result of a complete compile names.
    pub(crate) fn add_result(&mut self, result: &CompileResult) {
        self.read.extend(result.dependencies.iter().cloned());
        self.missed
            .extend(result.watch_paths.iter().map(PathBuf::from));
        let folders = result.dependency_dirs.iter();
        self.folders
            .extend(folders.map(|folder| PathBuf::from(folder.path())));
    }

    /// Whether a change of `path` counts: it is one of the files, or a folder above one,
    /// or an entry of a listed folder.
    pub(crate) fn sees(&self, path: &Path) -> bool {
        self.read.iter().any(|key| Path::new(key).starts_with(path))
            || self.missed.iter().any(|missed| missed.starts_with(path))
            || self
                .folders
                .iter()
                .any(|folder| path.parent() == Some(folder.as_path()) || folder.starts_with(path))
    }

    /// Each path, to read the files again.
    pub(crate) fn paths(&self) -> Vec<PathBuf> {
        let read = self.read.iter().map(PathBuf::from);
        read.chain(self.folders.iter().cloned()).collect()
    }
}

/// Where the file system of a page notes what its compile reads.
pub(crate) type Noted = Arc<Mutex<Sights>>;

/// The file system of one page: the rules of [`NativeFs`], the bytes of [`Files`].
pub struct PageFiles {
    files: Files,
    realm: Arc<Realm>,
    noted: Option<Noted>,
}

impl PageFiles {
    /// Refuse the file `path` of a live page: its text is made, and never a source.
    fn bar(&self, path: &Path) -> Result<(), MdsError> {
        self.barred(path, self.files.live_page(path))
    }

    /// The error of a compile that would read the live page `live` at `path`. A change
    /// there can end the error, so the path is watched and noted as one that is missing.
    fn barred(&self, path: &Path, live: Option<String>) -> Result<(), MdsError> {
        refused(live).inspect_err(|_| {
            let path = lexical(path);
            self.files.0.watched.note_now(&path);
            self.miss(&path);
        })
    }

    /// Run `find_key`, and note `path` when it fails: it can be there later.
    fn looked_for(
        &self,
        path: &Path,
        find_key: impl FnOnce() -> Result<String, MdsError>,
    ) -> Result<String, MdsError> {
        let path = lexical(path);
        let stamp = FileStamp::of(&path);
        find_key().inspect_err(|_| {
            self.files.0.watched.note(&path, stamp);
            self.miss(&path);
        })
    }

    fn note(&self, key: &str) {
        if let Some(noted) = &self.noted {
            held(noted).read.insert(key.to_owned());
        }
    }

    fn miss(&self, path: &Path) {
        if let Some(noted) = &self.noted {
            held(noted).missed.insert(path.to_owned());
        }
    }
}

impl FileSystem for PageFiles {
    fn resolve_entry(&self, path: &str) -> Result<String, MdsError> {
        self.realm.fs.resolve_entry(path)
    }

    fn normalize_in_dir(&self, dir: &str, relative: &str) -> Result<String, MdsError> {
        self.bar(&Path::new(dir).join(relative))?;
        self.looked_for(&Path::new(dir).join(relative), || {
            self.realm.fs.normalize_in_dir(dir, relative)
        })
    }

    fn parent_dir(&self, key: &str) -> String {
        self.realm.fs.parent_dir(key)
    }

    fn read(&self, key: &str) -> Result<String, MdsError> {
        self.bar(Path::new(key))?;
        self.note(key);
        self.files
            .text(Kind::Module, key, || self.realm.fs.read(key))
    }

    fn read_data(&self, key: &str) -> Result<String, MdsError> {
        self.bar(Path::new(key))?;
        self.note(key);
        self.files
            .text(Kind::Data, key, || self.realm.fs.read_data(key))
    }

    fn normalize_list_dir(&self, dir: &str, relative: &str) -> Result<String, MdsError> {
        // A collection reads each page below its folder.
        let folder = Path::new(dir).join(relative);
        self.barred(&folder, self.files.live_page_below(&folder))?;
        self.looked_for(&Path::new(dir).join(relative), || {
            self.realm.fs.normalize_list_dir(dir, relative)
        })
    }

    fn normalize_bundle_root(&self, dir: &str, relative: &str) -> Result<String, MdsError> {
        self.realm.fs.normalize_bundle_root(dir, relative)
    }

    fn list_dir(&self, dir: &str, max_entries: usize) -> Result<Vec<DirEntry>, MdsError> {
        self.note(dir);
        if let Some(noted) = &self.noted {
            held(noted).folders.insert(PathBuf::from(dir));
        }
        let listed_here = held(&self.realm.listed).contains(dir);
        let kept = held(&self.files.0.map).lists.get(dir).cloned();
        if let Some(list) = kept.filter(|list| listed_here && list.len() <= max_entries) {
            return Ok(list.to_vec());
        }
        let stamp = FileStamp::of(Path::new(dir));
        self.files.0.watched.note(Path::new(dir), stamp);
        // The file system must list a folder itself before it reads a file of it.
        let list = self.realm.fs.list_dir(dir, max_entries)?;
        held(&self.realm.listed).insert(dir.to_owned());
        let mut map = held(&self.files.0.map);
        let kept = map
            .lists
            .entry(dir.to_owned())
            .or_insert_with(|| Arc::new(list.clone()));
        Ok(if kept.len() <= max_entries {
            kept.to_vec()
        } else {
            list
        })
    }

    fn read_listed(&self, dir: &str, name: &str) -> Result<(String, String), MdsError> {
        self.bar(&Path::new(dir).join(name))?;
        let file = (dir.to_owned(), name.to_owned());
        let known = held(&self.files.0.map).listed.get(&file).cloned();
        if let Some(key) = known {
            self.note(&key);
            let text = self.files.text(Kind::Module, &key, || {
                self.realm.fs.read_listed(dir, name).map(|(_, text)| text)
            })?;
            return Ok((key, text));
        }
        let stamp = FileStamp::of(&Path::new(dir).join(name));
        let (key, text) = self.realm.fs.read_listed(dir, name)?;
        self.files.0.watched.note(Path::new(&key), stamp);
        let text = self.files.text(Kind::Module, &key, || Ok(text))?;
        self.note(&key);
        held(&self.files.0.map).listed.insert(file, key.clone());
        Ok((key, text))
    }

    fn verify_listed(&self, dir: &str, name: &str) -> Result<String, MdsError> {
        self.realm.fs.verify_listed(dir, name)
    }

    fn is_markdown(&self, key: &str) -> bool {
        self.realm.fs.is_markdown(key)
    }

    fn anchor_base_dir(&self, dir: &str) -> Result<String, MdsError> {
        self.realm.fs.anchor_base_dir(dir)
    }

    fn source_root(&self) -> Option<String> {
        self.realm.fs.source_root()
    }
}

/// The error of a compile that would read the live page `live`.
fn refused(live: Option<String>) -> Result<(), MdsError> {
    let Some(name) = live else {
        return Ok(());
    };
    let name = safe_inline(&name);
    Err(MdsError::Io {
        message: format!(
            "`{name}.md` is a live page of this folder, and a template can not use a live page"
        ),
    })
}

/// `path` with no `.` and no `..`, by its text alone.
fn lexical(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            part => clean.push(part),
        }
    }
    clean
}

// ── What a reader sees ──────────────────────────────────────────────────────

/// The text of a page as the writer took it.
#[derive(Clone)]
pub struct Shown {
    pub text: Arc<str>,
    pub state: State,
    /// Until when the text is good; only a page that decides has one.
    pub end: Option<SystemTime>,
    pub version: String,
    /// The revision that made it.
    pub revision: u64,
}

/// The title of a page with questions, and its questions.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Asks {
    pub title: String,
    pub questions: Vec<Question>,
}

/// One page of a [`Snapshot`].
#[derive(Clone)]
pub struct PageView {
    pub name: String,
    /// `None`: the page was never written.
    pub shown: Option<Shown>,
    /// What a reader gets of a page that has no file because it can never have a text:
    /// why, and a version that a wait can have seen. For status it was never written.
    pub no_file: Option<Shown>,
    /// Why the page is not current, for status. It holds no page text.
    pub error: Option<String>,
    /// For the page of one answer: the page with the list of its question.
    pub of_list: Option<String>,
    /// What a reader that must answer is told, for a page with questions; also for an
    /// answer whose name left its list.
    pub asks: Option<Arc<Asks>>,
}

impl PageView {
    /// What a reader gets of the page.
    pub(crate) fn told(&self) -> Option<&Shown> {
        self.shown.as_ref().or(self.no_file.as_ref())
    }

    #[must_use]
    pub fn version(&self) -> Option<&str> {
        self.told().map(|shown| shown.version.as_str())
    }
}

impl fmt::Debug for PageView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = self.shown.as_ref();
        f.debug_struct("PageView")
            .field("name", &self.name)
            .field("version", &shown.map(|shown| &shown.version))
            .field("end", &shown.and_then(|shown| shown.end))
            .field("revision", &shown.map(|shown| shown.revision))
            .field("error", &self.error.is_some())
            .finish_non_exhaustive()
    }
}

/// The pages of one revision.
#[derive(Debug)]
pub struct Snapshot {
    revision: u64,
    day: Option<Date>,
    pages: BTreeMap<String, Arc<PageView>>,
    /// The answers on demand, by their keys. They are in no list of pages, and each
    /// view has the name of the page that was asked.
    answers: BTreeMap<String, Arc<PageView>>,
}

impl Snapshot {
    /// `revision` 0 is the one before the first list of pages.
    #[must_use]
    pub fn new(
        revision: u64,
        day: Option<Date>,
        pages: impl IntoIterator<Item = PageView>,
    ) -> Self {
        Self::of(
            revision,
            day,
            pages
                .into_iter()
                .map(|page| (page.name.clone(), Arc::new(page)))
                .collect(),
            BTreeMap::new(),
        )
    }

    pub(crate) fn of(
        revision: u64,
        day: Option<Date>,
        pages: BTreeMap<String, Arc<PageView>>,
        answers: BTreeMap<String, Arc<PageView>>,
    ) -> Self {
        Self {
            revision,
            day,
            pages,
            answers,
        }
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The UTC day of the revision.
    #[must_use]
    pub fn day(&self) -> Option<Date> {
        self.day
    }

    #[must_use]
    pub fn page(&self, name: &str) -> Option<&Arc<PageView>> {
        self.pages.get(name)
    }

    /// The answer on demand with the key `key`.
    #[must_use]
    pub fn answer(&self, key: &str) -> Option<&Arc<PageView>> {
        self.answers.get(key)
    }

    /// The view of what the publisher answered to a reader.
    #[must_use]
    pub fn answered(&self, answered: &Answered) -> Option<&Arc<PageView>> {
        if answered.is_on_demand() {
            self.answer(answered.name())
        } else {
            self.page(answered.name())
        }
    }

    /// The pages in the order of their names.
    pub fn pages(&self) -> impl Iterator<Item = &Arc<PageView>> {
        self.pages.values()
    }
}

/// How a wait ended.
#[derive(Debug)]
pub enum Waited {
    /// The page has another version than the seen one.
    Changed(Arc<PageView>),
    /// The deadline came first.
    Same,
    /// The folder has no page of this name.
    Gone,
    /// The publisher stopped.
    Ended,
}

struct Switch {
    snapshot: Arc<Snapshot>,
    ended: bool,
}

/// The place of the snapshot of now.
pub struct Published {
    switch: Mutex<Switch>,
    switched: Condvar,
}

impl fmt::Debug for Published {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Published").finish_non_exhaustive()
    }
}

impl Default for Published {
    fn default() -> Self {
        Self::new()
    }
}

impl Published {
    #[must_use]
    pub fn new() -> Self {
        Self {
            switch: Mutex::new(Switch {
                snapshot: Arc::new(Snapshot::new(0, None, [])),
                ended: false,
            }),
            switched: Condvar::new(),
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> Arc<Snapshot> {
        Arc::clone(&held(&self.switch).snapshot)
    }

    /// Show `snapshot` from now on, and wake each waiter to look at it.
    pub fn switch(&self, snapshot: Snapshot) {
        held(&self.switch).snapshot = Arc::new(snapshot);
        self.switched.notify_all();
    }

    /// No snapshot comes after the one of now.
    pub fn end(&self) {
        held(&self.switch).ended = true;
        self.switched.notify_all();
    }

    /// Wait until the first list of pages is shown, at most until `deadline`. `false`:
    /// it did not come.
    #[must_use]
    pub fn wait_listed(&self, deadline: Instant) -> bool {
        let left = deadline.saturating_duration_since(Instant::now());
        let switch = self
            .switched
            .wait_timeout_while(held(&self.switch), left, |switch| {
                switch.snapshot.revision == 0 && !switch.ended
            })
            .unwrap_or_else(PoisonError::into_inner)
            .0;
        switch.snapshot.revision > 0
    }

    /// Wait until the version of the page `page` is not `seen`, at most until
    /// `deadline`. `seen` is `None` for a reader that saw no text. The check and the
    /// start of the wait are under the lock of the switch, so no wake is lost.
    #[must_use]
    pub fn wait(&self, page: &str, seen: Option<&str>, deadline: Instant) -> Waited {
        self.wait_for(|snapshot| snapshot.page(page), |_| false, seen, deadline)
    }

    /// [`Published::wait`] for what the publisher answered to a reader. An answer on
    /// demand with an error and no text is given at once: its compile can not start, so
    /// no text comes while the reader waits.
    #[must_use]
    pub fn wait_answer(
        &self,
        answered: &Answered,
        seen: Option<&str>,
        deadline: Instant,
    ) -> Waited {
        let on_demand = answered.is_on_demand();
        self.wait_for(
            |snapshot| snapshot.answered(answered),
            |view| on_demand && view.shown.is_none() && view.error.is_some(),
            seen,
            deadline,
        )
    }

    fn wait_for(
        &self,
        view_of: impl for<'a> Fn(&'a Snapshot) -> Option<&'a Arc<PageView>>,
        is_final: impl Fn(&PageView) -> bool,
        seen: Option<&str>,
        deadline: Instant,
    ) -> Waited {
        let mut switch = held(&self.switch);
        // Each pass waits for a switch or ends; the deadline ends the loop.
        loop {
            match view_of(&switch.snapshot) {
                Some(view) if view.version() != seen || is_final(view) => {
                    return Waited::Changed(Arc::clone(view));
                }
                None if switch.snapshot.revision > 0 => return Waited::Gone,
                _ => {}
            }
            if switch.ended {
                return Waited::Ended;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Waited::Same;
            }
            switch = self
                .switched
                .wait_timeout(switch, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}
