//! The values of one live folder: for each request identity the last good answer, its
//! times and the pages that use it.
//!
//! A value on disk is one private file of the subfolder of the folder, named by its
//! request identity, replaced through [`crate::write`] with no sync. It is one line of
//! JSON and then the body. A file that is damaged, cut, of another name or format, too
//! large or not private is no value, and never an error that stops the folder. A value in
//! memory only is in no file and no file name: the caller says which answers are such
//! ([`Keep`]).
//!
//! A folder holds at most [`MAX_VALUES`] values and [`MAX_VALUE_BYTES`] of answers, those
//! in memory included. A value that no page uses goes first. A value in use never goes
//! for a new one: the new one is refused.
//!
//! No error and no `Debug` shows a body, a header value, an `etag` or a request identity.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::Read as _;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mds::{BadAnswer, CacheRule, DeclaredCache, Origin, RequestId, Response, MAX_RESPONSE_BYTES};
use serde::{Deserialize, Serialize};

use crate::state::{read_private, Dir, LiveFolder, StateError};
use crate::write::{remove_proven, replace_private_unsynced};

/// The most values of a folder.
pub const MAX_VALUES: usize = 500;
/// The most bytes of the answers of a folder: bodies, header names and values and `etag`s.
pub const MAX_VALUE_BYTES: u64 = 256 * 1024 * 1024;
/// The lifetime of a value whose entry writes no `cache`.
pub const DEFAULT_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// The shortest lifetime of a value of a live page.
pub const MIN_LIFETIME: Duration = Duration::from_secs(5);
/// The most users of the values of a folder.
pub const MAX_USERS: usize = 4096;
/// The most values that all answers on demand of one folder use.
pub const MAX_DEMAND_VALUES: usize = 100;
/// The first character of the user of an answer on demand. No page name has it.
pub(crate) const DEMAND_MARK: char = '?';

/// Whether `user` is an answer on demand, and not a page of a file.
pub(crate) fn is_demand(user: &str) -> bool {
    user.starts_with(DEMAND_MARK)
}

/// The format of the file of a value.
const VERSION: u32 = 1;
/// The longest first line of the file of a value.
const MAX_LINE_BYTES: u64 = 128 * 1024;
/// The largest file of a value that is read.
const MAX_FILE_BYTES: u64 = MAX_LINE_BYTES + MAX_RESPONSE_BYTES;
/// The most names of the folder of the values that a start reads.
const MAX_NAMES: usize = 4096;

/// Why the `cache:` of a request is not one of a live page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheRefused {
    /// `cache: off`: a live page shows a kept value.
    Off,
    /// Less than [`MIN_LIFETIME`].
    TooShort,
}

impl fmt::Display for CacheRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => f.write_str("A live page can not use `cache: off`."),
            Self::TooShort => write!(
                f,
                "A live page can not use a `cache` of less than {} seconds.",
                MIN_LIFETIME.as_secs()
            ),
        }
    }
}

/// How long a value is good for the entries that declare `declared`; `None`: it has no
/// end. The shortest one counts, and no key means [`DEFAULT_LIFETIME`].
///
/// # Errors
///
/// [`CacheRefused`].
pub fn lifetime(declared: DeclaredCache) -> Result<Option<Duration>, CacheRefused> {
    let written = match declared.rule {
        None | Some(CacheRule::Forever) => None,
        Some(CacheRule::Ttl(ttl)) if ttl >= MIN_LIFETIME => Some(ttl),
        Some(CacheRule::Ttl(_)) => return Err(CacheRefused::TooShort),
        // `off`, and a rule that this version does not know.
        Some(_) => return Err(CacheRefused::Off),
    };
    Ok(if declared.unset || declared.rule.is_none() {
        Some(written.map_or(DEFAULT_LIFETIME, |ttl| ttl.min(DEFAULT_LIFETIME)))
    } else {
        written
    })
}

