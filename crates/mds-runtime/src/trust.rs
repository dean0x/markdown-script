//! The yes of a live folder: what a person at a terminal permitted its pages to send.
//!
//! A stored yes is the records of `list_sends_*` with the identity of the folder, in a
//! private file of the subfolder of the folder. A file that can not be trusted or read
//! whole is no yes, and never an error that a caller could take for one. A change reads,
//! changes and writes the file under a lock. An origin list of `--allow-net` is a yes
//! for one run; it is never stored.
//!
//! A yes is for the fixed text of each request too: a program that can edit a template
//! must not be able to send other text with an old yes. A record holds hashes of that
//! text, never the text.
//!
//! No error and no `Debug` shows a secret value, an answer, a header value or the path
//! or query of a URL: a record holds names, origins and hashes only.

use std::fmt;
use std::io;

use mds::{
    AllowItem, CheckedUrl, EntrySends, FixedText, Method, Opening, Origin, Secret, SentSource,
};
use serde::{Deserialize, Serialize};

use crate::policy::is_own_address;
use crate::secrets::{Needed, One, SecretStore};
use crate::state::{try_read_private, wait_for_lock, write_json, LiveFolder, StateError};
use crate::text::{io_cause, safe_inline};

/// The format of the yes file.
const YES_VERSION: u32 = 1;
/// The largest yes file that is read.
const MAX_YES_BYTES: u64 = 1024 * 1024;
/// The most records of a yes, and of one change.
const MAX_RECORDS: usize = 1024;
/// The most origins of a yes and of the list of one run: the most that one policy of the
/// core holds. A yes with more would stop each page of the folder.
const MAX_ORIGINS: usize = 64;
/// The most secrets that the requests of a folder send: the most that one policy of the
/// core holds. The secrets of [`EntrySends::opened_by`] are not in a policy; the largest
/// yes file bounds them.
const MAX_SECRETS: usize = 16;

/// The statement that a person at a terminal answered. The check of the terminal is the
/// work of the caller.
pub struct PersonAtTerminal(());

impl PersonAtTerminal {
    /// State that a person at a terminal gave the answer. Call it only after a check
    /// that the input and the output are a terminal.
    #[must_use]
    pub fn stated_by_the_caller() -> Self {
        Self(())
    }
}

/// Why a request can not be sent, and no yes changes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The URL or a header takes free text from the question. With a `secret`, also
    /// through another entry, never; else not in a run with `--allow-net`.
    FreeAnswer {
        question: String,
        origin: Origin,
        secret: bool,
    },
    /// Only GET and HEAD can get a yes.
    Method { method: Method, origin: Origin },
    /// The origin is the address of this program.
    OwnAddress { origin: Origin },
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FreeAnswer {
                question,
                origin,
                secret,
            } => {
                write!(
                    f,
                    "The address {} takes free text from the question `{}`",
                    safe_inline(origin),
                    safe_inline(question)
                )?;
                f.write_str(if *secret {
                    " and a secret. This is not permitted. Give the question a choice list."
                } else {
                    ". `--allow-net` does not permit free text. Give the question a choice \
                     list, or give the yes on a computer with a person."
                })
            }
            Self::Method { method, origin } => write!(
                f,
                "The address {} gets the method {}. Only GET and HEAD are permitted.",
                safe_inline(origin),
                method.as_str()
            ),
            Self::OwnAddress { origin } => write!(
                f,
                "The address {} is the address of this program. It can not be a source.",
                safe_inline(origin)
            ),
        }
    }
}

/// The answer for the records of one page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    Allowed,
    /// The records that need a yes.
    Needs(Vec<EntrySends>),
    /// A request of the page can not be sent.
    Refused(Refused),
}

/// A part of the fixed text of a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextPart {
    Address,
    Query,
    Headers,
    Body,
    /// Which source a value comes from.
    ValueSources,
}

/// One change of a record against a stored yes of its entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SinceYes {
    /// The yes was for this other origin.
    Origin(Origin),
    /// The yes was for other text in these parts.
    Text(Vec<TextPart>),
    /// A secret that the yes does not name opens a value of the request now.
    Opened,
    /// The yes does not name which source each value comes from.
    SourcesNotNamed,
}

