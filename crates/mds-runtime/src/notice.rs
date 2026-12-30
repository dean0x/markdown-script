//! The text of a live page file: the notice, the text of the page and the last line.
//!
//! A reader has no clock of the engine and often no other help, so the notice says when
//! not to act. Nothing that a source sent is in a notice: a source is named by its entry
//! and origin, and a fault by one of a fixed list of reasons.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mds::Date;

use crate::answers::command;
use crate::page::{
    safe_label, Body, Broken, Cause, Confirmed, Good, Kept, Left, Reason, State, CRASH_CODE,
};
use crate::refresh::{Fault, ValueError};
use crate::secrets::Needed;
use crate::store::{CacheRefused, Full};
use crate::text::safe_inline;

const NEEDS_YES: &str =
    "This page waits for a yes of the owner of this computer. Do not give it for them.";
const NEEDS_START: &str = "This page waits for a new start of its live folder by the owner of \
                           this computer. Do not start it for them.";
const NEEDS_SECRET: &str =
    "This page waits for a secret of the owner of this computer. Do not set it for them.";
const START: &str = "LIVE.md says how a person starts it.";

/// The text of the file of a page in `state`, made from the template `template`.
#[must_use]
pub fn page_text(state: &State, template: &str) -> String {
    let (notice, body) = notice(state);
    assemble(&notice, body.map_or("", |body| body.text()), template)
}

/// The notice of a page in `state`, and the text that goes with it.
pub(crate) fn notice(state: &State) -> (String, Option<&Body>) {
    match state {
        State::Now { body, good } => (current(good), Some(body)),
        State::Old {
            body, cause, from, ..
        } => (old(cause, *from), Some(body)),
        State::NoAnswer { cause } => (no_answer(cause), None),
        State::NeedsYes { kept } => waiting(NEEDS_YES, "the yes", kept.as_ref()),
        State::NeedsStart { kept } => waiting(NEEDS_START, "the new start", kept.as_ref()),
        State::NeedsSecret { needs } => {
            (format!("{NEEDS_SECRET}\n{}", Needed::why_all(needs)), None)
        }
        State::Broken(error) => (broken(error), None),
        State::Stopped { since, kept } => match kept {
            Some(Kept { body, old: fault }) => {
                let mut notice = format!(
                    "NOT LIVE since {}: the engine stopped. This page can be old. {START}",
                    utc(*since)
                );
                if let Some((cause, from)) = fault {
                    let line = match cause {
                        Some(cause) => old(cause, *from),
                        None => format!("OLD: The value below is from {}.", utc(*from)),
                    };
                    notice = format!("{notice}\n{line}");
                }
                (notice, Some(body))
            }
            None => (
                format!(
                    "No answer now. The engine stopped, since {}. Do not use an earlier copy. \
                     {START}",
                    utc(*since)
                ),
                None,
            ),
        },
        State::NeedsAnswers {
            page,
            questions,
            more,
        } => (
            needs_answers(page, questions),
            Some(more).filter(|more| !more.text().is_empty()),
        ),
        State::Left(left) => (no_longer_listed(left), None),
    }
}

/// The notice of a page that waits for a person: `before` names what it waits for.
fn waiting<'a>(notice: &str, before: &str, kept: Option<&'a Kept>) -> (String, Option<&'a Body>) {
    let mut notice = notice.to_owned();
    if let Some((_, from)) = kept.and_then(|kept| kept.old.as_ref()) {
        notice = format!(
            "{notice}\nOLD: The value below is from {}. It gets no new value before {before}.",
            utc(*from)
        );
    }
    (notice, kept.map(|kept| &kept.body))
}

fn needs_answers(page: &str, questions: &[String]) -> String {
    let names: Vec<String> = questions
        .iter()
        .map(|question| format!("`{}`", safe_inline(question)))
        .collect();
    let names = match names.split_last() {
        Some((last, before)) if !before.is_empty() => {
            format!("the questions {} and {last}", before.join(", "))
        }
        _ => format!("the question {}", names.concat()),
    };
    let how = match command(page, questions) {
        Some(command) => format!("Run this command to read one answer: `{command}`"),
        None => format!(
            "To read one answer, run `mds read` for the page {} with `--ask name=VALUE` for \
             each question.",
            safe_inline(format!("{page}.md"))
        ),
    };
    format!("This page has {names}. This file holds no answer. {how}")
}

fn no_longer_listed(left: &Left) -> String {
    format!(
        "No answer now. `{}` is no longer in the list of `{}`, since {}. Do not use an \
         earlier copy.",
        safe_label(&left.choice),
        safe_inline(&left.question),
        utc(left.since)
    )
}

