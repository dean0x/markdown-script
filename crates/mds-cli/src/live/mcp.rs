//! `mds mcp <folder>`: serve the live pages of one folder to an agent, through two tools
//! that only read. It asks the program that keeps the folder, so it makes no page, starts
//! nothing and gives no yes.
//!
//! The end of the input ends it, also while calls wait.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use mds::MdsError;
use mds_runtime::folder::TEMPLATES;
use mds_runtime::read::{ask_reading, Freshness, ReadError, Reading, FIRST_READ};
use serde_json::{json, Value};

use super::mcp_wire::{
    id_in_use, line_too_long, next_input_line, result_message, short_text, Call, Era, Line,
    Message, Session, MAX_LINE,
};
use super::read_page::{why_no_text, Reader};
use super::{failed, recorded_state, Folder};
use crate::output::{ewriteln, io_cause, safe_inline, safe_path, write_stdout};

/// The most calls that are open at one time.
const MAX_CALLS: usize = 8;
/// The most bytes of the path of a page.
const MAX_PAGE: usize = 1024;
/// The longest request of one call to the program, after which a cancellation is seen.
const SLICE: Duration = Duration::from_secs(1);
/// The pause between two requests of one call.
const PAUSE: Duration = Duration::from_millis(100);
/// How long the calls that are open have after the end of the input.
const LAST_CALLS: Duration = Duration::from_millis(1500);

const NOT_A_PAGE: &str = "This is not a page of this folder. Give `page` as the folder shows \
                          it, such as `ops/deploy.md`.";
const UNCHANGED: &str = "Nothing changed. Call wait_page again with the same `seen` to wait \
                         for a change.";

struct Server {
    folder: Folder,
    /// The calls that can be cancelled, by the key of their id.
    open: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// The calls that take a place, up to their answer.
    calls: AtomicUsize,
    /// The threads of calls that did not end.
    threads: AtomicUsize,
    /// The input ended.
    ending: AtomicBool,
    /// Why standard output can not be written.
    broken: Mutex<Option<MdsError>>,
}

fn lock_of<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `mds mcp`. The result is the exit code.
pub(crate) fn run_mcp(folder: PathBuf) -> Result<i32, MdsError> {
    let server = Arc::new(Server {
        folder: Folder::open(Some(folder))?,
        open: Mutex::default(),
        calls: AtomicUsize::new(0),
        threads: AtomicUsize::new(0),
        ending: AtomicBool::new(false),
        broken: Mutex::default(),
    });
    ewriteln!(
        "mds mcp serves the pages of {} on standard input and output.",
        safe_inline(server.folder.shown())
    );
    let mut session = Session::default();
    let mut input = std::io::stdin().lock();
    // The end of the input ends the loop.
    while lock_of(&server.broken).is_none() {
        let line = next_input_line(&mut input).map_err(|error| {
            failed(format!(
                "cannot read standard input: {}",
                safe_inline(io_cause(&error))
            ))
        })?;
        match line {
            Line::End => break,
            Line::TooLong => server.write_message(&line_too_long()),
            Line::Text(text) => {
                match session.read_message(&text) {
                    Message::Nothing => {}
                    Message::Cancel(key) => server.cancel_call(&key),
                    Message::Answer(message) => server.write_message(&message),
                    Message::Call { id, era, call } => server.begin_call(id, era, call),
                    Message::WrongArguments { id, era, why } => server.write_message(
                        &result_message(&id, era, wrong_arguments(why).protocol_result()),
                    ),
                }
            }
        }
    }
    server.end_of_calls()
}

impl Server {
    /// Write one message as one line.
    fn write_message(&self, message: &Value) {
        let mut line = message.to_string();
        line.push('\n');
        if let Err(error) = write_stdout(line.as_bytes()).into_batch_result() {
            *lock_of(&self.broken) = Some(error);
        }
    }