/// Why a yes was not changed.
#[derive(Debug)]
pub enum TrustError {
    State(StateError),
    /// A record of the list can not get a yes. Nothing was stored.
    Refused(Refused),
    /// The folder is not the folder of the question.
    Changed,
    /// More than `limit` of `what`.
    TooMany {
        limit: usize,
        what: &'static str,
    },
    /// A record holds a kind of source that this version can not store, or no hashes of
    /// its fixed text.
    Unknown,
}

impl fmt::Display for TrustError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::State(error) => error.fmt(f),
            Self::Refused(refused) => refused.fmt(f),
            Self::Changed => f.write_str("the folder is not the folder of the question"),
            Self::TooMany { limit, what } => write!(f, "more than {limit} {what}"),
            Self::Unknown => f.write_str("this version can not store a record of a request"),
        }
    }
}

impl std::error::Error for TrustError {}

impl From<StateError> for TrustError {
    fn from(error: StateError) -> Self {
        Self::State(error)
    }
}

/// What the pages of a folder are permitted to send: its stored yes, or the origin list
/// of one run.
#[derive(Clone)]
pub struct Grant {
    records: Vec<EntrySends>,
    /// The list of a run with `--allow-net`; `None` for the stored yes.
    run: Option<Vec<AllowItem>>,
    /// The secrets that the records name, for the policy of this grant.
    secrets: SecretsTaken,
}

/// The secrets that a grant took.
#[derive(Clone, PartialEq)]
pub(crate) enum SecretsTaken {
    /// The grant took none: its policy gets its secrets from its host.
    No,
    /// They could not be read.
    Unread,
    Read(Vec<One>),
}

impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Grant")
            .field("records", &self.records.len())
            .field("run", &self.run.is_some())
            .finish()
    }
}

/// What a look at the yes on the disk finds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OnDisk {
    Same,
    /// Another yes, or none.
    Other,
    /// The system can not read it now.
    Unread,
}

impl Grant {
    /// The stored yes of `folder`. A folder with no file that can be trusted, or with
    /// another identity, has a yes for nothing; so has one whose yes can not be read now.
    #[must_use]
    pub fn stored(folder: &LiveFolder) -> Self {
        Self::read(folder).unwrap_or_else(|_| Self::nothing())
    }

    /// [`Grant::stored`], for a caller that keeps an earlier yes while the system can not
    /// read the file.
    ///
    /// # Errors
    ///
    /// The error of the system.
    pub fn read(folder: &LiveFolder) -> io::Result<Self> {
        Ok(Self {
            records: read_yes(folder)?.unwrap_or_default(),
            run: None,
            secrets: SecretsTaken::No,
        })
    }

    /// No yes: that of a folder that has no state yet.
    #[must_use]
    pub fn nothing() -> Self {
        Self {
            records: Vec::new(),
            run: None,
            secrets: SecretsTaken::No,
        }
    }

    /// Each origin of the grant, one time, in the order of its records.
    #[must_use]
    pub fn origins(&self) -> Vec<Origin> {
        let mut origins: Vec<Origin> = Vec::new();
        for record in &self.records {
            if !origins.contains(&record.origin) {
                origins.push(record.origin.clone());
            }
        }
        origins
    }

    /// Why no yes can be given for the records `page` of one page only because of a
    /// secret that the stored yes has: the page alone shows no secret, and [`give`] would
    /// refuse it. The way out is to remove the old yes.
    #[must_use]
    pub fn old_secret(&self, page: &[EntrySends]) -> Option<Refused> {
        let both = [page, &self.records].concat();
        page.iter()
            .filter(|record| never(record, page).is_none())
            .find_map(|record| never(record, &both))
    }