/// The line of an answer whose end is past and whose page does not say so yet.
pub(crate) fn ended(end: SystemTime) -> String {
    format!(
        "No answer now. The answer ended at {}. Do not use an earlier copy.",
        utc(end)
    )
}

fn current(good: &Good) -> String {
    match good {
        Good::Until(end) => format!(
            "Valid until {}. If it is later now, or you can not get the time (date -u), do not \
             act on this page. Read it again; if it is still too old, tell a person that the \
             MDS engine does not run.",
            utc(*end)
        ),
        Good::Confirmed(confirmed) => day_line(confirmed),
    }
}

fn day_line(confirmed: &Confirmed) -> String {
    let Confirmed {
        day,
        today,
        longest,
        once,
    } = confirmed;
    let mut line = String::new();
    if let Some(longest) = longest {
        line = format!(
            "Values were at most {} old at the last check. ",
            span(*longest)
        );
    }
    if *once {
        line.push_str("Some values are read one time and not checked again. ");
    }
    let last = if *today {
        "today"
    } else {
        "today or yesterday"
    };
    format!(
        "{line}Confirmed on {day} (UTC). If that is not {last}, the MDS engine does not run and \
         this page can be old. {START}"
    )
}

/// The source that a notice names, and how many others have a fault.
fn named(cause: &Cause) -> String {
    match cause.more() {
        0 => cause.source().to_owned(),
        more => format!("{} and {more} more", cause.source()),
    }
}

fn old(cause: &Cause, from: SystemTime) -> String {
    if let Some(why) = not_asked(cause.reason()) {
        return format!(
            "OLD: {}: {why}, since {}. The value below is from {}.",
            named(cause),
            utc(cause.since()),
            utc(from)
        );
    }
    let gives = if cause.more() == 0 { "gives" } else { "give" };
    format!(
        "OLD: {} {gives} no answer since {}. The value below is from {}.",
        named(cause),
        utc(cause.since()),
        utc(from)
    )
}

/// The reason of a value that the folder did not ask for: its source is not at fault.
fn not_asked(reason: &Reason) -> Option<String> {
    match reason {
        Reason::Fault(fault) if fault.not_asked() => Some(of_fault(*fault)),
        Reason::Error(error @ (ValueError::Unread | ValueError::Window { .. })) => {
            Some(of_error(error))
        }
        _ => None,
    }
}

fn no_answer(cause: &Cause) -> String {
    format!(
        "No answer now. {}, since {}. Do not use an earlier copy.",
        cause.why(),
        utc(cause.since())
    )
}

impl Cause {
    /// The source and the reason, as a notice says them.
    #[must_use]
    pub fn why(&self) -> String {
        format!("{}: {}", named(self), reason(self.reason()))
    }
}

fn broken(template: &Broken) -> String {
    if template.code == CRASH_CODE {
        return format!(
            "No answer now. The program stopped while it made this page, since {}. The page \
             waits until its template or a file that it reads changes. Do not use an earlier \
             copy.",
            utc(template.since)
        );
    }
    let line = template
        .line
        .map(|number| format!(", line {number}"))
        .unwrap_or_default();
    format!(
        "No answer now. The template of this page has an error ({}{line}), since {}. Do not use \
         an earlier copy. mds read shows the error.",
        safe_label(&template.code),
        utc(template.since)
    )
}

fn reason(reason: &Reason) -> String {
    match reason {
        Reason::NoAnswerInTime => "no answer in time".to_owned(),
        Reason::NotReadAgain => "not read again in time".to_owned(),
        Reason::NotYet => "no answer yet".to_owned(),
        Reason::Fault(fault) => of_fault(*fault),
        Reason::Error(error) => of_error(error),
    }
}

fn of_fault(fault: Fault) -> String {
    match fault {
        Fault::Full(full) => of_full(full).to_owned(),
        // Their texts are fixed: they hold no text of the server.
        Fault::Answer(_) | Fault::Panic | Fault::Unread | Fault::Window => fault.to_string(),
    }
}

fn of_full(full: Full) -> &'static str {
    match full {
        Full::Values => "the folder has too many values",
        Full::Bytes => "the values of the folder are too large",
        Full::Users => "too many pages use values",
        Full::Answers => "the answers on demand use too many values",
    }
}

fn of_error(error: &ValueError) -> String {
    let text = match error {
        ValueError::Stale => "the yes of this folder changed",
        ValueError::Unread => return of_fault(Fault::Unread),
        ValueError::NotNamed => "no page asked for this value",
        ValueError::Cache {
            rule: CacheRefused::Off,
            ..
        } => "a live page can not use `cache: off`",
        ValueError::Cache {
            rule: CacheRefused::TooShort,
            ..
        } => "the `cache` time is too short for a live page",
        ValueError::Full(full) => of_full(*full),
        ValueError::Wait { .. } => "the engine waits before the next request",
        ValueError::Window { .. } => "the folder sent too many requests",
        ValueError::AnswersWindow { .. } => "the answers on demand sent too many requests",
        ValueError::Fault { fault, .. } => return of_fault(*fault),
        ValueError::Stopped => "the engine stopped",
    };
    text.to_owned()
}