/// The limit that a new value or answer is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Full {
    /// [`MAX_VALUES`], each in use.
    Values,
    /// [`MAX_VALUE_BYTES`], with the values in use.
    Bytes,
    /// [`MAX_USERS`].
    Users,
    /// [`MAX_DEMAND_VALUES`], in use by answers on demand.
    Answers,
}

impl fmt::Display for Full {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Values => write!(f, "The pages of this folder use {MAX_VALUES} values."),
            Self::Bytes => write!(
                f,
                "The values of this folder take {} MiB.",
                MAX_VALUE_BYTES / 1024 / 1024
            ),
            Self::Users => write!(f, "More than {MAX_USERS} pages use values."),
            Self::Answers => write!(
                f,
                "The answers on demand of this folder use {MAX_DEMAND_VALUES} values."
            ),
        }
    }
}

/// Where an answer may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// In memory and in a private file, so that a restart has it.
    Disk,
    /// In memory only.
    Memory,
}

/// One good answer and its times, by the clock of the computer: a sleep counts. The order
/// numbers count the checks of the folder: they keep the order of the checks also when the
/// clock goes back.
#[derive(Clone)]
pub struct Answer {
    pub response: Response,
    /// The moment before the send that gave the answer.
    pub fetched: SystemTime,
    /// The moment before the last send that found the answer good.
    pub checked: SystemTime,
    /// When the last check was, among the checks of the folder.
    pub order: u64,
    /// For a redirect: the order number since which it names the address that it names
    /// now.
    pub turned: u64,
    pub etag: Option<Vec<u8>>,
}

impl fmt::Debug for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Answer")
            .field("response", &self.response)
            .field("fetched", &self.fetched)
            .field("checked", &self.checked)
            .field("etag", &self.etag.is_some())
            .finish_non_exhaustive()
    }
}

/// Why the last try to make a value fresh gave no new answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The answer can not be read, or there is none.
    Answer(BadAnswer),
    /// The new answer does not fit the folder.
    Full(Full),
    /// The send stopped with a fault of this program.
    Panic,
    /// The yes of the folder could not be read, so no send went or its answer is not
    /// kept.
    Unread,
    /// The window of the folder has no room, so no send went.
    Window,
}

impl Fault {
    /// Whether the folder did not ask for the value: its source is not at fault.
    pub(crate) fn not_asked(self) -> bool {
        matches!(self, Self::Unread | Self::Window)
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Answer(BadAnswer::Transport(_)) => f.write_str("the server gave no answer"),
            Self::Answer(BadAnswer::Status(status)) => {
                write!(f, "the server answered with HTTP status {status}")
            }
            Self::Answer(BadAnswer::Redirect) => {
                f.write_str("the server sent a redirect that is not followed")
            }
            Self::Answer(BadAnswer::Secret) => {
                f.write_str("the answer holds a secret of this computer")
            }
            Self::Answer(_) => f.write_str("the answer can not be read"),
            Self::Full(full) => full.fmt(f),
            Self::Panic => f.write_str("the send stopped with a fault of this program"),
            Self::Unread => f.write_str("the yes or a secret of this folder can not be read now"),
            Self::Window => f.write_str("the folder sent too many requests"),
        }
    }
}

/// The fault of a value and when a send of it may go again.
#[derive(Clone)]
pub(crate) struct Trouble {
    pub(crate) fault: Fault,
    /// Where a redirect that is not followed points to: the origin alone.
    pub(crate) points_to: Option<Origin>,
    /// Faults in a row.
    pub(crate) count: u32,
    pub(crate) retry_at: Instant,
}

/// An answer in the store.
struct Held {
    answer: Answer,
    bytes: u64,
    on_disk: bool,
}

#[derive(Default)]
struct Entry {
    held: Option<Held>,
    /// The lifetime that each user gives the value.
    uses: HashMap<String, Option<Duration>>,
    /// The shortest one of the users; with no user, the last one.
    lifetime: Option<Duration>,
    /// Sends that wait for this value.
    pins: usize,
    trouble: Option<Trouble>,
    /// A secret opens its request: what it holds goes with the secret.
    secret: bool,
}