    /// Each change of `record` against the nearest stored yes of its entry: the other
    /// origin, the other parts of the fixed text, and that a secret opens a value of it
    /// now. `now` is each record that the pages of the folder have now: a yes that covers
    /// one of them is in use, so it is no older form of `record`. Empty when no other yes
    /// of the entry is left, or when the nearest one differs in none of these.
    #[must_use]
    pub fn since_yes(&self, record: &EntrySends, now: &[EntrySends]) -> Vec<SinceYes> {
        let older: Vec<&EntrySends> = self
            .records
            .iter()
            .filter(|yes| yes.module == record.module && yes.entry == record.entry)
            .filter(|yes| !in_use(yes, now))
            .collect();
        // A yes of the origin is nearer than one of another origin; then the fewest parts.
        let nearest = older
            .iter()
            .map(|yes| {
                (
                    yes.origin != record.origin,
                    other_parts(yes, record),
                    names_no_source(yes, record),
                    &yes.origin,
                )
            })
            .min_by_key(|(moved, parts, not_named, _)| (*moved, parts.len(), *not_named));
        let Some((moved, parts, not_named, origin)) = nearest else {
            return Vec::new();
        };
        let mut changes = Vec::new();
        if moved {
            changes.push(SinceYes::Origin(origin.clone()));
        }
        if !parts.is_empty() {
            changes.push(SinceYes::Text(parts));
        }
        if opens_more(record, &older, origin) {
            changes.push(SinceYes::Opened);
        }
        if not_named {
            changes.push(SinceYes::SourcesNotNamed);
        }
        changes
    }

    /// The stored records that take a value from the entry of `asked` and that [`give`]
    /// keeps when it gets `seen` and `now`: their addresses can get a value of its new
    /// answer.
    #[must_use]
    pub fn kept_takers(
        &self,
        asked: &EntrySends,
        seen: &[EntrySends],
        now: &[EntrySends],
    ) -> Vec<EntrySends> {
        let takes = |record: &EntrySends| {
            record.sources.iter().any(|source| {
                matches!(source, SentSource::UrlEntry { module, entry, .. }
                    if *module == asked.module && *entry == asked.entry)
            })
        };
        let mut kept = after_yes(self.records.clone(), seen, now);
        kept.retain(|record| takes(record) && self.records.contains(record));
        kept
    }

    /// The yes of one run with `--allow-net`: the records of the start list `start`
    /// whose origin is in `items`, with no free answer. A run names origins, not texts,
    /// so its records cover each fixed text of a listed origin. The stored yes is not
    /// read.
    ///
    /// # Errors
    ///
    /// [`TrustError::TooMany`].
    pub fn for_run(items: &[AllowItem], start: &[EntrySends]) -> Result<Self, TrustError> {
        if items.len() > MAX_ORIGINS {
            return Err(too_many_origins());
        }
        let mut records: Vec<EntrySends> = Vec::new();
        for record in start {
            let listed = items.iter().any(|item| item.origin() == record.origin);
            let mut any_text = record.clone();
            any_text.fixed_text = None;
            if !listed || free_question(record).is_some() || records.contains(&any_text) {
                continue;
            }
            if records.len() == MAX_RECORDS {
                return Err(too_many_records());
            }
            records.push(any_text);
        }
        within_secrets(&records)?;
        Ok(Self {
            records,
            run: Some(items.to_vec()),
            secrets: SecretsTaken::No,
        })
    }

    /// Whether the page whose records are `page` can be sent by a program that listens
    /// on `own_port`.
    #[must_use]
    pub fn check(&self, page: &[EntrySends], own_port: u16) -> Check {
        for record in page {
            if is_own_address(&record.origin, own_port) {
                return Check::Refused(Refused::OwnAddress {
                    origin: record.origin.clone(),
                });
            }
            if let Some(refused) = never(record, page) {
                return Check::Refused(refused);
            }
            if let (Some(_), Some(question)) = (&self.run, free_question(record)) {
                return Check::Refused(Refused::FreeAnswer {
                    question: question.to_owned(),
                    origin: record.origin.clone(),
                    secret: false,
                });
            }
        }
        let needs: Vec<EntrySends> = page
            .iter()
            .filter(|record| !self.records.iter().any(|yes| yes.covers(record)))
            .cloned()
            .collect();
        if needs.is_empty() {
            Check::Allowed
        } else {
            Check::Needs(needs)
        }
    }

