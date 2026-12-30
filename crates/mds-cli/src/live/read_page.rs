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

use super::{environment, tell_other_version, Folder};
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
    let shown = safe_path(page);
    // Only some messages name the folder, and it is looked for one time.
    let folder = || folder_of_page(page);
    match error {
        // The text of a stopped page can hold old values, so this arm comes without it.
        ReadError::NoProgram { .. } => {
            let folder = folder();
            ewriteln!(
                "{}: no answer now, because no program keeps {}. Run {} in a window of its own.",
                safe_inline(&shown),
                safe_inline(folder.name()),
                safe_inline(folder.command("start", ""))
            );
            NO_ANSWER_EXIT
        }
        ReadError::NoAnswer {
            text: Some(text), ..
        } => {
            ewriteln!(
                "{}: {}",
                safe_inline(&shown),
                safe_inline(notice_line(text))
            );
            NO_ANSWER_EXIT
        }
        ReadError::NoAnswer { text: None, .. } => {
            ewriteln!(
                "{}: no answer now. Read it again in a short time, or run {}.",
                safe_inline(&shown),
                safe_inline(folder().command("status", ""))
            );
            NO_ANSWER_EXIT
        }
        ReadError::Silent { why, program } => {
            let folder = folder();
            match program.as_deref().filter(|found| *found != client::PROGRAM) {
                Some(version) => tell_other_version(version, &folder),
                None => ewriteln!(
                    "{}: no answer now: the program of this folder does not answer: {}. {} \
                     shows more.",
                    safe_inline(&shown),
                    safe_inline(why),
                    safe_inline(folder.command("status", ""))
                ),
            }
            NO_ANSWER_EXIT
        }
        ReadError::TooManyReaders => {
            ewriteln!(
                "{}: no answer now: {}. Read it again in a short time.",
                safe_inline(&shown),
                safe_inline(error)
            );
            NO_ANSWER_EXIT
        }
        ReadError::NeedsYes { .. } => {
            ewriteln!(
                "{}: needs a yes before it reads a network address. A person must run {} in a \
                 terminal. A program must not do this for them.",
                safe_inline(&shown),
                safe_inline(folder().command("allow", ""))
            );
            NEEDS_YES_EXIT
        }
        ReadError::NeedsStart { why, .. } => {
            ewriteln!(
                "{}: needs a new start of its live folder before it reads a network address. A \
                 person must stop the program of {} and start it again with `--allow-net`. A \
                 program must not do this for them.",
                safe_inline(&shown),
                safe_inline(folder().name())
            );
            if let Some(why) = why {
                ewriteln!("  {}", safe_inline(why));
            }
            NEEDS_YES_EXIT
        }
        ReadError::NeedsSecret { why, .. } => {
            ewriteln!(
                "{}: needs a secret before it reads a network address. A program must not set \
                 it for a person.",
                safe_inline(&shown)
            );
            if let Some(why) = why {
                ewriteln!("  {}", safe_inline(why));
            }
            NEEDS_YES_EXIT
        }
        ReadError::NeedsValue {
            title,
            questions,
            why,
            list,
            ..
        } => {
            // An answer that left its list is asked for at the page of the list.
            let asked = match list {
                Some(list) => folder().typed.join(format!("{list}.md")),
                None => page.to_owned(),
            };
            ewriteln!(
                "{}: \"{}\" needs a value for a question.",
                safe_inline(&shown),
                safe_inline(title)
            );
            tell_questions(&asked, questions, why.as_deref(), answers);
            NEEDS_VALUE_EXIT
        }
        ReadError::Template { why, text, .. } => {
            ewriteln!(
                "{}: {}",
                safe_inline(&shown),
                safe_inline(notice_line(text))
            );
            if let Some(why) = why {
                ewriteln!("  {}", safe_inline(why));
            }
            1
        }
        ReadError::NoSuchPage => {
            ewriteln!(
                "{}: the live folder has no page of this name. {} shows its pages.",
                safe_inline(&shown),
                safe_inline(folder().command("status", ""))
            );
            1
        }
        ReadError::NotInLiveFolder => {
            ewriteln!(
                "{}: is not in a live folder. A live folder is a folder that `mds start` keeps \
                 current.",
                safe_inline(&shown)
            );
            2
        }
        // Also an error of an engine, which this command does not open.
        _ => {
            ewriteln!("{}: {}", safe_inline(&shown), safe_inline(error));
            2
        }
    }
}

/// The question with its choices, and the lines of the template that use it.
fn tell_question(question: &Question, problem: Option<&str>) {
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
    ewriteln!(
        "  ask `{}`{}",
        safe_inline(&question.name),
        safe_inline(rest)
    );
    for used in &question.uses {
        ewriteln!(
            "    line {}: {}",
            safe_inline(used.line),
            safe_inline(&used.text)
        );
    }
    if question.more_uses > 0 {
        ewriteln!("    and {} more", safe_inline(question.more_uses));
    }
    // Of a list with no choice the program told the name only.
    let told = question.kind != QuestionKind::List || !question.choices.is_empty();
    if told && question.uses.is_empty() {
        ewriteln!("    no line of the template uses this question");
    }
}

/// Show each question that has no good answer in `answers`, and print the command that
/// reads `page` with an answer for each.
fn tell_questions(
    page: &Path,
    questions: &[Question],
    why: Option<&str>,
    answers: &[(&str, &str)],
) {
    let names: Vec<&str> = questions
        .iter()
        .map(|question| question.name.as_str())
        .collect();
    let not_known = answers.iter().any(|(name, _)| !names.contains(name));
    // Each word of the command; `None` when one of them can not be in a ready command.
    let mut command = command_path(page).map(|page| format!("mds read {page}"));
    let mut open = 0;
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
            open += 1;
            tell_question(asked, problem);
        }
        let answer = command_word(&format!("{question}={value}"));
        command = command
            .zip(answer)
            .map(|(command, answer)| format!("{command} --ask {answer}"));
    }
    if let Some(why) = why.filter(|_| not_known || open == 0) {
        ewriteln!("  {}", safe_inline(why));
    }
    let Some(command) = command else {
        ewriteln!(
            "To answer, run `mds read` for the page {} with `--ask name=VALUE` for each of: {}.",
            safe_inline(safe_path(page)),
            safe_inline(names.join(", "))
        );
        return;
    };
    if open == 0 {
        ewriteln!("To answer, run:");
    } else {
        ewriteln!("To answer, put a value in the place of each VALUE:");
    }
    ewriteln!("  {}", safe_inline(&command));
}
