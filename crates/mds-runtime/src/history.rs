//! The record of the changes of a live folder: what a value from an address was in the
//! text of a page before, and what it is now. Only the program that keeps the folder
//! writes it, and only after the file of the page has the new text.
//!
//! A change is a new text of a page with another value than the text before. So a new
//! time, a new day, a new template or a new local file alone is none, and a value that no
//! page shows is none.
//!
//! The record has no text of a value that has no file in the store, or that a secret
//! opened: its change says only that it changed. Between two runs the values of before
//! are the ones of the store, so the record itself holds no value of now.
//!
//! One private file for each page is in the state of the folder. A file that is damaged,
//! too large or not private is an empty one. A write that fails is not tried again: the
//! record stops no page.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Write as _};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mds::{Origin, RequestId, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json};

use crate::publish::{names_a_page, record_name};
use crate::read::{live_folder, page_name};
use crate::refresh::{same, Form};
use crate::state::{read_private, Dir, LiveFolder, StateError, StateFolder};
use crate::text::safe_inline;
use crate::write::{remove_proven, replace_private_unsynced};

/// The most changes that one entry of a page keeps.
pub const MAX_CHANGES: usize = 20;
/// The longest time that a change is kept.
pub const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// The most fields that one change names.
pub const MAX_FIELDS: usize = 5;
/// The most characters of one side of a field, and of its path.
pub const MAX_SIDE_CHARS: usize = 80;

const VERSION: u32 = 1;
/// The most bytes of one file. The oldest changes go until a file fits.
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_FILES: usize = 8192;
/// The most values of one page that a later run compares with.
const MAX_BASIS: usize = 256;
/// The deepest level of a value whose fields are named one by one.
const MAX_DEPTH: usize = 32;
/// The most fields of two values that are looked at.
const MAX_STEPS: usize = 20_000;

/// One field of a value that is not as before.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    /// Where in the value, such as `b.c[0]`; empty for a value that is no object or list.
    pub path: String,
    /// The value before, as JSON writes it; `None`: the field was not there.
    pub before: Option<String>,
    /// The value now; `None`: the field is not there any more.
    pub after: Option<String>,
}

/// One change of one entry of a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub at: SystemTime,
    pub page: String,
    pub entry: String,
    pub origin: String,
    /// At most [`MAX_FIELDS`]. Empty: the record says only that the value changed.
    pub fields: Vec<Field>,
    /// How many more fields changed.
    pub more: usize,
    /// The values are too large to count each field.
    pub uncounted: bool,
}

/// The fields of one change.
#[derive(Default)]
struct Differences {
    fields: Vec<Field>,
    more: usize,
    uncounted: bool,
}

/// One change as its file holds it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    /// Milliseconds after 1970, UTC.
    at: u64,
    entry: String,
    origin: String,
    fields: Vec<Field>,
    more: usize,
    uncounted: bool,
}

/// What a later run compares the next text of a page with: the values are those of the
/// store.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Basis {
    /// The hash of the text; `None` when a part of it is of a value with no file.
    text: Option<String>,
    values: Vec<BasisValue>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BasisValue {
    entry: String,
    id: String,
    envelope: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    /// The identity of the live folder.
    identity: String,
    page: String,
    basis: Basis,
    /// The oldest first.
    changes: Vec<Stored>,
}

/// A value that the text of a page shows now.
pub(crate) struct UsedValue<'a> {
    pub(crate) entry: &'a str,
    pub(crate) origin: &'a Origin,
    pub(crate) id: RequestId,
    pub(crate) form: Form,
    pub(crate) response: &'a Response,
    /// Its text may be in the record: it has a file in the store, and no secret opened
    /// it.
    pub(crate) open: bool,
}

/// What a value of the text before is compared by.
enum Known {
    Open(Response),
    /// The hash of a value whose text the record must not hold. It stays in memory.
    Hidden(String),
}

struct Past {
    entry: String,
    id: RequestId,
    value: Known,
}

/// The last text of a page.
struct Seen {
    text: Option<String>,
    values: Vec<Past>,
    /// What the file of the page has for the next run.
    basis: Basis,
}

/// The records of one live folder, for the program that keeps it.
pub(crate) struct History {
    folder: Dir,
    of: String,
    seen: HashMap<String, Seen>,
}