impl Entry {
    fn set_lifetime(&mut self) {
        if !self.uses.is_empty() {
            // `None` has no end, so only the written ones compete.
            self.lifetime = self.uses.values().copied().flatten().min();
        }
    }

    fn end(&self) -> Option<SystemTime> {
        self.held
            .as_ref()?
            .answer
            .checked
            .checked_add(self.lifetime?)
    }

    fn unused(&self) -> bool {
        self.uses.is_empty() && self.pins == 0
    }
}

/// The values of one live folder.
pub struct Store {
    /// `None`: the values stay in memory, and no file is read or written.
    folder: Option<Dir>,
    values: HashMap<RequestId, Entry>,
    /// The values that each user uses.
    users: HashMap<String, Vec<RequestId>>,
    /// The last order number that was given.
    order: u64,
    bytes: u64,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("values", &self.values.len())
            .field("users", &self.users.len())
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// The store of `folder`, with the values of its disk and their old times.
    ///
    /// # Errors
    ///
    /// [`StateError`] when the folder of the values can not be made or read.
    pub fn open(folder: &LiveFolder) -> Result<Self, StateError> {
        let folder = folder.values_folder()?;
        let names = folder.names(MAX_NAMES)?;
        let mut store = Self::in_memory();
        store.folder = Some(folder);
        for name in names {
            store.load(&name);
        }
        Ok(store)
    }

    /// A store with no folder: it starts with no value, and nothing of it is written.
    pub(crate) fn in_memory() -> Self {
        Self {
            folder: None,
            values: HashMap::new(),
            users: HashMap::new(),
            order: 0,
            bytes: 0,
        }
    }

    /// Take the value of the file `name`, if it is one.
    fn load(&mut self, name: &str) {
        let Ok(id) = RequestId::parse_hex(name) else {
            return;
        };
        if self.values.len() >= MAX_VALUES {
            return;
        }
        let Some(folder) = &self.folder else {
            return;
        };
        let Some(file) = read_private(&folder.file(name), MAX_FILE_BYTES) else {
            return;
        };
        let Some((answer, lifetime)) = decode(name, &file) else {
            return;
        };
        let bytes = size(&answer);
        if self.bytes.saturating_add(bytes) > MAX_VALUE_BYTES {
            return;
        }
        self.bytes += bytes;
        self.order = self.order.max(answer.order).max(answer.turned);
        let held = Held {
            answer,
            bytes,
            on_disk: true,
        };
        let entry = Entry {
            held: Some(held),
            lifetime,
            ..Entry::default()
        };
        self.values.insert(id, entry);
    }

    /// `user` uses the value `id` for `lifetime`, which is checked before a send: there
    /// is room for the value, or it is refused.
    ///
    /// # Errors
    ///
    /// [`Full`].
    pub fn add_use(
        &mut self,
        user: &str,
        id: RequestId,
        lifetime: Option<Duration>,
    ) -> Result<(), Full> {
        if !self.users.contains_key(user) && self.users.len() >= MAX_USERS {
            return Err(Full::Users);
        }
        if is_demand(user) && !self.demanded(id) && self.demand_values() >= MAX_DEMAND_VALUES {
            return Err(Full::Answers);
        }
        self.make_room(id)?;
        let entry = self.values.entry(id).or_default();
        // `None` has no end, so a written lifetime is shorter.
        let shortest = match (entry.uses.get(user), lifetime) {
            (Some(&Some(before)), Some(now)) => Some(before.min(now)),
            (Some(&before), now) => before.or(now),
            (None, now) => now,
        };
        if entry.uses.insert(user.to_owned(), shortest).is_none() {
            self.users.entry(user.to_owned()).or_default().push(id);
        }
        entry.set_lifetime();
        Ok(())
    }