    /// The records that a policy of a program on `own_port` can hold: all that the
    /// grant lets a page send.
    #[must_use]
    pub fn sendable(&self, own_port: u16) -> Vec<EntrySends> {
        self.records
            .iter()
            .filter(|record| !is_own_address(&record.origin, own_port))
            .filter(|record| never(record, &self.records).is_none())
            .cloned()
            .collect()
    }

    /// Whether the yes of `folder` and the secrets that it names still are those of this
    /// grant. The yes of one run does not change.
    pub(crate) fn look(&self, folder: &LiveFolder) -> OnDisk {
        if self.run.is_none() {
            match read_yes(folder) {
                Ok(records) if records.as_deref().unwrap_or_default() == self.records => {}
                Ok(_) => return OnDisk::Other,
                Err(_) => return OnDisk::Unread,
            }
        }
        self.look_secrets(folder)
    }

    /// [`Grant::look`] for the secrets alone. A grant whose records name none reads no
    /// file.
    pub(crate) fn look_secrets(&self, folder: &LiveFolder) -> OnDisk {
        if self.secrets == SecretsTaken::No || secret_names(&self.records).is_empty() {
            return OnDisk::Same;
        }
        match self.read_secrets(folder) {
            SecretsTaken::Unread => OnDisk::Unread,
            now if now == self.secrets => OnDisk::Same,
            _ => OnDisk::Other,
        }
    }

    /// The grant with the secrets of now that its records name: for its policy, and for
    /// the looks before each send.
    #[must_use]
    pub fn with_secrets(self, folder: &LiveFolder) -> Self {
        let secrets = self.read_secrets(folder);
        Self { secrets, ..self }
    }

    fn read_secrets(&self, folder: &LiveFolder) -> SecretsTaken {
        let names = secret_names(&self.records);
        if names.is_empty() {
            return SecretsTaken::Read(Vec::new());
        }
        folder.count_secret_read();
        match SecretStore::beside(folder).secrets_named(&names) {
            Ok(secrets) => SecretsTaken::Read(secrets),
            Err(_) => SecretsTaken::Unread,
        }
    }

    pub(crate) fn taken(&self) -> &SecretsTaken {
        &self.secrets
    }

    /// The secrets of the policy with the records `records`: each that was taken and that
    /// a record names for its origin.
    pub(crate) fn policy_secrets(&self, records: &[EntrySends]) -> Vec<Secret> {
        let SecretsTaken::Read(secrets) = &self.secrets else {
            return Vec::new();
        };
        secrets
            .iter()
            .filter(|one| {
                records
                    .iter()
                    .any(|record| record.origin == one.origin && record.secrets.contains(&one.name))
            })
            // The store holds only what the core takes.
            .filter_map(|one| Secret::new(&one.name, one.value.clone(), one.origin.clone()).ok())
            .collect()
    }

    /// The secrets that a page with the records `sends` needs and that are not set for
    /// their origin, each once, of the secrets that [`Grant::with_secrets`] took; none
    /// when it did not run. `None`: the secrets can not be read now.
    #[must_use]
    pub fn missing_secrets(&self, sends: &[EntrySends]) -> Option<Vec<Needed>> {
        let secrets = match &self.secrets {
            SecretsTaken::No => return Some(Vec::new()),
            SecretsTaken::Read(secrets) => secrets,
            SecretsTaken::Unread => return secret_names(sends).is_empty().then(Vec::new),
        };
        let mut needed: Vec<Needed> = Vec::new();
        for record in sends {
            for name in &record.secrets {
                let set = secrets.iter().find(|one| one.name == *name);
                if set.is_some_and(|one| one.origin == record.origin) {
                    continue;
                }
                let one = Needed {
                    name: name.clone(),
                    origin: record.origin.clone(),
                    set_for: set.map(|one| one.origin.clone()),
                };
                if !needed.contains(&one) {
                    needed.push(one);
                }
            }
        }
        Some(needed)
    }

