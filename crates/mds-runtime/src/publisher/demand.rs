//! The answers on demand: a page with the answers of a reader, made while it reads.
//!
//! An answer on demand is a page of the publisher under a key of its own, so each rule of
//! compile, yes, values, errors and stop is that of a page. It has no file, it is in no list
//! of names, and it goes when no reader held it for [`LEASE_AFTER`]. Its key holds no
//! answer, and no note, guard or error gets one.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mds::{inspect_runtime_header, AskOutline, AskQuestion, FileSystem as _, MdsError, RequestId};

use super::{fixed, Basis, Core, Event, Page, CRASHED};
use crate::answers::MAX_PAGES;
use crate::jobs::{entry_of, entry_text};
use crate::page::{Body, State, CRASH_CODE};
use crate::question::asks_of;
use crate::refresh::Clock;
use crate::snapshot::PageView;
use crate::store::DEMAND_MARK;

/// The most answers on demand of one folder at one time.
pub const MAX_ON_DEMAND: usize = 32;
/// The most requests of readers that wait to be answered at one time: a request waits
/// until the publisher sees it, or until the first list of the pages.
pub const MAX_QUEUED_REQUESTS: usize = 256;
/// How long an answer on demand stays after its last reader left.
pub const LEASE_AFTER: Duration = Duration::from_secs(10);
/// The longest name of a question that an error repeats.
const MAX_SAID_NAME: usize = 64;

/// What makes a page an answer on demand.
pub(super) struct Demand {
    /// The page that was asked.
    pub(super) of: String,
    /// In the order of their names.
    pub(super) answers: Vec<(String, String)>,
    readers: usize,
    /// When the last reader left, by the monotonic clock; `None` while one holds it.
    released: Option<Instant>,
    /// The order of the newest request for it.
    asked: u64,
}

impl Demand {
    /// When the answer goes; `None` while a reader holds it.
    fn expires(&self) -> Option<Instant> {
        self.released?.checked_add(LEASE_AFTER)
    }
}

/// The answers on demand of a folder.
#[derive(Default)]
pub(super) struct Shelf {
    /// The key of each answer, by its page and its answers.
    pub(super) keys: BTreeMap<(String, Vec<(String, String)>), String>,
    /// Counts the keys and the requests.
    count: u64,
    /// The requests that wait for a list, in the order in which they came.
    pub(super) wanted: Vec<Wanted>,
    /// What a reader sees of each answer.
    pub(super) views: BTreeMap<String, Arc<PageView>>,
}

/// A request of a reader for a page with answers.
pub(super) struct Wanted {
    pub(super) page: String,
    pub(super) answers: Vec<(String, String)>,
    pub(super) reply: Sender<Result<Answered, Unanswered>>,
    pub(super) events: Sender<Event>,
    /// The reader waits no longer.
    pub(super) until: Instant,
}

/// What the publisher answered to a reader: the page itself, the page of the answer, or an
/// answer on demand. A reader holds it while it reads; its drop gives the answer free.
pub struct Answered {
    name: String,
    held: Option<(Sender<Event>, Arc<dyn Clock>)>,
}

impl Answered {
    /// The name of the page, or the key of the answer on demand.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn is_on_demand(&self) -> bool {
        self.held.is_some()
    }
}

impl fmt::Debug for Answered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Answered")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Drop for Answered {
    fn drop(&mut self) {
        if let Some((events, clock)) = &self.held {
            let key = std::mem::take(&mut self.name);
            // A publisher that ended holds no answer.
            let _ = events.send(Event::Released(key, clock.mono()));
        }
    }
}

/// Why the publisher gave a reader nothing to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unanswered {
    NoSuchPage,
    /// [`MAX_ON_DEMAND`] answers are there, each with a reader, or
    /// [`MAX_QUEUED_REQUESTS`] requests wait.
    NoPlace,
    Stopped,
    /// The publisher did not answer in time.
    Silent,
}

/// Where a request is answered from.
enum Found {
    /// Nothing yet: the list of the page is not known.
    Wait,
    Page(String),
    /// The page, which a publisher for a reader compiles from now on.
    Asleep(String),
    Demand,
    NoSuchPage,
}

impl Core {
    pub(super) fn want(&mut self, wanted: Wanted) {
        if self.shelf.wanted.len() >= MAX_QUEUED_REQUESTS {
            // A reader that left needs no answer.
            let _ = wanted.reply.send(Err(Unanswered::NoPlace));
        } else {
            self.shelf.wanted.push(wanted);
        }
    }