    /// `user` uses exactly the values of `uses` now.
    ///
    /// # Errors
    ///
    /// [`Full`]; the values before the refused one are then in use.
    pub fn set_uses(
        &mut self,
        user: &str,
        uses: &[(RequestId, Option<Duration>)],
    ) -> Result<(), Full> {
        // The values that stay are not unused for a moment in between.
        let before = self.users.remove(user).unwrap_or_default();
        for id in &before {
            if let Some(entry) = self.values.get_mut(id) {
                entry.uses.remove(user);
            }
        }
        let result = uses
            .iter()
            .try_for_each(|&(id, lifetime)| self.add_use(user, id, lifetime));
        for id in before {
            if let Some(entry) = self.values.get_mut(&id) {
                entry.set_lifetime();
            }
        }
        result
    }

    /// The values that `user` uses.
    pub(crate) fn ids_of(&self, user: &str) -> Vec<RequestId> {
        self.users.get(user).cloned().unwrap_or_default()
    }

    /// Whether an answer on demand uses the value `id`.
    fn demanded(&self, id: RequestId) -> bool {
        let entry = self.values.get(&id);
        entry.is_some_and(|entry| entry.uses.keys().any(|user| is_demand(user)))
    }

    /// Whether only answers on demand use the value `id`.
    pub(crate) fn only_demanded(&self, id: RequestId) -> bool {
        self.values.get(&id).is_some_and(|entry| {
            !entry.uses.is_empty() && entry.uses.keys().all(|user| is_demand(user))
        })
    }

    /// How many values the answers on demand use.
    fn demand_values(&self) -> usize {
        let demands = self.users.iter().filter(|(user, _)| is_demand(user));
        demands
            .flat_map(|(_, ids)| ids)
            .collect::<HashSet<_>>()
            .len()
    }

    /// `user` uses no value any more.
    pub fn drop_user(&mut self, user: &str) {
        for id in self.users.remove(user).unwrap_or_default() {
            if let Some(entry) = self.values.get_mut(&id) {
                entry.uses.remove(user);
                entry.set_lifetime();
            }
        }
    }

    /// Keep the value `id` while a send waits for it, with room for it checked before.
    ///
    /// # Errors
    ///
    /// [`Full`].
    pub(crate) fn pin(&mut self, id: RequestId) -> Result<(), Full> {
        self.make_room(id)?;
        self.values.entry(id).or_default().pins += 1;
        Ok(())
    }

    pub(crate) fn unpin(&mut self, id: RequestId) {
        if let Some(entry) = self.values.get_mut(&id) {
            entry.pins = entry.pins.saturating_sub(1);
        }
    }

    /// Note that a secret opens the request of the value `id`, which is pinned.
    pub(crate) fn mark_secret(&mut self, id: RequestId) {
        if let Some(entry) = self.values.get_mut(&id) {
            entry.secret = true;
        }
    }

    /// Forget the answer and the fault of each value that a secret opens. None of them
    /// has a file.
    pub(crate) fn forget_secret_answers(&mut self) {
        for entry in self.values.values_mut().filter(|entry| entry.secret) {
            if let Some(held) = entry.held.take() {
                self.bytes = self.bytes.saturating_sub(held.bytes);
            }
            entry.trouble = None;
        }
    }

    /// The number for the next check of an answer, larger than each one before.
    pub(crate) fn next_order(&mut self) -> u64 {
        self.order = self.order.saturating_add(1);
        self.order
    }

    pub(crate) fn trouble(&self, id: RequestId) -> Option<Trouble> {
        self.values.get(&id)?.trouble.clone()
    }

    /// Record the fault of the value `id`, or that it has none.
    pub(crate) fn set_trouble(&mut self, id: RequestId, trouble: Option<Trouble>) {
        if let Some(entry) = self.values.get_mut(&id) {
            entry.trouble = trouble;
        }
    }

    /// Room for the value `id` before its send: a place when it is new, and a free byte
    /// when it has no answer.
    fn make_room(&mut self, id: RequestId) -> Result<(), Full> {
        let new = !self.values.contains_key(&id);
        // Each removal frees one place, so the count of values bounds the loops.
        while new && self.values.len() >= MAX_VALUES {
            if !self.evict(id) {
                return Err(Full::Values);
            }
        }
        let no_answer = self
            .values
            .get(&id)
            .is_none_or(|entry| entry.held.is_none());
        while no_answer && self.bytes >= MAX_VALUE_BYTES {
            if !self.evict(id) {
                return Err(Full::Bytes);
            }
        }
        Ok(())
    }