    /// Whether a secret opens what the entry `entry` of a page with the records `sends`
    /// gives.
    pub(crate) fn opened_by_secret(&self, sends: &[EntrySends], entry: &str) -> bool {
        let list = [sends, &self.records].concat();
        let mut of_entry = sends.iter().filter(|record| record.entry == entry);
        of_entry.any(|record| carries_secret(record, &list))
    }

    /// A page with the records `sends` is a secret page: a request of it carries a secret,
    /// itself or in a value of another entry. A page with no address is none.
    pub(crate) fn secret_page(&self, sends: &[EntrySends]) -> bool {
        let list = [sends, &self.records].concat();
        sends.iter().any(|record| carries_secret(record, &list))
    }

    /// Whether a request of entries with the records `sends` carries a secret of the
    /// host, itself or in a value of another entry. With no record it counts as one.
    pub(crate) fn carries_secret(&self, sends: &[EntrySends]) -> bool {
        sends.is_empty()
            || sends
                .iter()
                .any(|record| carries_secret(record, &self.records))
    }

    /// The origin list of a run.
    pub(crate) fn listed(&self) -> Option<&[AllowItem]> {
        self.run.as_deref()
    }

    /// Whether the grant is that of a run with a list that names an address. A run with
    /// an empty list stands for a yes that can not be used.
    pub(crate) fn has_run_list(&self) -> bool {
        self.listed().is_some_and(|list| !list.is_empty())
    }
}

/// Add the records `seen`, those that the person saw, to the yes of `folder`. `now` is
/// each record that the pages of the folder have now; none of them is added.
///
/// For an entry that `seen` holds, an older origin and an older fixed text are removed. A
/// stored record that covers one of `now` stays: another page with the same entry uses it.
/// Each record has the hashes of its fixed text, as the list functions give it.
///
/// # Errors
///
/// [`TrustError::Refused`] when one record can not get a yes, and then nothing is
/// stored; [`TrustError::Changed`], [`TrustError::TooMany`], [`TrustError::Unknown`] and
/// [`TrustError::State`].
pub fn give(
    folder: &LiveFolder,
    _person: PersonAtTerminal,
    seen: &[EntrySends],
    now: &[EntrySends],
) -> Result<(), TrustError> {
    if seen.len() > MAX_RECORDS {
        return Err(too_many_records());
    }
    // A change is a read, a change and a write: a command and the program that keeps the
    // pages are two processes.
    let _lock = wait_for_lock(&folder.state_file("yes.lock"))?;
    if folder.identity_now().as_deref() != Some(folder.identity()) {
        return Err(TrustError::Changed);
    }
    // A yes that can not be read now is not replaced: its records would be lost.
    let records = read_yes(folder)
        .map_err(|e| StateError::State(safe_inline(io_cause(&e))))?
        .unwrap_or_default();
    // A secret of an entry that a record takes a value from can be in either list.
    let both = [seen, &records].concat();
    if let Some(refused) = seen.iter().find_map(|record| never(record, &both)) {
        return Err(TrustError::Refused(refused));
    }
    let records = after_yes(records, seen, now);
    if records.len() > MAX_RECORDS {
        return Err(too_many_records());
    }
    within_secrets(&records)?;
    let mut origins: Vec<&Origin> = Vec::new();
    for record in &records {
        if !origins.contains(&&record.origin) {
            if origins.len() == MAX_ORIGINS {
                return Err(too_many_origins());
            }
            origins.push(&record.origin);
        }
    }
    write_yes(folder, &records)
}

/// The records of a yes `records` after a yes to `seen`. An entry that `seen` holds keeps
/// a record of an origin, method and fixed text of `seen`, and a record that is in use by
/// `now`. A record that one of `seen` covers gives its place to it.
fn after_yes(
    mut records: Vec<EntrySends>,
    seen: &[EntrySends],
    now: &[EntrySends],
) -> Vec<EntrySends> {
    let same_entry = |a: &EntrySends, b: &EntrySends| a.module == b.module && a.entry == b.entry;
    records.retain(|old| {
        let mut named = seen.iter().filter(|new| same_entry(old, new)).peekable();
        named.peek().is_none()
            || named.any(|new| {
                new.origin == old.origin
                    && new.method == old.method
                    && new.fixed_text == old.fixed_text
            })
            || in_use(old, now)
    });
    for new in seen {
        if !records.iter().any(|old| old.covers(new)) {
            records.retain(|old| !new.covers(old));
            records.push(new.clone());
        }
    }
    records
}