    /// Answer each request that can be answered now. `true`: an answer on demand is new.
    pub(super) fn resolve(&mut self) -> bool {
        let mut made = false;
        for wanted in std::mem::take(&mut self.shelf.wanted) {
            if Instant::now() >= wanted.until {
                continue;
            }
            let answered = match self.found(&wanted) {
                Found::Wait => {
                    self.shelf.wanted.push(wanted);
                    continue;
                }
                Found::Page(name) => Ok(Answered { name, held: None }),
                Found::Asleep(name) => {
                    made |= self.wake_page(&name);
                    Ok(Answered { name, held: None })
                }
                Found::NoSuchPage => Err(Unanswered::NoSuchPage),
                Found::Demand => {
                    self.demand_for(&wanted.page, wanted.answers)
                        .map(|(name, new)| {
                            made |= new;
                            let clock = Arc::clone(&self.host.clock);
                            Answered {
                                name,
                                held: Some((wanted.events, clock)),
                            }
                        })
                }
            };
            // An answer that no one takes is dropped here, and so given free.
            let _ = wanted.reply.send(answered);
        }
        made
    }

    fn found(&self, wanted: &Wanted) -> Found {
        if !self.listed {
            return Found::Wait;
        }
        let name = wanted.page.as_str();
        let Some(page) = self.pages.get(name).filter(|page| page.demand.is_none()) else {
            return Found::NoSuchPage;
        };
        // A publisher for a reader makes the answer that is asked for, and not the page
        // of the list for it.
        if self.asked_only {
            return if !wanted.answers.is_empty() && self.header_asks(&page.template) {
                Found::Demand
            } else {
                Found::Asleep(name.to_owned())
            };
        }
        // The page of one answer has that answer, and takes no other one.
        if let Some(answer) = &page.answer {
            return if wanted.answers == [answer.answer()] {
                Found::Page(name.to_owned())
            } else {
                Found::NoSuchPage
            };
        }
        if page.has_ask == Some(false) {
            return Found::Page(name.to_owned());
        }
        let unknown = matches!(page.basis, Basis::Nothing) && (page.dirty || page.drive.is_some());
        let single = wanted.answers.len() == 1;
        if unknown && (page.has_ask.is_none() || single) {
            return Found::Wait;
        }
        if let [(question, choice)] = wanted.answers.as_slice() {
            if let Some(child) = self.file_of(name, question, choice) {
                // Its view comes with the switch of its list.
                return if self.views.contains_key(&child) {
                    Found::Page(child)
                } else {
                    Found::Wait
                };
            }
        }
        Found::Demand
    }

    /// Whether the header of the template `template` has a question. No page is compiled
    /// for it, and a template that can not be read has none.
    fn header_asks(&self, template: &str) -> bool {
        let entry = entry_of(self.folder.path(), template);
        let header = self.files.page(&entry).and_then(|files| {
            let file = files.resolve_entry(entry_text(&entry)?)?;
            inspect_runtime_header(&files.read(&file)?)
        });
        header.is_ok_and(|header| header.has_ask)
    }

    /// Compile the page `name` from now on. `true`: it was only listed before.
    fn wake_page(&mut self, name: &str) -> bool {
        self.pages
            .get_mut(name)
            .is_some_and(|page| !std::mem::replace(&mut page.awake, true))
    }

    /// The key of the answer on demand of the page `of` with `answers`, with one reader
    /// more, and whether it is new.
    fn demand_for(
        &mut self,
        of: &str,
        answers: Vec<(String, String)>,
    ) -> Result<(String, bool), Unanswered> {
        self.shelf.count += 1;
        let count = self.shelf.count;
        let asked = (of.to_owned(), answers);
        if let Some(key) = self.shelf.keys.get(&asked) {
            let known = self
                .pages
                .get_mut(key)
                .and_then(|page| page.demand.as_mut());
            if let Some(demand) = known {
                demand.readers += 1;
                (demand.released, demand.asked) = (None, count);
                return Ok((key.clone(), false));
            }
        }
        if self.shelf.keys.len() >= MAX_ON_DEMAND {
            let oldest = self
                .shelf
                .keys
                .values()
                .filter_map(|key| Some((self.pages.get(key)?.demand.as_ref()?, key)))
                .filter(|(demand, _)| demand.readers == 0)
                .min_by_key(|(demand, _)| demand.asked)
                .map(|(_, key)| key.clone())
                .ok_or(Unanswered::NoPlace)?;
            self.remove_page(&oldest);
        }
        let parent = self.pages.get(of).ok_or(Unanswered::NoSuchPage)?;
        let mut page = Page {
            landed: self.revision,
            suspect: parent.suspect,
            read: parent.read.clone(),
            blocked: parent.blocked.clone(),
            demand: Some(Demand {
                of: of.to_owned(),
                answers: asked.1.clone(),
                readers: 1,
                released: None,
                asked: count,
            }),
            ..Page::new(parent.template.clone())
        };
        // No answer of a page is made while its compile is known to end the program.
        let blocked = page.blocked.is_some();
        if blocked {
            page.basis = Basis::Fixed(fixed(CRASH_CODE, self.now()));
            page.error = Some(CRASHED.to_owned());
        }
        let key = format!("{DEMAND_MARK}{count}");
        self.pages.insert(key.clone(), page);
        self.shelf.keys.insert(asked, key.clone());
        // A reader of the key finds it, also before its first text.
        self.keep_view(&key);
        if blocked {
            self.render(&key);
        }
        self.switch();
        Ok((key, true))
    }