    fn cancel_call(&self, key: &str) {
        if let Some(stop) = lock_of(&self.open).remove(key) {
            stop.store(true, Ordering::SeqCst);
        }
    }

    /// Start a call in a thread of its own, so that it blocks no other one.
    fn begin_call(self: &Arc<Self>, id: Value, era: Era, call: Call) {
        let key = id.to_string();
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut open = lock_of(&self.open);
            if open.contains_key(&key) {
                drop(open);
                return self.write_message(&id_in_use(&id));
            }
            if self.calls.load(Ordering::SeqCst) >= MAX_CALLS {
                drop(open);
                return self.write_message(&result_message(
                    &id,
                    era,
                    all_places_taken().protocol_result(),
                ));
            }
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.threads.fetch_add(1, Ordering::SeqCst);
            open.insert(key.clone(), Arc::clone(&stop));
        }
        let server = Arc::clone(self);
        let (request, waiting) = (id.clone(), key.clone());
        let spawned = thread::Builder::new().spawn(move || {
            server.serve_call(&request, &waiting, era, &call, &stop);
            server.threads.fetch_sub(1, Ordering::SeqCst);
        });
        if spawned.is_err() {
            lock_of(&self.open).remove(&key);
            self.calls.fetch_sub(1, Ordering::SeqCst);
            self.threads.fetch_sub(1, Ordering::SeqCst);
            self.write_message(&result_message(
                &id,
                era,
                all_places_taken().protocol_result(),
            ));
        }
    }

    fn serve_call(&self, id: &Value, key: &str, era: Era, call: &Call, stop: &AtomicBool) {
        let result = self.tool_result(call, stop);
        // Under the lock of the cancellation: a cancelled call sends nothing.
        let result = {
            let mut open = lock_of(&self.open);
            let cancelled = stop.load(Ordering::SeqCst);
            if !cancelled {
                open.remove(key);
            }
            self.calls.fetch_sub(1, Ordering::SeqCst);
            result.filter(|_| !cancelled)
        };
        if let Some(result) = result {
            let mut message = result_message(id, era, result.protocol_result());
            if message.to_string().len() >= MAX_LINE {
                message = result_message(
                    id,
                    era,
                    self.in_place_of_long(call, result).protocol_result(),
                );
            }
            self.write_message(&message);
        }
    }

    /// Wait a short time for the calls that are open, and give the exit code.
    fn end_of_calls(&self) -> Result<i32, MdsError> {
        self.ending.store(true, Ordering::SeqCst);
        let end = Instant::now() + LAST_CALLS;
        while self.threads.load(Ordering::SeqCst) > 0 && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
        match lock_of(&self.broken).take() {
            Some(error) => Err(error),
            None => Ok(0),
        }
    }

    /// The result of a call; `None` for one that is to say nothing.
    fn tool_result(&self, call: &Call, stop: &AtomicBool) -> Option<ToolResult> {
        let Some(name) = page_of_argument(&self.folder.path, &call.page) else {
            return Some(refused_page());
        };
        let answers: Vec<(&str, &str)> = call
            .answers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let seen = call.seen.as_deref();
        let wait = match seen {
            Some(_) => call.wait,
            None => FIRST_READ,
        };
        let end = Instant::now() + wait;
        // Each pass takes a pause at least, so the time ends the loop.
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let asked = self.ask_program(&name, &answers, seen, left.min(SLICE));
            let over = Instant::now() >= end;
            match asked {
                Ok(Some(reading)) if seen != Some(reading.version.as_str()) => {
                    return Some(ToolResult::of_reading(reading));
                }
                Ok(Some(reading)) if over => return Some(ToolResult::of_unchanged(reading)),
                Ok(Some(_)) => {}
                Ok(None) if over => {
                    let error = ReadError::NoAnswer {
                        text: None,
                        version: None,
                    };
                    return Some(self.without_usable_text(call, &answers, &error));
                }
                Ok(None) => {}
                // Answers that the page does not take are told at once. Else a state that
                // the caller saw holds still. A text whose end is over is no such state:
                // the next one comes soon.
                Err(error)
                    if seen.is_some()
                        && error.version() == seen
                        && (answers.is_empty()
                            || !matches!(*error, ReadError::NeedsValue { .. })) =>
                {
                    let ended = matches!(*error, ReadError::NoAnswer { text: None, .. });
                    if over {
                        let result = self.without_usable_text(call, &answers, &error);
                        return Some(if ended {
                            result
                        } else {
                            result.with_no_change()
                        });
                    }
                }
                Err(error) => return Some(self.without_usable_text(call, &answers, &error)),
            }
            if stop.load(Ordering::SeqCst) || self.ending.load(Ordering::SeqCst) {
                return None;
            }
            thread::sleep(PAUSE.min(end.saturating_duration_since(Instant::now())));
        }
    }

    /// One request to the program of the folder.
    fn ask_program(
        &self,
        name: &str,
        answers: &[(&str, &str)],
        seen: Option<&str>,
        wait: Duration,
    ) -> Result<Option<Reading>, Box<ReadError>> {
        let live =
            recorded_state(&self.folder).map_err(|error| ReadError::State(error.to_string()))?;
        let none = ReadError::NoProgram {
            text: None,
            version: None,
        };
        Ok(ask_reading(&live.ok_or(none)?, name, answers, seen, wait)?)
    }

    /// Why a page gives no text, in the words of `mds read`.
    fn without_usable_text(
        &self,
        call: &Call,
        answers: &[(&str, &str)],
        error: &ReadError,
    ) -> ToolResult {
        if matches!(error, ReadError::NoSuchPage) {
            return refused_page();
        }
        let page = short_text(&call.page);
        let folder = || self.folder.clone();
        let why = why_no_text(Path::new(&page), Reader::Agent(answers), &folder, error);
        let lines: Vec<String> = why
            .lines
            .iter()
            .map(|line| safe_inline(line).to_string())
            .collect();
        ToolResult {
            version: error.version().map(str::to_owned),
            ..ToolResult::without_text(lines.join("\n"), error.code())
        }
    }

    /// What is said in the place of a result that does not fit in one line.
    fn in_place_of_long(&self, call: &Call, result: ToolResult) -> ToolResult {
        let page = short_text(&call.page);
        let text = if result.state == "none" {
            "The words for this page are too long for one answer. `mds status` in the folder \
             shows more."
                .to_owned()
        } else if call.answers.is_empty() {
            format!(
                "The text of {page} is too long for one answer. Read the file {} in its place.",
                safe_path(&self.folder.typed.join(&call.page))
            )
        } else {
            format!(
                "The text of {page} with these answers is too long for one answer, and no \
                 file holds it. A person can read it with `mds read`."
            )
        };
        ToolResult {
            text,
            error: true,
            ..result
        }
    }
}