/// The stored record `yes` covers a record that a page has now.
fn in_use(yes: &EntrySends, now: &[EntrySends]) -> bool {
    now.iter().any(|record| yes.covers(record))
}

/// An entry and its secret open a value of `record`, and no yes of `older` for `origin`
/// names the two.
fn opens_more(record: &EntrySends, older: &[&EntrySends], origin: &Origin) -> bool {
    record.opened_by.iter().any(|opening| {
        !older
            .iter()
            .any(|yes| yes.origin == *origin && yes.opened_by.contains(opening))
    })
}

/// Remove the yes of `folder`.
///
/// # Errors
///
/// [`TrustError::State`].
pub fn remove(folder: &LiveFolder) -> Result<(), TrustError> {
    let _lock = wait_for_lock(&folder.state_file("yes.lock"))?;
    write_yes(folder, &[])
}

/// The names of the secrets of `records`, each once.
fn secret_names(records: &[EntrySends]) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for name in records.iter().flat_map(|record| &record.secrets) {
        if !names.contains(&name.as_str()) {
            names.push(name);
        }
    }
    names
}

fn within_secrets(records: &[EntrySends]) -> Result<(), TrustError> {
    if secret_names(records).len() > MAX_SECRETS {
        return Err(TrustError::TooMany {
            limit: MAX_SECRETS,
            what: "secrets",
        });
    }
    Ok(())
}

fn too_many_records() -> TrustError {
    TrustError::TooMany {
        limit: MAX_RECORDS,
        what: "records",
    }
}

fn too_many_origins() -> TrustError {
    TrustError::TooMany {
        limit: MAX_ORIGINS,
        what: "origins",
    }
}

/// The parts in which the fixed text of a record differs from that of its yes, and which
/// source a value comes from.
fn other_parts(yes: &EntrySends, record: &EntrySends) -> Vec<TextPart> {
    let Some((old, new)) = yes.fixed_text.zip(record.fixed_text) else {
        return Vec::new();
    };
    // A yes with no hash of the value sources can still hold each source of the record:
    // see `names_no_source`.
    let other_source = takes_a_new_source(record, yes)
        || match old.value_sources {
            Some(_) => old.value_sources != new.value_sources,
            None => new.value_sources.is_some() && takes_a_new_source(yes, record),
        };
    [
        (TextPart::Address, old.address != new.address),
        (TextPart::Query, old.query != new.query),
        (TextPart::Headers, old.headers != new.headers),
        (TextPart::Body, old.body != new.body),
        (TextPart::ValueSources, other_source),
    ]
    .into_iter()
    .filter_map(|(part, other)| other.then_some(part))
    .collect()
}

/// The yes holds the sources of the record and no other, the record has a hash of its
/// value sources and the yes has none.
fn names_no_source(yes: &EntrySends, record: &EntrySends) -> bool {
    yes.fixed_text
        .zip(record.fixed_text)
        .is_some_and(|(old, new)| old.value_sources.is_none() && new.value_sources.is_some())
        && !takes_a_new_source(record, yes)
        && !takes_a_new_source(yes, record)
}

/// `record` takes a value from a source that `from` does not hold.
fn takes_a_new_source(record: &EntrySends, from: &EntrySends) -> bool {
    record
        .sources
        .iter()
        .any(|source| !from.sources.contains(source))
}

/// The question whose free answer `record` takes.
fn free_question(record: &EntrySends) -> Option<&str> {
    record.sources.iter().find_map(|source| match source {
        SentSource::Question { name, free: true } => Some(name.as_str()),
        _ => None,
    })
}

