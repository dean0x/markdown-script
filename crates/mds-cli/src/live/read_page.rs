//! `mds read`: print one live page, or say why it has no good text. It asks the program
//! that keeps the folder, so it makes nothing and starts nothing.
//!
//! Standard output gets the text of a good page and nothing else: a script that takes
//! the output never takes a text that is not good.

use std::path::{Path, PathBuf};

use mds_runtime::client;
use mds_runtime::read::{holding_folder, read_program, ReadError};
use mds_runtime::text::{command_path, command_word};
use mds_runtime::{Question, QuestionKind};

use super::{environment, other_version, Folder};
use crate::build::{emit_duplicate_answer_warnings, RuntimeInputs};
use crate::output::{
    ewriteln, safe_inline, safe_path, write_stdout, NEEDS_VALUE_EXIT, NEEDS_YES_EXIT,
    NO_ANSWER_EXIT,
};

/// The most folders above a page that are looked at for the folder as typed.
const MAX_ABOVE: usize = 512;

/// The result is the exit code.
pub(crate) fn run_read(page: &Path, answers: Vec<String>, quiet: bool) -> miette::Result<i32> {
    let runtime = RuntimeInputs::from_flags(answers, None)?;
    emit_duplicate_answer_warnings(&runtime, quiet);
    let mut answers: Vec<(&str, &str)> = runtime
        .answers
        .iter()
        .flat_map(|answers| answers.iter())
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    answers.sort_unstable();
    match read_program(page, &answers) {
        Ok(reading) => {
            write_stdout(reading.text.as_bytes()).into_batch_result()?;
            Ok(0)
        }
        Err(error) => Ok(explain(page, &answers, &error)),
    }
}

/// The live folder of `page`, as typed when a part of the typed path is that folder.
pub(super) fn folder_of_page(page: &Path) -> Folder {
    let Some(live) = holding_folder(environment, page) else {
        return Folder {
            typed: PathBuf::from("."),
            path: PathBuf::from("."),
        };
    };
    let path = live.path().to_owned();
    let typed = page
        .ancestors()
        .skip(1)
        .take(MAX_ABOVE)
        .map(|above| match above.as_os_str().is_empty() {
            true => Path::new("."),
            false => above,
        })
        .find(|above| above.canonicalize().is_ok_and(|found| found == path))
        .map_or_else(|| path.clone(), Path::to_owned);
    Folder { typed, path }
}