impl History {
    /// The records of `folder`, after the changes that are too old at `now` went.
    /// `stored` gives the value of an earlier run. `None`: the folder of the records can
    /// not be used, so nothing is recorded.
    pub(crate) fn of_folder(
        folder: &LiveFolder,
        now: SystemTime,
        stored: impl Fn(RequestId) -> Option<Response>,
    ) -> Option<Self> {
        let mut history = Self {
            folder: folder.history_folder().ok()?,
            of: folder.identity().to_owned(),
            seen: HashMap::new(),
        };
        for name in history.folder.names(MAX_FILES).unwrap_or_default() {
            let Some(mut record) = read_record(&history.folder, &name, &history.of) else {
                continue;
            };
            let count = record.changes.len();
            drop_old(&mut record.changes, now);
            let values: Vec<Past> = record
                .basis
                .values
                .iter()
                .filter_map(|value| {
                    let id = RequestId::parse_hex(&value.id).ok()?;
                    Some(Past {
                        entry: value.entry.clone(),
                        id,
                        value: Known::Open(stored(id)?),
                    })
                })
                .collect();
            // With no change and no value to compare with, the file says nothing.
            if record.changes.is_empty() && values.is_empty() {
                let _ = remove_proven(&history.folder.file(&name), |_| Ok(true));
                continue;
            }
            let seen = Seen {
                text: record.basis.text.clone(),
                values,
                basis: record.basis.clone(),
            };
            history.seen.insert(record.page.clone(), seen);
            if record.changes.len() != count {
                history.keep_record(&name, record);
            }
        }
        Some(history)
    }

    /// The file of the page `page` has the text `text` now, which shows `values`.
    pub(crate) fn take_text(
        &mut self,
        page: &str,
        text: &str,
        secret_page: bool,
        values: &[UsedValue],
        now: SystemTime,
    ) {
        let hash = mds::sha256_hex(&[text.as_bytes()]);
        let before = self.seen.remove(page);
        let fresh = before
            .as_ref()
            .filter(|before| before.text.as_ref() != Some(&hash))
            .map_or_else(Vec::new, |before| changes(&before.values, values, now));
        let of_a_file = !secret_page && values.iter().all(|value| value.open);
        let basis = Basis {
            text: of_a_file.then(|| hash.clone()),
            values: values
                .iter()
                .filter(|value| value.open)
                .take(MAX_BASIS)
                .map(|value| BasisValue {
                    entry: value.entry.to_owned(),
                    id: value.id.as_hex(),
                    envelope: value.form == Form::Envelope,
                })
                .collect(),
        };
        // A page with no value of an address gets no file.
        let saved = before.as_ref().map(|before| &before.basis);
        let other_basis = saved != Some(&basis)
            && (!basis.values.is_empty() || saved.is_some_and(|saved| !saved.values.is_empty()));
        if !fresh.is_empty() || other_basis {
            let name = record_name(page);
            let mut record = read_record(&self.folder, &name, &self.of).unwrap_or_else(|| Record {
                version: VERSION,
                identity: self.of.clone(),
                page: page.to_owned(),
                basis: Basis::default(),
                changes: Vec::new(),
            });
            record.basis = basis.clone();
            record.changes.extend(fresh);
            drop_old(&mut record.changes, now);
            self.keep_record(&name, record);
        }
        let seen = Seen {
            text: Some(hash),
            values: values.iter().map(past).collect(),
            basis,
        };
        self.seen.insert(page.to_owned(), seen);
    }

    /// Write the file `name`, without the oldest changes that do not fit.
    fn keep_record(&self, name: &str, mut record: Record) {
        let size = |value: &Stored| serde_json::to_vec(value).map_or(0, |bytes| bytes.len() + 1);
        let Ok(mut bytes) = serde_json::to_vec(&record) else {
            return;
        };
        if bytes.len() > MAX_FILE_BYTES {
            let mut over = bytes.len() - MAX_FILE_BYTES;
            let gone = record
                .changes
                .iter()
                .take_while(|change| {
                    let more = over > 0;
                    over = over.saturating_sub(size(change));
                    more
                })
                .count();
            record.changes.drain(..gone);
            let Ok(smaller) = serde_json::to_vec(&record) else {
                return;
            };
            bytes = smaller;
        }
        if bytes.len() <= MAX_FILE_BYTES {
            // No sync: a crash may take the newest change.
            let _ = replace_private_unsynced(&self.folder.file(name), &bytes);
        }
    }
}