    /// Remove the unused value that was checked the longest ago, and its file. Never
    /// `keep`. `false` when no value is unused.
    fn evict(&mut self, keep: RequestId) -> bool {
        let oldest = self
            .values
            .iter()
            .filter(|(&id, entry)| id != keep && entry.unused())
            .min_by_key(|(_, entry)| entry.held.as_ref().map(|held| held.answer.checked))
            .map(|(&id, _)| id);
        let Some(id) = oldest else {
            return false;
        };
        if let Some(held) = self.values.remove(&id).and_then(|entry| entry.held) {
            self.bytes = self.bytes.saturating_sub(held.bytes);
            if held.on_disk {
                self.delete_entry(id);
            }
        }
        true
    }

    /// Keep `answer` as the value `id`, with its real size checked first. A value that
    /// can not be written stays in memory, with no older file.
    ///
    /// # Errors
    ///
    /// [`Full`]; the value then stays as it was.
    pub fn put(&mut self, id: RequestId, answer: Answer, keep: Keep) -> Result<(), Full> {
        self.make_room(id)?;
        let bytes = size(&answer);
        let (old_bytes, was_on_disk) = self
            .values
            .get(&id)
            .and_then(|entry| entry.held.as_ref())
            .map_or((0, false), |held| (held.bytes, held.on_disk));
        // Each removal frees one value, so the count of values bounds the loop.
        while (self.bytes - old_bytes).saturating_add(bytes) > MAX_VALUE_BYTES {
            if !self.evict(id) {
                return Err(Full::Bytes);
            }
        }
        self.bytes = self.bytes - old_bytes + bytes;
        let entry = self.values.entry(id).or_default();
        let end = entry
            .lifetime
            .and_then(|ttl| answer.checked.checked_add(ttl));
        let on_disk = keep == Keep::Disk
            && self
                .folder
                .as_ref()
                .is_some_and(|folder| write(folder, id, &answer, end));
        entry.held = Some(Held {
            answer,
            bytes,
            on_disk,
        });
        if was_on_disk && !on_disk {
            self.delete_entry(id);
        }
        Ok(())
    }

    fn delete_entry(&self, id: RequestId) {
        let Some(folder) = &self.folder else {
            return;
        };
        let name = id.as_hex();
        let start = start_of_file(&name);
        // A file that is not the value of this name stays. A removal that fails leaves a
        // private file, which the next start reads again.
        let _ = remove_proven(&folder.file(&name), |file| {
            let mut head = vec![0; start.len()];
            file.read_exact(&mut head)?;
            Ok(head == start.as_bytes())
        });
    }

    /// The answer of the value `id`, also one past its end.
    #[must_use]
    pub fn answer(&self, id: RequestId) -> Option<&Answer> {
        Some(&self.values.get(&id)?.held.as_ref()?.answer)
    }

    /// The answer of the value `id` when its file has it.
    pub(crate) fn answer_on_disk(&self, id: RequestId) -> Option<&Answer> {
        let held = self.values.get(&id)?.held.as_ref();
        held.filter(|held| held.on_disk).map(|held| &held.answer)
    }

    /// When the value `id` ends; `None` with no answer or no end.
    #[must_use]
    pub fn end(&self, id: RequestId) -> Option<SystemTime> {
        self.values.get(&id)?.end()
    }

    /// Whether the value `id` is past its end at `now`. A check time after `now` says
    /// that the clock went back, so the age is not known.
    #[must_use]
    pub fn past_end(&self, id: RequestId, now: SystemTime) -> bool {
        self.values.get(&id).is_some_and(|entry| {
            entry
                .held
                .as_ref()
                .is_some_and(|held| held.answer.checked > now)
                || entry.end().is_some_and(|end| now >= end)
        })
    }

