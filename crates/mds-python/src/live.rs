//! Read live pages: [`read`] for one read, and [`Engine`] for many reads and for waits.
//!
//! The crate `mds-runtime` does the work. This module runs each wait with the GIL released,
//! in slices of at most one second, and looks for a signal between slices. No thread of an
//! engine calls Python. The end of an engine waits for its running request, so it runs on a
//! thread of its own.

// The error of a read carries what its caller needs, as in `mds-runtime`.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mds::AskChoices;
use mds_runtime::binding::{error_text, Held};
use mds_runtime::read::FIRST_READ;
use mds_runtime::{Freshness, Question, QuestionKind, ReadError};
use pyo3::create_exception;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyTuple, PyType};

use super::{
    extract_answers, internal_error, options_error, run_catching, set_code, value_to_py,
    AskQuestion, AskUse, MdsError, Raise,
};

/// The most time between two looks for a signal while a call waits for the end of an engine.
const SIGNAL_LOOK: Duration = Duration::from_secs(1);
/// The `timeout` of [`Engine::wait`] with none given.
const DEFAULT_WAIT: Duration = Duration::from_secs(60);

create_exception!(
    _markdown_script,
    NoAnswerError,
    MdsError,
    "A live page has no answer now (`mds::no_answer`).\n\n\
     `text` is the reason that the page shows, not a page to use, and `version` is the next\n\
     `seen`. Both can be None."
);

create_exception!(
    _markdown_script,
    NeedsYesError,
    MdsError,
    "A live page waits for a person (`mds::needs_yes`).\n\n\
     `reason` is \"yes\" when the owner of the computer gave no yes for what the page sends,\n\
     \"start\" when the run of its folder does not permit the page, and \"secret\" when a secret\n\
     that the page sends is not set. For the last two, `why` says more: for a secret, with the\n\
     command that a person runs.\n\
     `text` is the reason that the page shows, not a page to use, and `version` is the next\n\
     `seen`."
);

create_exception!(
    _markdown_script,
    NeedsValueError,
    MdsError,
    "A question of a live page has no answer, or a wrong one (`mds::needs_value`).\n\n\
     `title`, `questions`, `why` and `list` say which value the page needs. `text` is the\n\
     reason that the page shows, not a page to use, and `version` is the next `seen`."
);

// ── Errors ────────────────────────────────────────────────────────────────────

impl Raise for ReadError {
    fn raise(self, py: Python<'_>) -> PyErr {
        let message = error_text(&self);
        let pyerr = match &self {
            ReadError::NoAnswer { .. } | ReadError::NoProgram { .. } => {
                NoAnswerError::new_err(message.clone())
            }
            ReadError::NeedsYes { .. }
            | ReadError::NeedsStart { .. }
            | ReadError::NeedsSecret { .. } => NeedsYesError::new_err(message.clone()),
            ReadError::NeedsValue { .. } => NeedsValueError::new_err(message.clone()),
            _ => MdsError::new_err(message.clone()),
        };
        let pyerr = set_code(py, pyerr, self.code(), &message);
        match set_state(py, &pyerr, &self) {
            Ok(()) => pyerr,
            Err(error) => error,
        }
    }
}

/// The attributes of an error of a state: the three classes, and a template error. Each
/// holds the exact value.
fn set_state(py: Python<'_>, pyerr: &PyErr, error: &ReadError) -> PyResult<()> {
    let inst = pyerr.value(py);
    match error {
        ReadError::NeedsYes { .. } => {
            inst.setattr("reason", "yes")?;
            inst.setattr("why", py.None())?;
        }
        ReadError::NeedsStart { why, .. } => {
            inst.setattr("reason", "start")?;
            inst.setattr("why", why.as_deref())?;
        }
        ReadError::NeedsSecret { why, .. } => {
            inst.setattr("reason", "secret")?;
            inst.setattr("why", why.as_deref())?;
        }
        ReadError::NeedsValue {
            title,
            questions,
            why,
            list,
            ..
        } => {
            let questions = questions
                .iter()
                .map(|question| asked(py, question))
                .collect::<PyResult<Vec<_>>>()?;
            inst.setattr("title", title)?;
            inst.setattr("questions", questions)?;
            inst.setattr("why", why.as_deref())?;
            inst.setattr("list", list.as_deref())?;
        }
        ReadError::NoAnswer { .. } | ReadError::NoProgram { .. } | ReadError::Template { .. } => {}
        _ => return Ok(()),
    }
    inst.setattr("text", error.text())?;
    inst.setattr("version", error.version())
}