/// The record of the file `name` of the folder with the identity `of`.
fn read_record(folder: &Dir, name: &str, of: &str) -> Option<Record> {
    let bytes = read_private(&folder.file(name), MAX_FILE_BYTES as u64)?;
    serde_json::from_slice::<Record>(&bytes)
        .ok()
        .filter(|record| {
            record.version == VERSION
                && record.identity == of
                && names_a_page(&record.page)
                && record_name(&record.page) == name
        })
}

/// Drop the changes that are too old at `now`, and of each entry all but the newest
/// [`MAX_CHANGES`].
fn drop_old(changes: &mut Vec<Stored>, now: SystemTime) {
    let now = millis(now);
    let oldest = now.saturating_sub(u64::try_from(MAX_AGE.as_millis()).unwrap_or(u64::MAX));
    let mut count: HashMap<String, usize> = HashMap::new();
    let mut kept: Vec<Stored> = changes
        .drain(..)
        .rev()
        .filter(|change| change.at >= oldest)
        .filter(|change| {
            let of_entry = count.entry(change.entry.clone()).or_default();
            *of_entry += 1;
            *of_entry <= MAX_CHANGES
        })
        .collect();
    kept.reverse();
    *changes = kept;
}

fn millis(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

fn past(value: &UsedValue) -> Past {
    Past {
        entry: value.entry.to_owned(),
        id: value.id,
        value: match value.open {
            true => Known::Open(value.response.clone()),
            false => Known::Hidden(digest(value.response, value.form)),
        },
    }
}

/// The changes from `before` to `values`, one for each entry. An entry has one request,
/// or some: then the change names no field.
fn changes(before: &[Past], values: &[UsedValue], now: SystemTime) -> Vec<Stored> {
    let mut found: Vec<Stored> = Vec::new();
    for (at, first) in values.iter().enumerate() {
        let entry = first.entry;
        if values[..at].iter().any(|value| value.entry == entry) {
            continue;
        }
        let old: Vec<&Past> = before.iter().filter(|past| past.entry == entry).collect();
        let new: Vec<&UsedValue> = values.iter().filter(|value| value.entry == entry).collect();
        let differences = match (old.as_slice(), new.as_slice()) {
            ([], _) => None,
            ([old], [new]) => compare(&old.value, new),
            _ => {
                let as_before = |value: &&UsedValue| {
                    old.iter()
                        .any(|past| past.id == value.id && compare(&past.value, value).is_none())
                };
                (old.len() != new.len() || !new.iter().all(as_before)).then(Differences::default)
            }
        };
        if let Some(differences) = differences {
            found.push(Stored {
                at: millis(now),
                entry: entry.to_owned(),
                origin: first.origin.to_string(),
                fields: differences.fields,
                more: differences.more,
                uncounted: differences.uncounted,
            });
        }
    }
    found
}

/// `None`: the value `new` is the one of before.
fn compare(before: &Known, new: &UsedValue) -> Option<Differences> {
    match before {
        Known::Open(before) if same(before, new.response) => None,
        Known::Open(before) if new.open => {
            let (before, after) = (parsed(before, new.form), parsed(new.response, new.form));
            (before != after).then(|| differences(&before, &after))
        }
        Known::Open(before) => {
            (digest(before, new.form) != digest(new.response, new.form)).then(Differences::default)
        }
        Known::Hidden(hash) => (*hash != digest(new.response, new.form)).then(Differences::default),
    }
}

/// The headers that say the time of an answer, which is no change.
fn of_the_time(name: &str) -> bool {
    name.eq_ignore_ascii_case("date") || name.eq_ignore_ascii_case("age")
}

/// The hash of what a page of the form `form` reads of `response`.
fn digest(response: &Response, form: Form) -> String {
    let Response::Http {
        status,
        headers,
        body,
        ..
    } = response
    else {
        return String::new();
    };
    if form == Form::Body {
        return mds::sha256_hex(&[body]);
    }
    let mut head = status.to_be_bytes().to_vec();
    for (name, value) in headers.iter().filter(|(name, _)| !of_the_time(name)) {
        for part in [name.as_bytes(), value] {
            head.extend_from_slice(&part.len().to_be_bytes());
            head.extend_from_slice(part);
        }
    }
    mds::sha256_hex(&[&head, body])
}

/// `response` as a page of the form `form` reads it. A body that is no JSON, or one that
/// nests too deeply to read, is one text.
fn parsed(response: &Response, form: Form) -> Json {
    let Response::Http {
        status,
        headers,
        body,
        ..
    } = response
    else {
        return Json::Null;
    };
    let body = serde_json::from_slice(body)
        .unwrap_or_else(|_| Json::String(String::from_utf8_lossy(body).into_owned()));
    if form == Form::Body {
        return body;
    }
    let mut named: Map<String, Json> = Map::new();
    for (name, value) in headers.iter().filter(|(name, _)| !of_the_time(name)) {
        let name = name.to_ascii_lowercase().replace('-', "_");
        let value = String::from_utf8_lossy(value).into_owned();
        let joined = match named.get(&name).and_then(Json::as_str) {
            Some(first) => format!("{first}, {value}"),
            None => value,
        };
        named.insert(name, Json::String(joined));
    }
    Json::Object(
        [
            ("status".to_owned(), Json::from(*status)),
            ("headers".to_owned(), Json::Object(named)),
            ("body".to_owned(), body),
        ]
        .into_iter()
        .collect(),
    )
}

/// One place of two values that is still to be looked at.
struct Place<'a> {
    path: String,
    depth: usize,
    before: Option<&'a Json>,
    after: Option<&'a Json>,
}

