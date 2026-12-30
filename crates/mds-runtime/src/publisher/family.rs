//! The answer pages of a page with one question, and its list page.
//!
//! An answer page is a page of the publisher like each other one. This adds which ones
//! there are, what the list page says of them, and when both are shown: the answer pages
//! are written first, then the list page, and one switch of the snapshot shows both.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, SystemTime};

use mds::{AskChoices, AskQuestion, CompiledOutput, Date, DeclaredCache, RequestId};

use super::{fixed, page_value, Basis, Core, Page, Used, LOCAL_LIFETIME};
use crate::answers::{
    answer_page, answer_text, line, link, list_text, no_page, one_line, parts_of, NoPage,
    MAX_PAGES, SEE_THE_PAGE,
};
use crate::page::{local_files_end, Body, Compiled, Good, Left, PageValue, Refused, Source, State};
use crate::refresh::{Given, ValueError};
use crate::snapshot::Files;
use crate::text::safe_inline;

/// The longest wait of the first text of a list page for its answer pages.
const FIRST_LIST: Duration = Duration::from_secs(15);

/// What makes a page the page of one answer.
pub(super) struct AnswerOf {
    /// The page with the list.
    pub(super) list: String,
    question: String,
    choice: String,
    /// The name left the list.
    pub(super) left: Option<Gone>,
    /// Its compile said that the answer is not one of the list, and the list was made
    /// again for this.
    pub(super) asked_again: bool,
}

impl AnswerOf {
    /// The question and the answer that the compile of the page gets.
    pub(super) fn answer(&self) -> (String, String) {
        (self.question.clone(), self.choice.clone())
    }
}

#[derive(Clone, Copy)]
pub(super) struct Gone {
    since: SystemTime,
    pub(super) until: SystemTime,
}

/// The answer pages of a page.
pub(super) struct Family {
    /// A compile told whether the page has a list. Until then no answer page leaves.
    known: bool,
    question: String,
    /// The names of the last good list, in its order; empty with no list.
    choices: Vec<String>,
    /// The names of the answer pages, also of those whose name left.
    children: BTreeSet<String>,
    /// How long the value that gave the list is good: a name that left stays that long.
    lifetime: Duration,
    /// Until when the first text of the list page waits.
    first_wait: Option<SystemTime>,
}

impl Default for Family {
    fn default() -> Self {
        Self {
            known: false,
            question: String::new(),
            choices: Vec::new(),
            children: BTreeSet::new(),
            lifetime: LOCAL_LIFETIME,
            first_wait: None,
        }
    }
}

/// What the list page is made from.
pub(super) struct Listing {
    /// The values of the compile that gave the list.
    pub(super) used: Vec<Used>,
    day: Date,
    pub(super) local_read: SystemTime,
    /// The compile read local data besides its template.
    read_local: bool,
    /// Its files are read again for a new list.
    pub(super) read_again: bool,
}

impl Listing {
    /// The last read of the local files ends the list, so they are read again before. A
    /// list page decides and reads no `today`.
    pub(super) fn ends_with_its_files(&self) -> bool {
        local_files_end(self.read_local, !self.used.is_empty(), false)
    }
}

/// A compile of a page with `ask:` that had no answer.
pub(super) struct Asked {
    pub(super) name: String,
    pub(super) revision: u64,
    pub(super) files: Files,
    pub(super) day: Date,
    pub(super) values: HashMap<RequestId, (Source, Given)>,
    /// The declared `cache` of each request of the rounds.
    pub(super) caches: HashMap<RequestId, DeclaredCache>,
    pub(super) read: Vec<String>,
    /// Whether `read` has more than the template.
    pub(super) read_local: bool,
    pub(super) list_entry: Option<String>,
    pub(super) questions: Vec<AskQuestion>,
}

fn lowercase<'a>(names: impl Iterator<Item = &'a String>) -> HashSet<String> {
    names.map(|name| name.to_lowercase()).collect()
}