    /// The lifetime of the value `id`; `None` for no end.
    pub(crate) fn lifetime_of(&self, id: RequestId) -> Option<Duration> {
        self.values.get(&id)?.lifetime
    }

    /// Whether a user uses the value `id`.
    #[must_use]
    pub fn used(&self, id: RequestId) -> bool {
        self.values
            .get(&id)
            .is_some_and(|entry| !entry.uses.is_empty())
    }

    /// The number of values, those with no answer yet included.
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The bytes of the answers.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

/// The bytes that an answer counts: its body, header names and values and `etag`.
fn size(answer: &Answer) -> u64 {
    let mut bytes = answer.etag.as_ref().map_or(0, Vec::len);
    if let Response::Http { headers, body, .. } = &answer.response {
        bytes += body.len();
        bytes += headers
            .iter()
            .map(|(name, value)| name.len() + value.len())
            .sum::<usize>();
    }
    u64::try_from(bytes).unwrap_or(u64::MAX)
}

/// The first line of the file of a value. The body is after it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    version: u32,
    id: String,
    /// Each time is in milliseconds since 1970.
    fetched: u64,
    checked: u64,
    end: Option<u64>,
    order: u64,
    turned: u64,
    etag: Option<Vec<u8>>,
    status: u16,
    headers: Vec<(String, Vec<u8>)>,
    body_bytes: u64,
    /// A file with no sync can hold zeros where its body was, at the full length.
    body_sha256: String,
}

/// How the file of the value `name` starts: the order of the fields of [`Line`].
fn start_of_file(name: &str) -> String {
    format!("{{\"version\":{VERSION},\"id\":\"{name}\"")
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

fn time(millis: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_millis(millis))
}

/// Replace the file of the value `id`; `false` when it is not there now. It is not
/// synced: a value that a crash takes is asked for again.
fn write(folder: &Dir, id: RequestId, answer: &Answer, end: Option<SystemTime>) -> bool {
    let Response::Http {
        status,
        headers,
        body,
        ..
    } = &answer.response
    else {
        return false;
    };
    let name = id.as_hex();
    let line = Line {
        version: VERSION,
        id: name.clone(),
        fetched: millis(answer.fetched),
        checked: millis(answer.checked),
        end: end.map(millis),
        order: answer.order,
        turned: answer.turned,
        etag: answer.etag.clone(),
        status: *status,
        headers: headers.clone(),
        body_bytes: u64::try_from(body.len()).unwrap_or(u64::MAX),
        body_sha256: mds::sha256_hex(&[body]),
    };
    let Ok(mut file) = serde_json::to_vec(&line) else {
        return false;
    };
    // A file that could not be read again is not written.
    if file.len() as u64 >= MAX_LINE_BYTES {
        return false;
    }
    file.push(b'\n');
    file.extend_from_slice(body);
    replace_private_unsynced(&folder.file(&name), &file).is_ok()
}

/// The answer and the lifetime of the file `bytes` of the value `name`.
fn decode(name: &str, bytes: &[u8]) -> Option<(Answer, Option<Duration>)> {
    let stop = bytes.iter().position(|&byte| byte == b'\n')?;
    let (line, body) = bytes.split_at(stop);
    let body = body.get(1..)?;
    let line: Line = serde_json::from_slice(line).ok()?;
    if line.version != VERSION
        || line.id != name
        || line.body_bytes != u64::try_from(body.len()).ok()?
        || body.len() as u64 > MAX_RESPONSE_BYTES
        || line.body_sha256 != mds::sha256_hex(&[body])
    {
        return None;
    }
    let checked = time(line.checked)?;
    let lifetime = match line.end {
        Some(end) => Some(time(end)?.duration_since(checked).ok()?),
        None => None,
    };
    let answer = Answer {
        response: Response::http(line.status, line.headers, body.to_vec()),
        fetched: time(line.fetched)?,
        checked,
        order: line.order,
        turned: line.turned,
        etag: line.etag,
    };
    Some((answer, lifetime))
}