/// The fields that differ. The walk keeps its own list of places and looks at most at
/// [`MAX_STEPS`] fields. A comparison of two parts recurses at most as deep as a value
/// that was read can nest.
fn differences(before: &Json, after: &Json) -> Differences {
    let mut found = Differences::default();
    let mut count = 0;
    let mut steps = 0;
    let mut places = vec![Place {
        path: String::new(),
        depth: 0,
        before: Some(before),
        after: Some(after),
    }];
    // Each place was counted in `steps` when it was taken, so the steps bound the loop.
    while let Some(place) = places.pop() {
        let below = match (place.before, place.after) {
            _ if place.depth >= MAX_DEPTH => None,
            (Some(Json::Object(old)), Some(Json::Object(new))) => {
                let added = new.keys().filter(|key| !old.contains_key(*key));
                let keys = old.keys().chain(added);
                Some(look(
                    &place,
                    keys,
                    &mut steps,
                    &mut found.uncounted,
                    |key| {
                        let dot = if place.path.is_empty() { "" } else { "." };
                        (format!("{dot}{key}"), old.get(*key), new.get(*key))
                    },
                ))
            }
            (Some(Json::Array(old)), Some(Json::Array(new))) => {
                let places = 0..old.len().max(new.len());
                Some(look(
                    &place,
                    places,
                    &mut steps,
                    &mut found.uncounted,
                    |at| (format!("[{at}]"), old.get(*at), new.get(*at)),
                ))
            }
            _ => None,
        };
        match below {
            // The last one is taken first.
            Some(below) => places.extend(below.into_iter().rev()),
            None => {
                count += 1;
                if found.fields.len() < MAX_FIELDS {
                    found.fields.push(Field {
                        path: short(&place.path),
                        before: place.before.map(shown),
                        after: place.after.map(shown),
                    });
                }
            }
        }
    }
    found.more = count - found.fields.len();
    found
}

/// The parts of `place` that differ, of the keys `keys`; `part` gives the name and the
/// two values of one.
fn look<'a, K>(
    place: &Place,
    keys: impl Iterator<Item = K>,
    steps: &mut usize,
    cut: &mut bool,
    part: impl Fn(&K) -> (String, Option<&'a Json>, Option<&'a Json>),
) -> Vec<Place<'a>> {
    let mut below = Vec::new();
    for key in keys {
        if *steps >= MAX_STEPS {
            *cut = true;
            break;
        }
        *steps += 1;
        let (name, before, after) = part(&key);
        if before == after {
            continue;
        }
        let mut path = place.path.clone();
        // A path that is cut in the record anyway grows no more.
        if path.len() <= 4 * MAX_SIDE_CHARS {
            path.push_str(&name);
        }
        below.push(Place {
            path,
            depth: place.depth + 1,
            before,
            after,
        });
    }
    below
}