/// The name of the page `page` of the folder `root`, such as `ops/deploy` for
/// `ops/deploy.md`. `None` for a path that names no page file below the folder: an
/// absolute one, one with `..`, one through a link, or a template.
fn page_of_argument(root: &Path, page: &str) -> Option<String> {
    if page.len() > MAX_PAGE || page.contains(['\\', '\0']) {
        return None;
    }
    let name = page.strip_suffix(".md")?;
    let plain = |part: &str| !matches!(part, "" | "." | "..");
    let normal = |part| matches!(part, Component::Normal(_));
    if !name.split('/').all(plain) || !Path::new(page).components().all(normal) {
        return None;
    }
    let first = page.split('/').next()?;
    if first.eq_ignore_ascii_case(TEMPLATES) {
        return None;
    }
    let mut path = root.to_owned();
    for part in page.split('/') {
        path.push(part);
        // A folder follows no link.
        if path
            .symlink_metadata()
            .is_ok_and(|found| found.file_type().is_symlink())
        {
            return None;
        }
    }
    Some(name.to_owned())
}

/// The result of one tool call.
struct ToolResult {
    text: String,
    /// `now`, `old`, or `none` with no text to use.
    state: &'static str,
    end: Option<String>,
    version: Option<String>,
    code: Option<&'static str>,
    changed: Option<bool>,
    error: bool,
}

