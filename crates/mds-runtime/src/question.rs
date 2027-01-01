//! What a reader of a page that needs a value is told about its questions: the title of
//! the page, and for each question its kind, its choices and the lines of the template that
//! use it. The lines are source text of the author, so no value and no answer is in them.
//!
//! No `Debug` shows a choice or a line: a choice can be a value.

use std::fmt;
use std::sync::Arc;

use mds::{AskChoices, AskOutline, AskQuestion};
use serde::{Deserialize, Serialize};

use crate::snapshot::Asks;

/// A question of a page that needs a value.
#[non_exhaustive]
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    /// The name that an answer gives.
    pub name: String,
    pub kind: QuestionKind,
    /// The choices of a list; empty for each other kind.
    pub choices: Vec<String>,
    /// The first lines of the template that use the question, in their order.
    pub uses: Vec<Use>,
    /// How many more uses there are.
    pub more_uses: usize,
}

impl Question {
    /// The question `name` of a list of which nothing more is known.
    pub(crate) fn name_only(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            kind: QuestionKind::List,
            choices: Vec::new(),
            uses: Vec::new(),
            more_uses: 0,
        }
    }
}

impl fmt::Debug for Question {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Question")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("choices", &self.choices.len())
            .field("uses", &self.uses)
            .field("more_uses", &self.more_uses)
            .finish()
    }
}

/// What kind of answer a question takes.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    /// One of the choices.
    List,
    /// One line of text.
    FreeText,
    /// One of a list that the page has only after other answers.
    Pending,
}

/// A line of the template that uses a question.
#[non_exhaustive]
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Use {
    /// The line in the template file, from 1.
    pub line: u32,
    /// The line as the source has it, without the space around it. For a use in a `data:`
    /// entry, the name of the entry alone.
    pub text: String,
}

impl fmt::Debug for Use {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Use")
            .field("line", &self.line)
            .finish_non_exhaustive()
    }
}

/// What a reader that must answer is told about the page `page`, from the questions of a
/// compile and the outline of its template.
pub(crate) fn asks_of(page: &str, questions: &[AskQuestion], outline: &AskOutline) -> Arc<Asks> {
    let questions = questions.iter().map(|question| {
        let (kind, choices) = match &question.choices {
            AskChoices::List(choices) => (QuestionKind::List, choices.clone()),
            AskChoices::FreeText => (QuestionKind::FreeText, Vec::new()),
            // Also a kind of a newer core: its choices are not known.
            _ => (QuestionKind::Pending, Vec::new()),
        };
        let used = outline.uses.get(&question.name);
        let lines = used.map_or(&[][..], |used| used.lines.as_slice());
        let uses = lines.iter().map(|(line, text)| Use {
            line: *line,
            text: text.clone(),
        });
        Question {
            name: question.name.clone(),
            kind,
            choices,
            uses: uses.collect(),
            more_uses: used.map_or(0, |used| used.more),
        }
    });
    Arc::new(Asks {
        title: outline.title.clone().unwrap_or_else(|| page.to_owned()),
        questions: questions.collect(),
    })
}