/// `record` sends a secret, or takes a value from an entry that does, by the records
/// `list`. An entry that the list does not hold counts as one with a secret.
fn carries_secret(record: &EntrySends, list: &[EntrySends]) -> bool {
    !record.secrets.is_empty()
        || record.sources.iter().any(|source| match source {
            SentSource::UrlEntry { module, entry, .. } => {
                let mut held = list
                    .iter()
                    .filter(|other| other.module == *module && other.entry == *entry)
                    .peekable();
                held.peek().is_none() || held.any(|other| !other.secrets.is_empty())
            }
            _ => false,
        })
}

/// Why `record`, one of `list`, can get no yes and is in no policy.
fn never(record: &EntrySends, list: &[EntrySends]) -> Option<Refused> {
    if !matches!(record.method, Method::Get | Method::Head) {
        return Some(Refused::Method {
            method: record.method,
            origin: record.origin.clone(),
        });
    }
    let question = free_question(record)?;
    carries_secret(record, list).then(|| Refused::FreeAnswer {
        question: question.to_owned(),
        origin: record.origin.clone(),
        secret: true,
    })
}

// ── The file ────────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct YesFile {
    version: u32,
    identity: String,
    records: Vec<StoredRecord>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRecord {
    module: String,
    entry: String,
    origin: String,
    method: String,
    secrets: Vec<String>,
    sources: Vec<StoredSource>,
    /// Not written when no secret opens a value, so a file with no such field stays good:
    /// it names none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    opened_by: Vec<StoredOpening>,
    /// Required: a file without it is no yes.
    fixed_text: StoredText,
}

/// A URL entry that sends a secret, and the name of the secret.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredOpening {
    module: String,
    entry: String,
    secret: String,
}

/// The hashes of the fixed text, each as 64 hex digits.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredText {
    address: String,
    query: String,
    headers: String,
    body: String,
    /// Not written for a request with no value sources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value_sources: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum StoredSource {
    DataFile {
        path: String,
    },
    Pages {
        module: String,
        pages: String,
    },
    UrlEntry {
        module: String,
        entry: String,
        origin: String,
    },
    Question {
        name: String,
        free: bool,
    },
    RuntimeValue {
        name: String,
    },
    Frontmatter {
        module: String,
        name: String,
    },
}

/// The records of the yes file of `folder`. `None` for each file that is no yes, and an
/// error when the system can not read it now.
fn read_yes(folder: &LiveFolder) -> io::Result<Option<Vec<EntrySends>>> {
    let records = records_on_disk(folder);
    folder.count_yes_read();
    records
}

fn records_on_disk(folder: &LiveFolder) -> io::Result<Option<Vec<EntrySends>>> {
    let Some(identity) = folder.try_identity_now()? else {
        return Ok(None);
    };
    let Some(bytes) = try_read_private(&folder.state_file("yes.json"), MAX_YES_BYTES)? else {
        return Ok(None);
    };
    Ok(records_of(&bytes, &identity))
}

/// The records of the file `bytes`, when it is a yes of the folder `identity`.
fn records_of(bytes: &[u8], identity: &str) -> Option<Vec<EntrySends>> {
    let file: YesFile = serde_json::from_slice(bytes).ok()?;
    if file.version != YES_VERSION || file.identity != identity || file.records.len() > MAX_RECORDS
    {
        return None;
    }
    file.records.into_iter().map(loaded).collect()
}

/// Write `records` as the yes of the folder that `folder` opened.
fn write_yes(folder: &LiveFolder, records: &[EntrySends]) -> Result<(), TrustError> {
    let file = YesFile {
        version: YES_VERSION,
        identity: folder.identity().to_owned(),
        records: records
            .iter()
            .map(stored)
            .collect::<Option<_>>()
            .ok_or(TrustError::Unknown)?,
    };
    write_json(&folder.state_file("yes.json"), &file, MAX_YES_BYTES)?;
    Ok(())
}

/// The origin with its port written, the form of the file.
fn written(origin: &Origin) -> String {
    format!(
        "{}://{}:{}",
        origin.scheme().as_str(),
        origin.host(),
        origin.port()
    )
}

