//! The form of the answers of the address of a live folder: JSON that the server writes
//! and the client reads. Each field is required. A library that reads a page often comes
//! from another install than the program, so a reader of a page ignores a field that it
//! does not know; the status is read by the program that wrote it, and permits no other
//! field.
//!
//! No `Debug` shows the text of a page, its questions or an error.

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::page::State;
use crate::question::Question;

/// The version of this program.
pub const PROGRAM: &str = env!("CARGO_PKG_VERSION");

/// What kind of state a page shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Now,
    Old,
    NoAnswer,
    NeedsYes,
    NeedsStart,
    NeedsSecret,
    NeedsValue,
    Error,
    Stopped,
    Left,
}

impl Kind {
    pub(crate) fn of(state: &State) -> Self {
        match state {
            State::Now { .. } => Self::Now,
            State::Old { .. } => Self::Old,
            State::NoAnswer { .. } => Self::NoAnswer,
            State::NeedsYes { .. } => Self::NeedsYes,
            State::NeedsStart { .. } => Self::NeedsStart,
            State::NeedsSecret { .. } => Self::NeedsSecret,
            State::NeedsAnswers { .. } => Self::NeedsValue,
            State::Broken(_) => Self::Error,
            State::Stopped { .. } => Self::Stopped,
            State::Left(_) => Self::Left,
        }
    }
}

/// One page, all from one snapshot.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageAnswer {
    /// The version of the program that answers.
    pub program: String,
    pub page: String,
    /// `None`: the page was never written, so it has no text.
    #[serde(deserialize_with = "Option::deserialize")]
    pub shown: Option<ShownPage>,
    /// Why the page is not current, for the status.
    #[serde(deserialize_with = "Option::deserialize")]
    pub error: Option<String>,
}

impl fmt::Debug for PageAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PageAnswer")
            .field("program", &self.program)
            .field("page", &self.page)
            .field("shown", &self.shown)
            .field("error", &self.error.is_some())
            .finish()
    }
}

/// The text of a page as its file holds it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShownPage {
    pub state: Kind,
    /// The version of the page, which a wait names.
    pub version: String,
    /// The revision that made it.
    pub revision: u64,
    /// Until when the text is good, as `2026-12-28T12:05:00Z`.
    #[serde(deserialize_with = "Option::deserialize")]
    pub end: Option<String>,
    pub text: String,
    /// The title of a page that needs a value; `None` for each other page.
    #[serde(deserialize_with = "Option::deserialize")]
    pub title: Option<String>,
    /// The questions of a page that needs a value; empty for each other page.
    /// An answer whose name left its list has the question of the list.
    pub questions: Vec<Question>,
}

impl fmt::Debug for ShownPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShownPage")
            .field("state", &self.state)
            .field("version", &self.version)
            .field("revision", &self.revision)
            .field("end", &self.end)
            .finish_non_exhaustive()
    }
}

/// The status of a folder.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderAnswer {
    pub program: String,
    /// The revision of the snapshot that the states of the pages are from.
    pub revision: u64,
    /// The pages of the templates, without the pages of answers.
    pub pages: Vec<PageStatus>,
    /// Templates that are no page, and pages that were not written.
    pub refused: Vec<RefusedPage>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub limit: Option<String>,
    pub kept: Vec<KeptText>,
    pub add_to_ignore: Vec<String>,
    pub faults: Vec<String>,
    /// Why the folder is not watched; `None`: it is.
    #[serde(deserialize_with = "Option::deserialize")]
    pub watching_off: Option<String>,
    pub gone: bool,
    /// The program runs with a list of addresses, so it does not use the stored yes.
    pub allow_net: bool,
}

impl fmt::Debug for FolderAnswer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FolderAnswer")
            .field("program", &self.program)
            .field("revision", &self.revision)
            .field("pages", &self.pages.len())
            .finish_non_exhaustive()
    }
}

/// One page of a [`FolderAnswer`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageStatus {
    pub page: String,
    pub template: String,
    /// `None`: the page was never written.
    #[serde(deserialize_with = "Option::deserialize")]
    pub state: Option<Kind>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub end: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub error: Option<String>,
    /// How many pages of answers of the list of this page have an error.
    pub answer_errors: usize,
    /// The questions that no line of the template uses, for a page with questions.
    pub no_use: Vec<String>,
}

/// A template or a page that gives no file, with the reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefusedPage {
    pub name: String,
    pub why: String,
}

/// An edited text of a page that was kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptText {
    pub page: String,
    /// The private file that holds the text; `None` for a path that JSON can not hold.
    #[serde(deserialize_with = "Option::deserialize")]
    pub file: Option<PathBuf>,
    pub at: String,
    pub bytes: u64,
}