/// A lifetime in the largest unit that holds it in whole numbers.
fn span(lifetime: Duration) -> String {
    // Up, so that "at most" stays true.
    let seconds = lifetime
        .as_secs()
        .saturating_add(u64::from(lifetime.subsec_nanos() > 0));
    let (size, unit) = [(86_400, "day"), (3600, "hour"), (60, "minute")]
        .into_iter()
        .find(|(size, _)| seconds % size == 0)
        .unwrap_or((1, "second"));
    let count = seconds / size;
    let many = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{many}")
}

/// `time` as `2026-12-28T12:05:00Z`, rounded down to its second. A time that can not be
/// written reads as one that is long past.
pub fn utc(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).ok();
    match since.zip(Date::of_time(time)) {
        Some((since, day)) => {
            let second = since.as_secs() % 86_400;
            format!(
                "{day}T{:02}:{:02}:{:02}Z",
                second / 3600,
                second / 60 % 60,
                second % 60
            )
        }
        None => "1970-01-01T00:00:00Z".to_owned(),
    }
}

/// Where the notice goes: after the header, else under a first line that is a heading,
/// else at the top.
fn place(body: &str) -> usize {
    if let Some(end) = mds::header_end(body) {
        return end;
    }
    let line = body.split_inclusive('\n').next().unwrap_or_default();
    if is_heading(line.trim_end_matches(['\n', '\r'])) {
        line.len()
    } else {
        0
    }
}

/// A `#` heading: up to three spaces, one to six `#`, then a blank or the end.
fn is_heading(line: &str) -> bool {
    let marks = line.trim_start_matches(' ');
    let tail = marks.trim_start_matches('#');
    line.len() - marks.len() <= 3
        && (1..=6).contains(&(marks.len() - tail.len()))
        && (tail.is_empty() || tail.starts_with([' ', '\t']))
}

/// The notice, with an empty line on each side of it, in the text of the page, and then
/// the last line. The page keeps its own line ends.
fn assemble(notice: &str, body: &str, template: &str) -> String {
    let first = body.split_inclusive('\n').next().unwrap_or_default();
    let line_end = if first.ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let (head, rest) = body.split_at(place(body));

    let mut page = String::with_capacity(body.len() + notice.len() + 128);
    if !head.is_empty() {
        page.push_str(head);
        if !head.ends_with('\n') {
            page.push_str(line_end);
        }
        page.push_str(line_end);
    }
    for line in notice.split('\n') {
        page.push_str(line);
        page.push_str(line_end);
    }
    if !rest.is_empty() {
        if !rest.starts_with('\n') && !rest.starts_with("\r\n") {
            page.push_str(line_end);
        }
        page.push_str(rest);
        if !rest.ends_with('\n') {
            page.push_str(line_end);
        }
    }
    if !page.ends_with("\n\n") && !page.ends_with("\n\r\n") {
        page.push_str(line_end);
    }
    page.push_str(LAST_LINE_START);
    page.push_str(&template_in_last_line(template));
    page.push_str(LAST_LINE_END);
    page.push_str(line_end);
    page
}

/// The last line of a live page is this, the template and [`LAST_LINE_END`].
const LAST_LINE_START: &str = "<!-- live page, made by mds start from ";
const LAST_LINE_END: &str = " -->";

/// The template `template` as the last line of a page names it.
pub(crate) fn template_in_last_line(template: &str) -> String {
    // A `>` in the path would let it close the comment.
    safe_inline(template).replace('>', "%3E")
}

/// The template that the last line of `text` names; `None` when its last line, without
/// the empty space after it, is not that of a live page.
pub(crate) fn last_line_template(text: &[u8]) -> Option<&[u8]> {
    let text = text.trim_ascii_end();
    let line = text.rsplit(|byte| *byte == b'\n').next()?;
    line.strip_prefix(LAST_LINE_START.as_bytes())?
        .strip_suffix(LAST_LINE_END.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_name_that_no_shell_can_quote_gets_no_command() {
        let state = State::NeedsAnswers {
            page: "a$b".to_owned(),
            questions: vec!["env".to_owned()],
            more: Body(String::new()),
        };
        assert_eq!(
            notice(&state).0,
            "This page has the question `env`. This file holds no answer. To read one answer, \
             run `mds read` for the page a$b.md with `--ask name=VALUE` for each question."
        );
    }
}