/// The origin of the text of the file, only in the form that [`written`] gives.
fn parsed(text: &str) -> Option<Origin> {
    let origin = CheckedUrl::parse(&format!("{text}/")).ok()?.origin();
    (written(&origin) == text).then_some(origin)
}

fn hex(hash: &[u8; 32]) -> String {
    hash.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The hash of the text of the file, only in the form that [`hex`] gives.
fn unhex(text: &str) -> Option<[u8; 32]> {
    let mut hash = [0; 32];
    for (byte, pair) in hash.iter_mut().zip(text.as_bytes().chunks(2)) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    (hex(&hash) == text).then_some(hash)
}

fn stored(record: &EntrySends) -> Option<StoredRecord> {
    // A record with no hashes covers each fixed text: no yes of a person is that wide.
    let fixed = record.fixed_text?;
    let sources = record
        .sources
        .iter()
        .map(|source| {
            Some(match source.clone() {
                SentSource::DataFile { path } => StoredSource::DataFile { path },
                SentSource::Pages { module, pages } => StoredSource::Pages { module, pages },
                SentSource::UrlEntry {
                    module,
                    entry,
                    origin,
                } => StoredSource::UrlEntry {
                    module,
                    entry,
                    origin: written(&origin),
                },
                SentSource::Question { name, free } => StoredSource::Question { name, free },
                SentSource::RuntimeValue { name } => StoredSource::RuntimeValue { name },
                SentSource::Frontmatter { module, name } => {
                    StoredSource::Frontmatter { module, name }
                }
                _ => return None,
            })
        })
        .collect::<Option<_>>()?;
    Some(StoredRecord {
        module: record.module.clone(),
        entry: record.entry.clone(),
        origin: written(&record.origin),
        method: record.method.as_str().to_owned(),
        secrets: record.secrets.clone(),
        sources,
        opened_by: record
            .opened_by
            .iter()
            .map(|opening| StoredOpening {
                module: opening.module.clone(),
                entry: opening.entry.clone(),
                secret: opening.secret.clone(),
            })
            .collect(),
        fixed_text: StoredText {
            address: hex(&fixed.address),
            query: hex(&fixed.query),
            headers: hex(&fixed.headers),
            body: hex(&fixed.body),
            value_sources: fixed.value_sources.as_ref().map(hex),
        },
    })
}

fn loaded(record: StoredRecord) -> Option<EntrySends> {
    let method = Method::parse(&record.method)
        .filter(|method| matches!(method, Method::Get | Method::Head))?;
    let sources = record
        .sources
        .into_iter()
        .map(|source| {
            Some(match source {
                StoredSource::DataFile { path } => SentSource::DataFile { path },
                StoredSource::Pages { module, pages } => SentSource::Pages { module, pages },
                StoredSource::UrlEntry {
                    module,
                    entry,
                    origin,
                } => SentSource::UrlEntry {
                    module,
                    entry,
                    origin: parsed(&origin)?,
                },
                StoredSource::Question { name, free } => SentSource::Question { name, free },
                StoredSource::RuntimeValue { name } => SentSource::RuntimeValue { name },
                StoredSource::Frontmatter { module, name } => {
                    SentSource::Frontmatter { module, name }
                }
            })
        })
        .collect::<Option<_>>()?;
    let text = record.fixed_text;
    let mut fixed = FixedText::new(
        unhex(&text.address)?,
        unhex(&text.query)?,
        unhex(&text.headers)?,
        unhex(&text.body)?,
    );
    if let Some(value_sources) = &text.value_sources {
        fixed = fixed.with_value_sources(unhex(value_sources)?);
    }
    Some(
        EntrySends::new(record.module, record.entry, parsed(&record.origin)?, method)
            .with_secrets(record.secrets)
            .with_sources(sources)
            .with_opened_by(
                record
                    .opened_by
                    .into_iter()
                    .map(|one| Opening::new(one.module, one.entry, one.secret))
                    .collect(),
            )
            .with_fixed_text(fixed),
    )
}
