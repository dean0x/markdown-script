//! A page for each answer: the names of the answer pages and the text of the list page.
//!
//! A template with one question and a list of choices gives no page of its own answer.
//! Its page is a list with one line for each choice, and each good choice has a page
//! below it. All functions here are pure; the publisher keeps the pages.

use std::fmt::{self, Write as _};
use std::time::SystemTime;

use crate::notice::{ended, notice};
use crate::page::{safe_label, Good, State};
use crate::snapshot::Shown;
use crate::text::{command_word, safe_inline};

/// The most pages of one folder, answer pages counted.
pub const MAX_PAGES: usize = 2000;
/// The most characters of the short text of an answer in a list.
pub const MAX_SUMMARY: usize = 300;
/// The most bytes of a question or a choice in a file name.
const MAX_PART: usize = 64;
/// The file names that Windows keeps for its devices.
const DEVICES: [&str; 4] = ["con", "prn", "aux", "nul"];

pub(crate) const SEE_THE_PAGE: &str = "see the page";
const NO_ANSWER_YET: &str = "No answer yet.";
/// The status names a page that could not be written to disk, and not one that the engine
/// could not make.
const NOT_WRITTEN: &str = "This page was not written. If `mds status` names it, it shows why.";

/// Why a question or a choice can not be a part of a file name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadName {
    Question,
    Choice,
    Device,
}

/// Why a name of a list has no page.
#[derive(Clone, PartialEq, Eq)]
pub enum NoPage {
    Bad(BadName),
    /// Another page of the folder has this name.
    Taken(String),
    /// The folder has [`MAX_PAGES`] pages.
    Full,
}

impl fmt::Debug for NoPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bad(why) => f.debug_tuple("Bad").field(why).finish(),
            // The name of the page is made from a value.
            Self::Taken(_) => f.write_str("Taken"),
            Self::Full => f.write_str("Full"),
        }
    }
}

fn is_question(question: &str) -> bool {
    (1..=MAX_PART).contains(&question.len())
        && question
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(crate) fn is_device(choice: &str) -> bool {
    DEVICES.contains(&choice)
        || choice
            .strip_prefix("com")
            .or_else(|| choice.strip_prefix("lpt"))
            .is_some_and(|number| matches!(number.as_bytes(), [b'1'..=b'9']))
}

/// The name of the page of the answer `choice` to the question `question` of the page
/// `page`.
///
/// # Errors
///
/// [`BadName`]: the choice is not `[a-z0-9][a-z0-9_-]{0,63}` or is a device name, or the
/// question is not a word of at most 64 characters.
pub fn answer_page(page: &str, question: &str, choice: &str) -> Result<String, BadName> {
    if !is_question(question) {
        return Err(BadName::Question);
    }
    let small = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    let good = choice.len() <= MAX_PART
        && choice.bytes().next().is_some_and(small)
        && choice
            .bytes()
            .all(|byte| small(byte) || byte == b'_' || byte == b'-');
    if !good {
        return Err(BadName::Choice);
    }
    if is_device(choice) {
        return Err(BadName::Device);
    }
    Ok(format!("{page}/{question}-{choice}"))
}

/// The question and the choice of `name`, if it is the name of an answer page of `page`.
#[must_use]
pub fn parts_of<'a>(page: &str, name: &'a str) -> Option<(&'a str, &'a str)> {
    let file = name.strip_prefix(page)?.strip_prefix('/')?;
    // A question has no `-`, so the first one ends it.
    let (question, choice) = file.split_once('-')?;
    answer_page(page, question, choice)
        .is_ok()
        .then_some((question, choice))
}

// ── The short text ──────────────────────────────────────────────────────────

/// A line of `=` or of `-` that makes the line before it a heading.
fn is_underline(line: &str) -> bool {
    let marks = line.trim();
    !marks.is_empty()
        && (marks.bytes().all(|byte| byte == b'=') || marks.bytes().all(|byte| byte == b'-'))
}

fn is_list_item(line: &str) -> bool {
    let tail = |tail: &str| tail.is_empty() || tail.starts_with([' ', '\t']);
    if let Some(after) = line.strip_prefix(['-', '*', '+']) {
        return tail(after);
    }
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    (1..=9).contains(&digits) && line[digits..].strip_prefix(['.', ')']).is_some_and(tail)
}

fn is_break(line: &str) -> bool {
    let marks: Vec<u8> = line.bytes().filter(|byte| !b" \t".contains(byte)).collect();
    marks.len() >= 3 && b"-*_".contains(&marks[0]) && marks.iter().all(|byte| *byte == marks[0])
}

fn is_table_rule(line: &str) -> bool {
    line.contains('-') && line.contains('|') && line.chars().all(|c| "|-: \t".contains(c))
}

/// A line that starts a block that is no paragraph.
fn starts_block(line: &str) -> bool {
    if line.starts_with("    ") || line.starts_with('\t') {
        return true;
    }
    let text = line.trim_start();
    text.starts_with(['#', '>', '<', '|'])
        || text.starts_with("```")
        || text.starts_with("~~~")
        || is_list_item(text)
        || is_break(text)
}