impl ToolResult {
    fn without_text(text: String, code: &'static str) -> Self {
        Self {
            text,
            state: "none",
            end: None,
            version: None,
            code: Some(code),
            changed: None,
            error: true,
        }
    }

    fn of_reading(reading: Reading) -> Self {
        let state = match reading.state {
            Freshness::Now => "now",
            // Also a state of a newer program: its text is not said to be current.
            _ => "old",
        };
        Self {
            text: reading.text,
            state,
            end: reading.end,
            version: Some(reading.version),
            code: None,
            changed: None,
            error: false,
        }
    }

    fn of_unchanged(reading: Reading) -> Self {
        Self::of_reading(reading).with_no_change()
    }

    /// The result of a wait in which nothing changed: no error.
    fn with_no_change(self) -> Self {
        Self {
            text: UNCHANGED.to_owned(),
            changed: Some(false),
            error: false,
            ..self
        }
    }

    /// The result of the protocol. The second content repeats the structured one, for a
    /// client that shows the content only.
    fn protocol_result(&self) -> Value {
        let mut shape = json!({"state": self.state});
        if let Some(end) = &self.end {
            shape["end"] = end.as_str().into();
        }
        if let Some(version) = &self.version {
            shape["version"] = version.as_str().into();
        }
        if let Some(code) = self.code {
            shape["code"] = code.into();
        }
        if let Some(changed) = self.changed {
            shape["changed"] = changed.into();
        }
        json!({
            "content": [
                {"type": "text", "text": self.text},
                {"type": "text", "text": shape.to_string()},
            ],
            "structuredContent": shape,
            "isError": self.error,
        })
    }
}

fn wrong_arguments(why: String) -> ToolResult {
    ToolResult {
        text: why,
        state: "none",
        end: None,
        version: None,
        code: None,
        changed: None,
        error: true,
    }
}

fn refused_page() -> ToolResult {
    ToolResult::without_text(NOT_A_PAGE.to_owned(), ReadError::NoSuchPage.code())
}

fn all_places_taken() -> ToolResult {
    let text = format!("{MAX_CALLS} calls are open. Try again after one of them ends.");
    ToolResult::without_text(text, ReadError::TooManyReaders.code())
}

#[cfg(test)]
mod tests {
    use super::page_of_argument;

    /// The program of a folder gives its own pages only. These checks come before it.
    #[test]
    fn a_page_is_a_page_file_below_the_folder() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("notes");
        std::fs::create_dir_all(root.join("ops")).unwrap();
        let asked = |page: &str| page_of_argument(&root, page);
        assert_eq!(asked("ops/deploy.md").as_deref(), Some("ops/deploy"));
        assert_eq!(asked("not-there.md").as_deref(), Some("not-there"));
        let long = format!("{}.md", "a".repeat(super::MAX_PAGE));
        for refused in [
            "/etc/hosts.md",
            "../deploy.md",
            "ops/../../deploy.md",
            "ops/./deploy.md",
            "ops//deploy.md",
            "ops\\deploy.md",
            "_templates/deploy.md",
            "_Templates/deploy.md",
            "ops/deploy.mds",
            "ops/deploy",
            ".md",
            "ops/.md/",
            "",
            &long,
        ] {
            assert_eq!(asked(refused), None, "{refused:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_page_through_a_link_is_no_page() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("notes");
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(temp.path(), root.join("out")).unwrap();
        std::os::unix::fs::symlink(temp.path().join("x.md"), root.join("x.md")).unwrap();
        for refused in ["out/deploy.md", "x.md"] {
            assert_eq!(page_of_argument(&root, refused), None, "{refused}");
        }
    }
}