    pub(super) fn released(&mut self, key: &str, at: Instant) {
        let known = self
            .pages
            .get_mut(key)
            .and_then(|page| page.demand.as_mut());
        if let Some(demand) = known {
            demand.readers = demand.readers.saturating_sub(1);
            if demand.readers == 0 {
                demand.released = Some(at);
            }
        }
    }

    /// The first moment at which an answer goes, by the monotonic clock.
    pub(super) fn next_expiry(&self) -> Option<Instant> {
        self.shelf
            .keys
            .values()
            .filter_map(|key| self.pages.get(key)?.demand.as_ref()?.expires())
            .min()
    }

    /// The answers that no reader held for [`LEASE_AFTER`] go.
    pub(super) fn expire_demands(&mut self) {
        let now = self.host.clock.mono();
        if self.next_expiry().is_none_or(|at| at > now) {
            return;
        }
        let over: Vec<String> = self
            .shelf
            .keys
            .values()
            .filter(|key| {
                let demand = self.pages.get(*key).and_then(|page| page.demand.as_ref());
                demand.and_then(Demand::expires).is_some_and(|at| at <= now)
            })
            .cloned()
            .collect();
        for key in over {
            self.remove_page(&key);
        }
        self.switch();
    }

    /// The keys of the answers on demand of the page `name`.
    pub(super) fn demands_of(&self, name: &str) -> Vec<String> {
        self.shelf
            .keys
            .iter()
            .filter(|((of, _), _)| of == name)
            .map(|(_, key)| key.clone())
            .collect()
    }

    /// How many pages count toward [`MAX_PAGES`]: an answer on demand does not.
    pub(super) fn room_for_a_page(&self) -> bool {
        self.pages.len() - self.shelf.keys.len() < MAX_PAGES
    }

    /// Take the view of the page `name` as it is now for the next switch.
    pub(super) fn keep_view(&mut self, name: &str) {
        let Some(page) = self.pages.get(name) else {
            self.views.remove(name);
            self.shelf.views.remove(name);
            return;
        };
        let (views, shown_as) = match &page.demand {
            Some(demand) => (&mut self.shelf.views, demand.of.as_str()),
            None => (&mut self.views, name),
        };
        let mut view = page.view(shown_as);
        // An answer whose name left is asked for as its list asks.
        if let Some(answer) = page.answer.as_ref().filter(|answer| answer.left.is_some()) {
            let list = self.pages.get(&answer.list);
            view.asks = list.and_then(|list| list.asks.clone());
        }
        views.insert(name.to_owned(), Arc::new(view));
    }

    /// The compile of the answer on demand `key` had a missing, wrong or unknown answer:
    /// the page says which one, and never an answer.
    pub(super) fn not_answered(
        &mut self,
        key: &str,
        revision: u64,
        error: &MdsError,
        questions: &[AskQuestion],
        outline: &AskOutline,
        failed_with: HashSet<RequestId>,
    ) {
        let Some(demand) = self.pages.get(key).and_then(|page| page.demand.as_ref()) else {
            return;
        };
        let state = State::NeedsAnswers {
            page: demand.of.clone(),
            questions: questions
                .iter()
                .map(|question| question.name.clone())
                .collect(),
            more: Body(String::new()),
        };
        let why = why_not(error, questions, &demand.answers);
        let asks = asks_of(&demand.of, questions, outline);
        if let Some(page) = self.pages.get_mut(key) {
            page.asks = Some(asks);
        }
        self.failed(key, revision, state, why, failed_with);
    }
}

/// What is not right with `given`, in words that hold no answer.
fn why_not(error: &MdsError, questions: &[AskQuestion], given: &[(String, String)]) -> String {
    let asks = |name: &str| questions.iter().any(|question| question.name == name);
    if let Some((name, _)) = given.iter().find(|(name, _)| !asks(name)) {
        // The name came from the reader: only a short plain one is repeated.
        let plain = name.len() <= MAX_SAID_NAME
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        return if plain {
            format!("the page has no question `{name}`")
        } else {
            "the page has no question of one of these names".to_owned()
        };
    }
    let answered = |name: &str| given.iter().any(|(given, _)| given == name);
    if let Some(question) = questions.iter().find(|question| !answered(&question.name)) {
        return format!("the answer to `{}` is missing", question.name);
    }
    // The message goes on with the choices; only the name of the question is taken.
    let message = error.serialize().message;
    let wrong = message
        .strip_prefix("invalid answer for ")
        .and_then(|rest| rest.split(';').next())
        .filter(|name| asks(name));
    match wrong {
        Some(name) => format!("the answer to `{name}` is wrong"),
        None => "an answer is wrong".to_owned(),
    }
}