/// The first paragraph after the header and the first heading of `body`, on one line.
/// `None`: it is longer than [`MAX_SUMMARY`] characters, or the first block is no
/// paragraph. A paragraph is never cut.
#[must_use]
pub fn summary(body: &str) -> Option<String> {
    let body = mds::header_end(body).map_or(body, |end| &body[end..]);
    let mut lines = body.lines().peekable();
    let blank = |line: &&str| line.trim().is_empty();
    while lines.next_if(blank).is_some() {}
    let mut first = lines.next()?;
    let atx = first.trim_start().starts_with('#') && !first.starts_with("    ");
    let setext = !starts_block(first) && lines.peek().is_some_and(|next| is_underline(next));
    if atx || setext {
        if setext {
            lines.next();
        }
        while lines.next_if(blank).is_some() {}
        first = lines.next()?;
    }
    if starts_block(first) {
        return None;
    }
    let mut text = first.trim().to_owned();
    for line in lines {
        if line.trim().is_empty() {
            break;
        }
        // The text before is then a heading or the head of a table.
        if is_underline(line) || is_table_rule(line) {
            return None;
        }
        // A line with an indent goes on with the paragraph.
        if !line.starts_with("    ") && starts_block(line) {
            break;
        }
        text.push(' ');
        text.push_str(line.trim());
        if text.len() > MAX_SUMMARY * 4 {
            return None;
        }
    }
    // An open comment would hide the lines after this one from some readers.
    let fits = text.chars().count() <= MAX_SUMMARY && !text.contains("<!--");
    fits.then(|| safe_inline(text))
}

// ── The lines of a list ─────────────────────────────────────────────────────

/// The link from the file of the page `list` to the file of its answer page `answer`.
#[must_use]
pub fn link(list: &str, answer: &str) -> String {
    let folder = list.rfind('/').map_or(0, |slash| slash + 1);
    let mut link = String::new();
    for character in answer[folder.min(answer.len())..].chars() {
        let plain = character.is_ascii_alphanumeric()
            || "-._~/".contains(character)
            || !character.is_ascii() && !character.is_whitespace() && !character.is_control();
        if plain {
            link.push(character);
        } else {
            let mut bytes = [0; 4];
            for byte in character.encode_utf8(&mut bytes).bytes() {
                // A write to a `String` does not fail.
                let _ = write!(link, "%{byte:02X}");
            }
        }
    }
    link.push_str(".md");
    link
}

/// One line of a list. `name` and `text` are safe for a line.
#[must_use]
pub fn line(name: &str, link: Option<&str>, text: &str) -> String {
    match link {
        Some(link) => format!("- [{name}]({link}): {text}"),
        None => format!("- {name}: {text}"),
    }
}

/// The line of a name of a list that has no page.
#[must_use]
pub fn no_page(choice: &str, why: &NoPage) -> String {
    let text = match why {
        NoPage::Bad(BadName::Question) => {
            "No page. The name of the question can not be a part of a file name.".to_owned()
        }
        NoPage::Bad(BadName::Choice) => {
            "No page. A name for a page has 1 to 64 of a-z, 0-9, `_` and `-`, and starts with \
             a letter or a digit."
                .to_owned()
        }
        NoPage::Bad(BadName::Device) => "No page. Windows keeps this file name.".to_owned(),
        NoPage::Taken(name) => format!("No page. Another page has the name {}.", safe_label(name)),
        NoPage::Full => "No page. The folder has too many pages.".to_owned(),
    };
    line(&safe_label(choice), None, &text)
}

/// The text of the list page `page` of the question `question`, with `lines` in their
/// order.
#[must_use]
pub fn list_text(page: &str, question: &str, lines: &[String]) -> String {
    let mut text = format!("# {}: one answer for each {question}\n\n", safe_label(page));
    for line in lines {
        text.push_str(line);
        text.push('\n');
    }
    text
}

/// The command that reads one answer of the page `page` with the questions `questions`.
/// `None`: a name of them can not be in a command that each shell reads.
#[must_use]
pub fn command(page: &str, questions: &[String]) -> Option<String> {
    let mut command = format!("mds read {}", command_word(&format!("{page}.md"))?);
    for question in questions {
        let answer = command_word(&format!("{question}=VALUE"))?;
        // A write to a `String` does not fail.
        let _ = write!(command, " --ask {answer}");
    }
    Some(command)
}

/// What a list says of the answer page that shows `shown`, and until when that is so.
/// `failed`: the page was never written, and it will not be without a change.
#[must_use]
pub fn answer_text(
    shown: Option<&Shown>,
    failed: bool,
    now: SystemTime,
) -> (String, Option<SystemTime>) {
    let Some(shown) = shown else {
        let text = if failed { NOT_WRITTEN } else { NO_ANSWER_YET };
        return (text.to_owned(), None);
    };
    let short = |body: &str| summary(body).unwrap_or_else(|| SEE_THE_PAGE.to_owned());
    match &shown.state {
        State::Now {
            body,
            good: Good::Until(end),
        } if *end > now => (short(body.text()), Some(*end)),
        // An end that is past never stands behind an answer.
        State::Now {
            good: Good::Until(end),
            ..
        } => (ended(*end), None),
        State::Now { body, .. } => (short(body.text()), None),
        // The name is in the list again, and its page is not made yet.
        State::Left(_) => (NO_ANSWER_YET.to_owned(), None),
        state => (one_line(state), None),
    }
}

/// The notice of a page in `state` as one line.
#[must_use]
pub fn one_line(state: &State) -> String {
    notice(state).0.replace('\n', " ")
}