/// The first bytes that are written to it.
struct Start(Vec<u8>);

impl io::Write for Start {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // More characters than a side holds, also of four bytes each.
        let room = (4 * MAX_SIDE_CHARS + 8).saturating_sub(self.0.len());
        if room == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        let taken = room.min(bytes.len());
        self.0.extend_from_slice(&bytes[..taken]);
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// `value` as JSON writes it, safe and short.
fn shown(value: &Json) -> String {
    let mut start = Start(Vec::new());
    // It stops with an error when the start is full.
    let _ = serde_json::to_writer(&mut start, value);
    let _ = start.flush();
    short(&String::from_utf8_lossy(&start.0))
}

/// `text` as one safe line of at most [`MAX_SIDE_CHARS`] characters.
fn short(text: &str) -> String {
    let safe = safe_inline(text);
    if safe.chars().count() <= MAX_SIDE_CHARS {
        return safe;
    }
    let start: String = safe.chars().take(MAX_SIDE_CHARS - 3).collect();
    format!("{start}...")
}

/// The changes of `folder` that are not too old at `now`, the newest first. It only
/// reads, so it needs no program.
///
/// # Errors
///
/// [`StateError`].
pub fn changes_of(folder: &LiveFolder, now: SystemTime) -> Result<Vec<Change>, StateError> {
    let Some(records) = folder.found_history_folder()? else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for name in records.names(MAX_FILES)? {
        let Some(mut record) = read_record(&records, &name, folder.identity()) else {
            continue;
        };
        drop_old(&mut record.changes, now);
        for change in record.changes.into_iter().rev() {
            found.push(Change {
                at: UNIX_EPOCH + Duration::from_millis(change.at),
                page: record.page.clone(),
                entry: change.entry,
                origin: change.origin,
                fields: change.fields.into_iter().take(MAX_FIELDS).collect(),
                more: change.more,
                uncounted: change.uncounted,
            });
        }
    }
    found.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| a.page.cmp(&b.page)));
    Ok(found)
}

/// The live folder and the name of the page whose template or page file is at `path`, which
/// can be missing.
#[must_use]
pub fn page_of(
    var: impl FnMut(&str) -> Option<OsString>,
    path: &Path,
) -> Option<(LiveFolder, String)> {
    let path = std::path::absolute(path).ok()?;
    let state = StateFolder::look(var).ok()??;
    let (folder, below) = live_folder(&state, &path).ok()?;
    Some((folder, page_name(&below)?))
}

#[cfg(test)]
mod tests {
    use mds::AllowItem;

    use super::*;

    /// The record of a secret page has no hash of its text, also when each value that the
    /// page shows can be in it.
    #[test]
    fn the_record_of_a_secret_page_has_no_hash_of_its_text() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("base")).unwrap();
        let base: OsString = temp.path().join("base").into();
        let base = crate::state::user_base(|_| Some(base.clone())).unwrap();
        std::fs::create_dir_all(&base).unwrap();
        let state = StateFolder::open(|_| Some(temp.path().join("base").into())).unwrap();
        let mut history = History {
            folder: state.child("history").unwrap(),
            of: "folder".to_owned(),
            seen: HashMap::new(),
        };
        let origin = AllowItem::parse("https://a.test").unwrap().origin();
        let response = Response::http(200, Vec::new(), b"{}".to_vec());
        let value = UsedValue {
            entry: "u",
            origin: &origin,
            id: RequestId::parse_hex(&"a".repeat(64)).unwrap(),
            form: Form::Body,
            response: &response,
            open: true,
        };
        let now = UNIX_EPOCH + Duration::from_secs(1_900_000_000);
        let values = std::slice::from_ref(&value);
        for (page, secret) in [("plain", false), ("secret", true)] {
            history.take_text(page, "the text of the page", secret, values, now);
        }
        let text_of = |page| {
            let record = read_record(&history.folder, &record_name(page), &history.of);
            record.expect("a record").basis.text
        };
        assert!(text_of("plain").is_some(), "the control");
        assert_eq!(text_of("secret"), None);
    }
}