/// A question of a live page as the one question class of the binding.
fn asked(py: Python<'_>, question: &Question) -> PyResult<AskQuestion> {
    let choices = match question.kind {
        QuestionKind::List => AskChoices::List(question.choices.clone()),
        QuestionKind::FreeText => AskChoices::FreeText,
        QuestionKind::Pending => AskChoices::Pending,
        _ => return Err(internal_error(py, None)),
    };
    let uses = question
        .uses
        .iter()
        .map(|u| AskUse::of(u.line, u.text.clone()))
        .collect();
    Ok(AskQuestion {
        question: mds::AskQuestion::new(question.name.clone(), choices),
        uses,
        more_uses: question.more_uses,
    })
}

// ── Arguments ─────────────────────────────────────────────────────────────────

/// The answers of a call, each the name of a question and its value. Nothing is converted.
fn answers_of(
    py: Python<'_>,
    answers: Option<&Bound<'_, PyAny>>,
) -> PyResult<HashMap<String, String>> {
    answers.map_or_else(
        || Ok(HashMap::new()),
        |answers| extract_answers(py, answers, "answers"),
    )
}

fn pairs(answers: &HashMap<String, String>) -> Vec<(&str, &str)> {
    answers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect()
}

/// The `timeout` of a wait: a finite number of seconds, 0 or more. A `bool` is no number
/// here.
struct Timeout(Duration);

impl<'a, 'py> FromPyObject<'a, 'py> for Timeout {
    type Error = PyErr;

    fn extract(value: Borrowed<'a, 'py, PyAny>) -> PyResult<Self> {
        let refused = || {
            options_error(
                value.py(),
                "timeout must be a finite number of seconds, 0 or more",
            )
        };
        if value.is_instance_of::<PyBool>() {
            return Err(refused());
        }
        let seconds: f64 = value.extract().map_err(|_| refused())?;
        if !(seconds.is_finite() && seconds >= 0.0) {
            return Err(refused());
        }
        // `abs` for -0.0. A number too large for a time waits without an end.
        Ok(Self(
            Duration::try_from_secs_f64(seconds.abs()).unwrap_or(Duration::MAX),
        ))
    }
}

// ── The engine that Python holds ──────────────────────────────────────────────

/// End the engine and wait for the end. A signal stops the wait, not the end.
fn close_held(py: Python<'_>, held: &Held) -> PyResult<()> {
    let ended = Arc::clone(held.end());
    // The end has the time limits of the requests of the engine, so the loop ends.
    while !py.detach(|| ended.within(SIGNAL_LOOK)) {
        py.check_signals()?;
    }
    Ok(())
}

/// The page `page` when it has a version other than `seen`, at most `limit` from now.
/// The outer error is that of a signal; the inner result is that of the engine.
fn wait_held(
    py: Python<'_>,
    held: &Held,
    page: &str,
    answers: &HashMap<String, String>,
    seen: Option<&str>,
    limit: Duration,
) -> PyResult<PyResult<Option<Reading>>> {
    if let Err(error) = held.ready() {
        return Ok(Err(error.raise(py)));
    }
    let answers = pairs(answers);
    let began = Instant::now();
    // Each slice takes its time or a rest, so the limit ends the loop.
    loop {
        let left = limit.saturating_sub(began.elapsed());
        let got = run_catching(py, || held.engine().wait_slice(page, &answers, seen, left));
        match got {
            Ok(None) if began.elapsed() < limit => py.check_signals()?,
            got => return Ok(got.map(|reading| reading.map(Reading::from))),
        }
    }
}

/// The page `page` now, as `Engine::read` of the crate gives it.
fn read_held(
    py: Python<'_>,
    held: &Held,
    page: &str,
    answers: &HashMap<String, String>,
) -> PyResult<PyResult<Reading>> {
    let got = wait_held(py, held, page, answers, None, FIRST_READ)?;
    Ok(got.and_then(|reading| {
        reading.ok_or_else(|| {
            let none = ReadError::NoAnswer {
                text: None,
                version: None,
            };
            none.raise(py)
        })
    }))
}

// ── The public classes and function ───────────────────────────────────────────

/// The text of a live page that can be used.
#[pyclass(frozen, eq, skip_from_py_object, module = "markdown_script")]
#[derive(Clone, PartialEq, Eq)]
pub struct Reading {
    #[pyo3(get)]
    text: String,
    #[pyo3(get)]
    state: String,
    #[pyo3(get)]
    end: Option<String>,
    #[pyo3(get)]
    version: String,
}

impl From<mds_runtime::Reading> for Reading {
    fn from(reading: mds_runtime::Reading) -> Self {
        let state = match reading.state {
            Freshness::Now => "now",
            // A state that this binding does not know is not the better one.
            _ => "old",
        };
        Reading {
            text: reading.text,
            state: state.to_owned(),
            end: reading.end,
            version: reading.version,
        }
    }
}

/// The `(type, args)` shape returned by [`Reading::__reduce__`] for pickling.
type ReadingReduce<'py> = (Bound<'py, PyType>, (String, String, Option<String>, String));