/// The notice of a page as one line, without the last line of a page file.
fn notice_line(text: &str) -> String {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with("<!-- live page"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Say on standard error why `page` gives no text, and give the exit code.
fn explain(page: &Path, answers: &[(&str, &str)], error: &ReadError) -> i32 {
    // Only some messages name the folder, and it is looked for one time.
    let folder = || folder_of_page(page);
    let why = why_no_text(page, Reader::Terminal(answers), &folder, error);
    for line in why.lines {
        ewriteln!("{}", safe_inline(line));
    }
    why.code
}

/// Who reads why a page gives no text, with the answers that the reader gave.
#[derive(Clone, Copy)]
pub(super) enum Reader<'a> {
    /// A person or a script at a terminal.
    Terminal(&'a [(&'a str, &'a str)]),
    /// An agent, which calls the tools of `mds mcp`.
    Agent(&'a [(&'a str, &'a str)]),
}

/// Why a page gives no text, and the exit code of `mds read` for it. The reader of the
/// lines makes each safe to show.
pub(super) struct Why {
    pub(super) lines: Vec<String>,
    pub(super) code: i32,
}

/// The one owner of the words for a page that gives no text to use.
pub(super) fn why_no_text(
    page: &Path,
    reader: Reader<'_>,
    folder: &dyn Fn() -> Folder,
    error: &ReadError,
) -> Why {
    let shown = safe_path(page);
    let agent = matches!(reader, Reader::Agent(_));
    let again = if agent {
        "Call the tool again"
    } else {
        "Read it again"
    };
    let mut lines = Vec::new();
    let code = match error {
        // The text of a stopped page can hold old values, so this arm comes without it.
        ReadError::NoProgram { .. } => {
            let folder = folder();
            let start = folder.command("start", "");
            let run = if agent {
                format!(
                    "A person must run {start} in a window of its own. A program must not do \
                     this for them."
                )
            } else {
                format!("Run {start} in a window of its own.")
            };
            lines.push(format!(
                "{shown}: no answer now, because no program keeps {}. {run}",
                folder.name()
            ));
            NO_ANSWER_EXIT
        }
        ReadError::NoAnswer {
            text: Some(text), ..
        } => {
            lines.push(format!("{shown}: {}", notice_line(text)));
            NO_ANSWER_EXIT
        }
        ReadError::NoAnswer { text: None, .. } => {
            lines.push(format!(
                "{shown}: no answer now. {again} in a short time, or run {}.",
                folder().command("status", "")
            ));
            NO_ANSWER_EXIT
        }
        ReadError::Silent { why, program } => {
            let folder = folder();
            match program.as_deref().filter(|found| *found != client::PROGRAM) {
                Some(version) => {
                    lines.push(other_version(version, &folder));
                    if agent {
                        lines.push("A program must not do this for them.".to_owned());
                    }
                }
                None => lines.push(format!(
                    "{shown}: no answer now: the program of this folder does not answer: \
                     {why}. {} shows more.",
                    folder.command("status", "")
                )),
            }
            NO_ANSWER_EXIT
        }
        ReadError::TooManyReaders => {
            lines.push(format!(
                "{shown}: no answer now: {}. {again} in a short time.",
                safe_inline(error)
            ));
            NO_ANSWER_EXIT
        }
        ReadError::NeedsYes { .. } => {
            lines.push(format!(
                "{shown}: needs a yes before it reads a network address. A person must run {} \
                 in a terminal. A program must not do this for them.",
                folder().command("allow", "")
            ));
            NEEDS_YES_EXIT
        }
        ReadError::NeedsStart { why, .. } => {
            lines.push(format!(
                "{shown}: needs a new start of its live folder before it reads a network \
                 address. A person must stop the program of {} and start it again with \
                 `--allow-net`. A program must not do this for them.",
                folder().name()
            ));
            lines.extend(why.iter().map(|why| format!("  {why}")));
            NEEDS_YES_EXIT
        }
        ReadError::NeedsSecret { why, .. } => {
            lines.push(format!(
                "{shown}: needs a secret before it reads a network address. A program must \
                 not set it for a person."
            ));
            lines.extend(why.iter().map(|why| format!("  {why}")));
            NEEDS_YES_EXIT
        }
        ReadError::NeedsValue {
            title,
            questions,
            why,
            list,
            ..
        } => {
            // An answer that left its list is asked for at the page of the list. The
            // tools of an agent name a page as the folder does.
            let asked = match list {
                Some(list) if agent => PathBuf::from(format!("{list}.md")),
                Some(list) => folder().typed.join(format!("{list}.md")),
                None => page.to_owned(),
            };
            lines.push(format!(
                "{shown}: \"{title}\" needs a value for a question."
            ));
            tell_questions(&mut lines, &asked, questions, why.as_deref(), reader);
            NEEDS_VALUE_EXIT
        }
        ReadError::Template { why, text, .. } => {
            lines.push(format!("{shown}: {}", notice_line(text)));
            lines.extend(why.iter().map(|why| format!("  {why}")));
            1
        }
        ReadError::NoSuchPage => {
            lines.push(format!(
                "{shown}: the live folder has no page of this name. {} shows its pages.",
                folder().command("status", "")
            ));
            1
        }
        ReadError::NotInLiveFolder => {
            lines.push(format!(
                "{shown}: is not in a live folder. A live folder is a folder that `mds \
                 start` keeps current."
            ));
            2
        }
        // Also an error of an engine, which this command does not open.
        _ => {
            lines.push(format!("{shown}: {}", safe_inline(error)));
            2
        }
    };
    Why { lines, code }
}

/// The question with its choices, and the lines of the template that use it.
fn tell_question(lines: &mut Vec<String>, question: &Question, problem: Option<&str>) {
    let choices = match question.kind {
        QuestionKind::List => question.choices.join(" | "),
        QuestionKind::FreeText => "free text".to_owned(),
        QuestionKind::Pending => "the choices come after the other answers".to_owned(),
        // A kind of a newer program: its name says all that is known.
        _ => String::new(),
    };
    let mut rest = problem.map_or_else(String::new, |problem| format!(" ({problem})"));
    if !choices.is_empty() {
        rest.push_str(": ");
        rest.push_str(&choices);
    }
    lines.push(format!("  ask `{}`{rest}", question.name));
    for used in &question.uses {
        lines.push(format!("    line {}: {}", used.line, used.text));
    }
    if question.more_uses > 0 {
        lines.push(format!("    and {} more", question.more_uses));
    }
    // Of a list with no choice the program told the name only.
    let told = question.kind != QuestionKind::List || !question.choices.is_empty();
    if told && question.uses.is_empty() {
        lines.push("    no line of the template uses this question".to_owned());
    }
}

/// Add each question that has no good answer, and how the reader gives the answers: for a
/// terminal, the command that reads `page` with an answer for each.
fn tell_questions(
    lines: &mut Vec<String>,
    page: &Path,
    questions: &[Question],
    why: Option<&str>,
    reader: Reader<'_>,
) {
    let (answers, terminal) = match reader {
        Reader::Terminal(answers) => (answers, true),
        Reader::Agent(answers) => (answers, false),
    };
    let names: Vec<&str> = questions
        .iter()
        .map(|question| question.name.as_str())
        .collect();
    let not_known = answers.iter().any(|(name, _)| !names.contains(name));
    // Each word of the command; `None` when one of them can not be in a ready command.
    let mut command = command_path(page).map(|page| format!("mds read {page}"));
    let mut open = Vec::new();
    for asked in questions {
        let question = asked.name.as_str();
        let given = answers.iter().find(|(name, _)| *name == question);
        // The reason names one answer, or none when it is not known which one is wrong.
        let wrong = why.and_then(|why| {
            if why == format!("the answer to `{question}` is wrong") {
                Some("the answer is wrong")
            } else {
                (why == "an answer is wrong").then_some("an answer is wrong")
            }
        });
        let (value, is_open, problem) = match (given, wrong) {
            (None, _) => ("VALUE", true, None),
            (Some(_), Some(wrong)) => ("VALUE", true, Some(wrong)),
            (Some((_, value)), None) => (*value, false, None),
        };
        if is_open {
            open.push(question);
            tell_question(lines, asked, problem);
        }
        let answer = command_word(&format!("{question}={value}"));
        command = command
            .zip(answer)
            .map(|(command, answer)| format!("{command} --ask {answer}"));
    }
    if let Some(why) = why.filter(|_| not_known || open.is_empty()) {
        lines.push(format!("  {why}"));
    }
    if !terminal {
        lines.push(format!(
            "To answer, call read_page for {} with `answers`, which holds a value for each \
             of: {}.",
            safe_path(page),
            names.join(", ")
        ));
        return;
    }
    let Some(command) = command else {
        lines.push(format!(
            "To answer, run `mds read` for the page {} with `--ask name=VALUE` for each of: \
             {}.",
            safe_path(page),
            names.join(", ")
        ));
        return;
    };
    lines.push(if open.is_empty() {
        "To answer, run:".to_owned()
    } else {
        "To answer, put a value in the place of each VALUE:".to_owned()
    });
    lines.push(format!("  {command}"));
}