impl Core {
    /// The pages that are not in `names` any more, and the answer pages whose name a
    /// page of `names` takes.
    pub(super) fn gone(&self, names: &HashSet<&str>) -> Vec<String> {
        let taken: HashSet<String> = names.iter().map(|name| name.to_lowercase()).collect();
        self.pages
            .iter()
            // An answer on demand leaves with its page, not by a list of names.
            .filter(|(_, page)| page.demand.is_none())
            .filter(|(name, page)| match &page.answer {
                None => !names.contains(name.as_str()),
                Some(answer) => {
                    taken.contains(&name.to_lowercase()) || !names.contains(answer.list.as_str())
                }
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The folder has the page `name` no more.
    pub(super) fn remove_page(&mut self, name: &str) {
        self.relive = true;
        let Some(page) = self.pages.remove(name) else {
            return;
        };
        self.values.drop_user(name);
        if self.jobs.remove(name) {
            self.outstanding -= 1;
        }
        // An answer on demand has no file and no line.
        if page.demand.is_some() {
            self.shelf.keys.retain(|_, key| key != name);
            self.shelf.views.remove(name);
            return;
        }
        for key in self.demands_of(name) {
            self.remove_page(&key);
        }
        // Also with no file: the writer still has its record. A file that can not be
        // removed is the work of the writer.
        let _ = self.host.writer.remove(name);
        let Some(answer) = page.answer else {
            self.views.remove(name);
            return;
        };
        if let Some(list) = self.pages.get_mut(&answer.list) {
            if let Some(family) = &mut list.family {
                family.children.remove(name);
                if family.known && family.children.is_empty() && family.choices.is_empty() {
                    list.family = None;
                }
            }
            self.relist.insert(answer.list);
        }
        // Its view goes in the same switch as its line.
        self.unshown.insert(name.to_owned());
    }

    /// The pages with answer pages.
    pub(super) fn lists(&self) -> Vec<String> {
        self.pages
            .iter()
            .filter(|(_, page)| page.family.is_some())
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The template of the page `name` is another one now, and so is that of its answer
    /// pages.
    pub(super) fn retemplate(&mut self, name: &str, template: &str) {
        for key in self.demands_of(name) {
            if let Some(page) = self.pages.get_mut(&key) {
                template.clone_into(&mut page.template);
                (page.drive, page.landed) = (None, self.revision);
                (page.dirty, page.blocked, page.unsaid) = (true, None, None);
            }
        }
        let Some(family) = self.pages.get(name).and_then(|page| page.family.as_ref()) else {
            return;
        };
        for child in family.children.clone() {
            if let Some(page) = self.pages.get_mut(&child) {
                template.clone_into(&mut page.template);
                (page.drive, page.landed) = (None, self.revision);
                page.dirty = true;
            }
        }
    }

    /// Take the answer pages of the page `name` that earlier runs wrote. Each is made
    /// again, and the first good list says which ones left.
    pub(super) fn adopt_written(&mut self, name: &str) {
        let written = self.host.writer.answers_of(name);
        let mut taken = lowercase(self.pages.keys());
        for child in written.into_iter().take(MAX_PAGES) {
            let Some((question, choice)) = parts_of(name, &child) else {
                continue;
            };
            if !self.room_for_a_page() || !taken.insert(child.to_lowercase()) {
                continue;
            }
            if let Some(page) = self.pages.get_mut(name) {
                page.family.get_or_insert_with(Family::default);
                self.add_answer(name, &child, question, choice);
            }
        }
    }

    fn add_answer(&mut self, list: &str, name: &str, question: &str, choice: &str) {
        let Some(parent) = self.pages.get_mut(list) else {
            return;
        };
        let Some(family) = &mut parent.family else {
            return;
        };
        family.children.insert(name.to_owned());
        let mut page = Page::new(parent.template.clone());
        page.landed = self.revision;
        page.answer = Some(AnswerOf {
            list: list.to_owned(),
            question: question.to_owned(),
            choice: choice.to_owned(),
            left: None,
            asked_again: false,
        });
        self.pages.insert(name.to_owned(), page);
        self.relive = true;
        self.unshown.insert(name.to_owned());
        if self.adopt_note(name) {
            self.render(name);
        }
    }

    /// Make the answer pages of the page `name` those of its list.
    pub(super) fn sync_family(&mut self, name: &str) {
        let Some(family) = self.pages.get(name).and_then(|page| page.family.as_ref()) else {
            return;
        };
        if !family.known {
            return;
        }
        let question = family.question.clone();
        let desired: Vec<(String, String)> = family
            .choices
            .iter()
            .filter_map(|choice| {
                let child = answer_page(name, &question, choice).ok()?;
                Some((child, choice.clone()))
            })
            .collect();
        let children = family.children.clone();
        let until = self.now().checked_add(family.lifetime);

        let wanted: HashSet<&str> = desired.iter().map(|(child, _)| child.as_str()).collect();
        for child in children
            .iter()
            .filter(|child| !wanted.contains(child.as_str()))
        {
            self.leave(child, until.unwrap_or_else(|| self.now()));
        }
        let mut taken = lowercase(self.pages.keys());
        for (child, choice) in &desired {
            if children.contains(child) {
                self.revive(child);
                continue;
            }
            // A name that left and differs only in capitals can not have a file too.
            let old = children.iter().find(|old| old.eq_ignore_ascii_case(child));
            if let Some(old) = old {
                self.remove_page(old);
                taken.remove(&old.to_lowercase());
            }
            if self.room_for_a_page() && taken.insert(child.to_lowercase()) {
                self.add_answer(name, child, &question, choice);
            }
        }
    }

    /// The name of the answer page `name` is not in its list: the page says so until
    /// `until`.
    fn leave(&mut self, name: &str, until: SystemTime) {
        let (now, revision) = (self.now(), self.revision);
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        let Some(answer) = &mut page.answer else {
            return;
        };
        if answer.left.is_some() {
            return;
        }
        answer.left = Some(Gone { since: now, until });
        let left = Left {
            question: answer.question.clone(),
            choice: answer.choice.clone(),
            since: now,
        };
        (page.drive, page.dirty, page.landed) = (None, false, revision);
        page.checks.clear();
        page.missing.clear();
        page.failed_with.clear();
        page.unsaid = None;
        if page.blocked.take().is_some() {
            self.notes.release(name);
        }
        (page.basis, page.error) = (Basis::Fixed(State::Left(left)), None);
        self.values.drop_user(name);
        if self.jobs.remove(name) {
            self.outstanding -= 1;
        }
        self.render(name);
    }

    /// The answer page `name` is in its list: it is a normal page.
    fn revive(&mut self, name: &str) {
        let revision = self.revision;
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        let Some(answer) = &mut page.answer else {
            return;
        };
        if answer.left.take().is_some() {
            (page.basis, page.landed, page.next) = (Basis::Nothing, revision, None);
            page.dirty = true;
        }
        page.dirty |= answer.asked_again;
    }

    /// The answer pages whose time after they left is over.
    pub(super) fn expire(&mut self, now: SystemTime) {
        let over: Vec<(String, String)> = self
            .pages
            .iter()
            .filter_map(|(name, page)| {
                let answer = page.answer.as_ref()?;
                answer.left.filter(|left| left.until <= now)?;
                Some((name.clone(), answer.list.clone()))
            })
            .collect();
        for (name, list) in over {
            self.notes.release(&name);
            self.remove_page(&name);
            // Its place can go to a name that had none.
            self.sync_family(&list);
        }
    }

    /// The compile of the answer page `name` said that its answer is not one of the
    /// list. The list says whether the name left, so it is made again. `false`: the
    /// list was made and still has the name, so the page has an error.
    pub(super) fn answer_refused(&mut self, name: &str) -> bool {
        let Some(page) = self.pages.get_mut(name) else {
            return false;
        };
        let Some(answer) = &mut page.answer else {
            return false;
        };
        let first = !std::mem::replace(&mut answer.asked_again, true);
        let list = answer.list.clone();
        let Some(parent) = self.pages.get_mut(&list) else {
            return false;
        };
        parent.dirty |= first;
        let waits = parent.dirty || parent.drive.is_some();
        if waits {
            if let Some(page) = self.pages.get_mut(name) {
                page.drive = None;
            }
        }
        waits
    }

    /// A compile of the page with `ask:` had no answer: it gives the list of the answer
    /// pages, or it says that the page has no file for each answer.
    pub(super) fn asked(&mut self, asked: Asked) {
        let Asked {
            name,
            revision,
            files,
            day,
            values,
            caches,
            read,
            read_local,
            list_entry,
            questions,
        } = asked;
        let name = name.as_str();
        // A list that a secret opened makes no file: each name of one would hold a part
        // of the answer.
        let opened = list_entry.as_ref().is_some_and(|entry| {
            let page = self.pages.get(name);
            page.is_some_and(|page| self.rights.grant.opened_by_secret(&page.sends, entry))
        });
        let list = match questions.as_slice() {
            [question] if !self.asked_only && !opened => match &question.choices {
                AskChoices::List(choices) => Some((question.name.clone(), choices.clone())),
                AskChoices::FreeText => None,
                // A list that is not known is not an empty list.
                _ => {
                    let broken = Basis::Fixed(fixed("mds::ask", self.now()));
                    let error = "the list of the question is not known".to_owned();
                    return self.land(name, revision, broken, Some(error));
                }
            },
            _ => None,
        };
        // A page with no list refreshes no value: no new one changes its text.
        let uses: Vec<(RequestId, DeclaredCache)> = values
            .keys()
            .filter(|_| list.is_some())
            .filter_map(|id| Some((*id, *caches.get(id)?)))
            .collect();
        match self.values.set_uses_of(self.rights.mark, name, &uses) {
            Ok(()) => {}
            Err(ValueError::Stale) => {
                self.stale = true;
                return;
            }
            // Its request was forgotten: a new compile names it again.
            Err(ValueError::NotNamed) => {
                if let Some(page) = self.pages.get_mut(name) {
                    (page.drive, page.dirty) = (None, true);
                }
                return;
            }
            Err(error) => {
                let broken = Basis::Fixed(fixed("mds::resource_limit", self.now()));
                return self.land(name, revision, broken, Some(safe_inline(&error)));
            }
        }
        let Some((question, choices)) = list else {
            self.no_list(name);
            let state = State::NeedsAnswers {
                page: name.to_owned(),
                questions: questions
                    .into_iter()
                    .map(|question| question.name)
                    .collect(),
                more: Body(String::new()),
            };
            return self.land(name, revision, Basis::Fixed(state), None);
        };
        let now = self.now();
        let changed = values
            .iter()
            .any(|(&id, (_, given))| super::has_changed(&self.values, self.rights.mark, id, given));
        let used: Vec<Used> = values
            .into_iter()
            .map(|(id, (source, given))| Used { id, source, given })
            .collect();
        // A list from the template or from a local file has the lifetime of local files.
        let lifetime = used
            .iter()
            .filter(|used| Some(&used.source.name) == list_entry.as_ref())
            .filter_map(|used| used.given.end?.duration_since(used.given.checked).ok())
            .min()
            .unwrap_or(LOCAL_LIFETIME);
        let local_read = read
            .iter()
            .filter_map(|key| files.read_at(key))
            .min()
            .unwrap_or(now);
        let listing = Listing {
            used,
            day,
            local_read,
            read_local,
            read_again: false,
        };
        self.new_list(name, question, choices, lifetime);
        if let Some(page) = self.pages.get_mut(name) {
            page.read = read;
            page.dirty |= changed;
        }
        self.land(name, revision, Basis::List(Box::new(listing)), None);
    }

    fn new_list(&mut self, name: &str, question: String, choices: Vec<String>, lifetime: Duration) {
        let wait = self.now().checked_add(FIRST_LIST);
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        let written = page.shown.is_some();
        let family = page.family.get_or_insert_with(Family::default);
        if family.choices.is_empty() && !written {
            family.first_wait = wait;
        }
        family.known = true;
        family.question = question;
        family.choices = choices;
        family.lifetime = lifetime;
        self.sync_family(name);
    }

    /// The page `name` has no list: each of its answer pages leaves.
    pub(super) fn no_list(&mut self, name: &str) {
        let Some(page) = self.pages.get_mut(name) else {
            return;
        };
        let Some(family) = &mut page.family else {
            return;
        };
        family.known = true;
        family.choices.clear();
        family.first_wait = None;
        let empty = family.children.is_empty();
        if empty {
            page.family = None;
        }
        self.sync_family(name);
    }

    /// The answer page of `choice` for `question` of the page `name`, when it has a file.
    pub(super) fn file_of(&self, name: &str, question: &str, choice: &str) -> Option<String> {
        let family = self.pages.get(name)?.family.as_ref()?;
        let listed = family.known
            && family.question == question
            && family.choices.iter().any(|known| known == choice);
        let child = answer_page(name, question, choice).ok()?;
        if !listed || !family.children.contains(&child) {
            return None;
        }
        let page = self.pages.get(&child)?;
        let in_list = page
            .answer
            .as_ref()
            .is_some_and(|answer| answer.left.is_none());
        (in_list && page.refused.is_none()).then_some(child)
    }

    /// The lines of the answer pages of `name` whose name left.
    fn left_lines(&self, name: &str) -> Vec<String> {
        let Some(family) = self.pages.get(name).and_then(|page| page.family.as_ref()) else {
            return Vec::new();
        };
        family
            .children
            .iter()
            .filter_map(|child| {
                let page = self.pages.get(child)?;
                let answer = page.answer.as_ref()?;
                let left = answer.left?;
                let state = State::Left(Left {
                    question: answer.question.clone(),
                    choice: answer.choice.clone(),
                    since: left.since,
                });
                let link = page.shown.as_ref().map(|_| link(name, child));
                Some(line(&answer.choice, link.as_deref(), &one_line(&state)))
            })
            .collect()
    }

    /// The text of the list page `name` at `now`, and the first end of the answers that
    /// it shows.
    fn list_of(&self, name: &str, now: SystemTime) -> (String, Option<SystemTime>) {
        let Some(family) = self.pages.get(name).and_then(|page| page.family.as_ref()) else {
            return (String::new(), None);
        };
        let mut first: Option<SystemTime> = None;
        let mut lines = Vec::with_capacity(family.choices.len());
        for choice in &family.choices {
            let child = match answer_page(name, &family.question, choice) {
                Ok(child) => child,
                Err(why) => {
                    lines.push(no_page(choice, &NoPage::Bad(why)));
                    continue;
                }
            };
            let page = self
                .pages
                .get(&child)
                .filter(|_| family.children.contains(&child));
            let Some(page) = page else {
                let lower = child.to_lowercase();
                let other = self
                    .pages
                    .keys()
                    .find(|other| other.to_lowercase() == lower);
                let why = other.map_or(NoPage::Full, |other| NoPage::Taken(other.clone()));
                lines.push(no_page(choice, &why));
                continue;
            };
            let failed = page.shown.is_none() && (page.refused.is_some() || page.error.is_some());
            let (mut text, end) = answer_text(page.shown.as_ref(), failed, now);
            // No text of a secret page is on another page.
            if page.secret && page.shown.is_some() {
                SEE_THE_PAGE.clone_into(&mut text);
            }
            first = first.into_iter().chain(end).min();
            let link = page.shown.as_ref().map(|_| link(name, &child));
            lines.push(line(choice, link.as_deref(), &text));
        }
        lines.extend(self.left_lines(name));
        (list_text(name, &family.question, &lines), first)
    }

    /// What the list page `name` says at `now`.
    pub(super) fn list_state(
        &self,
        name: &str,
        listing: &Listing,
        now: SystemTime,
    ) -> Result<State, Refused> {
        let (text, first) = self.list_of(name, now);
        let values: Vec<PageValue> = listing
            .used
            .iter()
            .map(|used| page_value(used.source.clone(), &self.shows(used)))
            .collect();
        // The list page decides: a reader acts on what it shows.
        let state = Compiled {
            output: &CompiledOutput::Markdown(text),
            decides: true,
            read_today: false,
            day: listing.day,
            on_fault: None,
            has_ask: true,
            read_local: listing.read_local,
            local_read: listing.local_read,
            values: &values,
            shown_day: None,
        }
        .state(now)?;
        Ok(match state {
            State::Now {
                body,
                good: Good::Until(end),
            } => State::Now {
                body,
                good: Good::Until(first.map_or(end, |first| first.min(end))),
            },
            state => state,
        })
    }

    /// `state` with the lines of the names that left, for a page that has no list now.
    pub(super) fn with_left(&self, name: &str, state: State) -> State {
        let lines = self.left_lines(name);
        if lines.is_empty() {
            return state;
        }
        state.with_lines(&format!("{}\n", lines.join("\n")))
    }

    /// Whether the first text of the list page `name` still waits for an answer page.
    fn waits_for_answers(&mut self, name: &str, now: SystemTime) -> bool {
        let Some(page) = self.pages.get(name) else {
            return false;
        };
        let Some(family) = &page.family else {
            return false;
        };
        let Some(until) = family.first_wait else {
            return false;
        };
        let open = |child: &String| {
            self.pages.get(child).is_some_and(|page| {
                page.answer
                    .as_ref()
                    .is_some_and(|answer| answer.left.is_none())
                    && page.shown.is_none()
                    && page.error.is_none()
                    && page.refused.is_none()
            })
        };
        let waits = now < until
            && page.shown.is_none()
            && matches!(page.basis, Basis::List(_))
            && family.children.iter().any(open);
        if let Some(page) = self.pages.get_mut(name) {
            if waits {
                page.next = Some(until);
            } else if let Some(family) = &mut page.family {
                family.first_wait = None;
            }
        }
        waits
    }

    /// The end of one round: make each list page one time, and show it with its answer
    /// pages.
    pub(super) fn flush(&mut self) {
        let now = self.now();
        for name in std::mem::take(&mut self.relist) {
            if !self.waits_for_answers(&name, now) {
                self.render_now(&name);
            }
        }
        self.show_held();
    }

    /// Switch the snapshot to the pages whose show waited.
    pub(super) fn show_held(&mut self) {
        if self.unshown.is_empty() {
            return;
        }
        for name in std::mem::take(&mut self.unshown) {
            self.keep_view(&name);
        }
        self.switch();
    }
}