#[pymethods]
impl Reading {
    #[new]
    fn new(text: String, state: String, end: Option<String>, version: String) -> PyResult<Self> {
        if state != "now" && state != "old" {
            return Err(pyo3::exceptions::PyValueError::new_err(
                "state must be now or old",
            ));
        }
        Ok(Reading {
            text,
            state,
            end,
            version,
        })
    }

    /// The repr shows no text of the page.
    fn __repr__(&self) -> String {
        let end = self
            .end
            .as_ref()
            .map_or_else(|| "None".to_owned(), |end| format!("{end:?}"));
        format!(
            "Reading(state={:?}, end={end}, version={:?})",
            self.state, self.version,
        )
    }

    /// Return the reading as a plain `dict` (`text`, `state`, `end`, `version`).
    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        value_to_py(py, &self.as_json())
    }

    /// Return the reading as a canonical JSON string.
    fn to_json(&self) -> String {
        self.as_json().to_string()
    }

    /// Reconstruct on unpickle via `Reading(text, state, end, version)`.
    fn __reduce__<'py>(&self, py: Python<'py>) -> ReadingReduce<'py> {
        (
            py.get_type::<Reading>(),
            (
                self.text.clone(),
                self.state.clone(),
                self.end.clone(),
                self.version.clone(),
            ),
        )
    }
}

impl Reading {
    fn as_json(&self) -> serde_json::Value {
        serde_json::json!({
            "text": self.text,
            "state": self.state,
            "end": self.end,
            "version": self.version,
        })
    }
}

/// A reader of the pages of one live folder, for many reads and for waits. Make one with
/// `Engine.open`, and close it, or use it in a `with` block. Threads can share it.
#[pyclass(frozen, module = "markdown_script")]
pub struct Engine {
    held: Held,
}

#[pymethods]
impl Engine {
    /// An engine of the live folder `folder`: one that `mds start` kept, or one that has
    /// `_templates`.
    #[staticmethod]
    fn open(py: Python<'_>, folder: PathBuf) -> PyResult<Self> {
        let engine = run_catching(py, || mds_runtime::Engine::open(&folder))?;
        Ok(Engine {
            held: Held::new(engine),
        })
    }

    /// The page `page`, as the folder shows it (`ops/deploy.md`), with each answer as a
    /// keyword argument.
    #[pyo3(signature = (page, /, **answers))]
    fn read(
        &self,
        py: Python<'_>,
        page: &str,
        answers: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Reading> {
        let answers = answers_of(py, answers.map(Bound::as_any))?;
        read_held(py, &self.held, page, &answers)?
    }

    /// The page when it has a version other than `seen`; `None` when nothing changed in
    /// `timeout` seconds.
    #[pyo3(signature = (page, answers=None, *, seen=None, timeout=Timeout(DEFAULT_WAIT)))]
    fn wait(
        &self,
        py: Python<'_>,
        page: &str,
        answers: Option<&Bound<'_, PyAny>>,
        seen: Option<&str>,
        timeout: Timeout,
    ) -> PyResult<Option<Reading>> {
        let answers = answers_of(py, answers)?;
        wait_held(py, &self.held, page, &answers, seen, timeout.0)?
    }

    /// End each thread of the engine. A request that runs is waited for, at most until its
    /// time limit. A second close does nothing.
    fn close(&self, py: Python<'_>) -> PyResult<()> {
        match self.held.ready() {
            Ok(()) | Err(ReadError::Closed) => close_held(py, &self.held),
            Err(error) => Err(error.raise(py)),
        }
    }

    fn __enter__(slf: Bound<'_, Self>) -> PyResult<Bound<'_, Self>> {
        match slf.get().held.ready() {
            Ok(()) => Ok(slf),
            Err(error) => Err(error.raise(slf.py())),
        }
    }

    /// Close the engine. A child of a fork has none of its threads and closes nothing,
    /// so it ends with its own exit or exception.
    #[pyo3(signature = (*_exception))]
    fn __exit__(&self, py: Python<'_>, _exception: &Bound<'_, PyTuple>) -> PyResult<()> {
        match self.held.ready() {
            Err(ReadError::Forked) => Ok(()),
            _ => self.close(py),
        }
    }
}

/// The page of `path`, a template or a page file of a live folder, with each answer as a
/// keyword argument. Each call opens an engine, reads and closes it.
#[pyfunction]
#[pyo3(signature = (path, /, **answers))]
pub fn read(
    py: Python<'_>,
    path: PathBuf,
    answers: Option<&Bound<'_, PyDict>>,
) -> PyResult<Reading> {
    let answers = answers_of(py, answers.map(Bound::as_any))?;
    let (engine, page) = run_catching(py, || mds_runtime::Engine::open_page(&path))?;
    let held = Held::new(engine);
    // A signal ends the call here: the drop then starts the end and waits for nothing.
    let got = read_held(py, &held, &page, &answers)?;
    close_held(py, &held)?;
    got
}
