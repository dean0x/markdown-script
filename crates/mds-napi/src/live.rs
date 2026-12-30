//! Live pages: the class `Engine` and the function `read`.
//!
//! The crate `mds-runtime` does the work. No call does it on the JS thread or on a libuv
//! thread: each one works on a thread of its own and settles its promise from there. No
//! thread of an engine calls JavaScript, and nothing waits for an engine that nobody
//! closed. A `read` or `wait` gives `{ done, cancel }`: its promise, and the function that
//! ends the thread of the call.

// The error of a read carries what its caller needs, as in `mds-runtime`.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::io;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use mds_runtime::binding::{error_text, Ended, Held};
use mds_runtime::read::FIRST_READ;
use mds_runtime::{Freshness, Question, QuestionKind, ReadError, Reading};
use napi::bindgen_prelude::*;
use napi::{sys, Env, JsDeferred};
use napi_derive::napi;
use serde_json::{json, Value as Json};

use crate::{extract_answers, raw_create_error, throw_options_error};

/// The most calls of `read` and `wait` that run at one time in a process. Each has a
/// thread of its own.
const MAX_CALLS: usize = 64;
static CALLS: Places = Places::new(MAX_CALLS);
/// The engines of the function `read` that still end after their call gave its result: an
/// end waits for a request that runs.
static ENDING: Places = Places::new(MAX_CALLS);
/// The most time of one wait for the end of an engine.
const END_LOOK: Duration = Duration::from_secs(1);

// ── Places, threads and limits ────────────────────────────────────────────────

/// A fixed count of places.
struct Places {
    used: Mutex<usize>,
    most: usize,
}

/// One place, until its drop.
struct Place(&'static Places);

impl Places {
    const fn new(most: usize) -> Self {
        Self {
            used: Mutex::new(0),
            most,
        }
    }

    fn take(&'static self) -> Option<Place> {
        let mut used = held(&self.used);
        if *used >= self.most {
            return None;
        }
        *used += 1;
        Some(Place(self))
    }

    fn full(&self) -> bool {
        *held(&self.used) >= self.most
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        *held(&self.0.used) -= 1;
    }
}

/// The start of a thread, so that a test can give one that fails.
type Spawn = fn(Box<dyn FnOnce() + Send>) -> io::Result<()>;

fn spawn_live(run: Box<dyn FnOnce() + Send>) -> io::Result<()> {
    thread::Builder::new()
        .name("mds-live".to_owned())
        .spawn(run)
        .map(drop)
}

/// The work panicked, or no thread could run it.
#[derive(Debug, PartialEq, Eq)]
struct Broken;

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run `work` on a thread of its own and give its result to `settle`, exactly one time.
fn on_own_thread<T: 'static>(
    spawn: Spawn,
    work: impl FnOnce() -> T + Send + 'static,
    settle: impl FnOnce(std::result::Result<T, Broken>) + Send + 'static,
) {
    let settle = Arc::new(Mutex::new(Some(settle)));
    let spare = Arc::clone(&settle);
    let spawned = spawn(Box::new(move || {
        let done = mds::host_panic::catching(AssertUnwindSafe(work)).map_err(|_| Broken);
        let taken = held(&settle).take();
        if let Some(settle) = taken {
            let _ = mds::host_panic::catching(AssertUnwindSafe(move || settle(done)));
        }
    }));
    if spawned.is_err() {
        let taken = held(&spare).take();
        if let Some(settle) = taken {
            settle(Err(Broken));
        }
    }
}

/// A time limit in milliseconds. One that is too large for a time waits without an end.
fn limit_of(milliseconds: f64) -> Option<Duration> {
    (milliseconds.is_finite() && milliseconds >= 0.0).then(|| {
        // `abs` for -0.0.
        Duration::try_from_secs_f64(milliseconds.abs() / 1000.0).unwrap_or(Duration::MAX)
    })
}

// ── The end of the environment ────────────────────────────────────────────────
//
// A worker that is terminated, or that exits, settles none of its calls. A cleanup hook of
// its environment tells each one to stop, so it gives back its place soon.

/// The stop flag of one call.
#[derive(Default)]
struct Stop {
    /// The thread of the call ends at the end of its slice.
    said: AtomicBool,
    /// The environment ended, and its hook dropped its handle on this flag.
    env_ended: AtomicBool,
}

type Hook = unsafe extern "C" fn(*mut c_void);

/// The cleanup hooks of an environment, so that a test can give a list of its own. Only
/// the JS thread calls them. `false`: Node-API refused.
///
/// The wrapper of `napi` is not used: its removal keeps the memory of the hook. No
/// `napi::Error` comes from here, so that a test can link with no Node.js.
trait Hooks {
    fn add(&self, hook: Hook, arg: *mut c_void) -> bool;
    fn remove(&self, hook: Hook, arg: *mut c_void) -> bool;
}

impl Hooks for Env {
    fn add(&self, hook: Hook, arg: *mut c_void) -> bool {
        // SAFETY: an `Env` is the environment of this JS thread.
        let status = unsafe { sys::napi_add_env_cleanup_hook(self.raw(), Some(hook), arg) };
        status == sys::Status::napi_ok
    }

    fn remove(&self, hook: Hook, arg: *mut c_void) -> bool {
        // SAFETY: an `Env` is the environment of this JS thread.
        let status = unsafe { sys::napi_remove_env_cleanup_hook(self.raw(), Some(hook), arg) };
        status == sys::Status::napi_ok
    }
}

/// The hook of one call. `arg` is a handle on its [`Stop`].
unsafe extern "C" fn env_ends(arg: *mut c_void) {
    // SAFETY: `stop_at_end` gave this handle away. Either this hook runs or `unhook` takes
    // the hook out, so one of the two takes the handle back.
    let stop = unsafe { Arc::from_raw(arg.cast_const().cast::<Stop>()) };
    stop.env_ended.store(true, Ordering::SeqCst);
    stop.said.store(true, Ordering::SeqCst);
}

/// A call that has a hook. [`unhook`] takes it by value: Node-API accepts a second removal
/// too, which would free the handle of the hook two times.
struct Hooked(Arc<Stop>);

/// Say `stop` when the environment ends. `None`: no hook was made.
fn stop_at_end(env: &impl Hooks, stop: &Arc<Stop>) -> Option<Hooked> {
    let arg = Arc::into_raw(Arc::clone(stop)).cast_mut().cast::<c_void>();
    if env.add(env_ends, arg) {
        return Some(Hooked(Arc::clone(stop)));
    }
    // SAFETY: no hook has `arg`, so its handle comes back here.
    drop(unsafe { Arc::from_raw(arg.cast_const().cast::<Stop>()) });
    None
}

/// Take out the hook of a call that settles.
fn unhook(env: &impl Hooks, Hooked(stop): Hooked) {
    // A hook that ran took its handle with it.
    if stop.env_ended.load(Ordering::SeqCst) {
        return;
    }
    let arg = Arc::as_ptr(&stop).cast_mut().cast::<c_void>();
    // A hook that stays keeps its handle, so nothing is freed under it.
    if env.remove(env_ends, arg) {
        // SAFETY: the hook is out of the list, so its handle comes back here.
        drop(unsafe { Arc::from_raw(arg.cast_const().cast::<Stop>()) });
    }
}

// ── The promise ───────────────────────────────────────────────────────────────

/// Why a promise rejects.
enum Fault {
    Read(ReadError),
    /// Each place of the process is taken.
    Busy,
    Internal,
}

type Outcome<T> = std::result::Result<T, Fault>;

/// The resolve of a promise, on the JS thread.
type Resolve = Box<dyn FnOnce(Env) -> Result<sys::napi_value>>;
type Deferred = JsDeferred<sys::napi_value, Resolve>;

/// The value of a result, made on the JS thread.
type ToValue<T> = fn(&Env, T) -> Result<sys::napi_value>;

/// Settle a promise. `hooked` is a call that ran on a thread of its own.
fn settle<T: 'static>(
    deferred: Deferred,
    outcome: Outcome<T>,
    value: ToValue<T>,
    hooked: Option<Hooked>,
) {
    deferred.resolve(Box::new(move |env| {
        if let Some(hooked) = hooked {
            unhook(&env, hooked);
        }
        match outcome {
            Ok(got) => value(&env, got),
            Err(fault) => Err(rejection(&env, fault)),
        }
    }));
}

/// The `Error` of `fault`, with its code and, for a page that can not be used, the exact
/// values as attributes.
fn rejection(env: &Env, fault: Fault) -> napi::Error {
    let internal = ("mds::internal", "internal compiler error".to_owned(), None);
    let (code, message, attributes) = match &fault {
        Fault::Read(error) => match attributes(error) {
            Some(attributes) => (error.code(), error_text(error), attributes),
            None => internal,
        },
        Fault::Busy => (
            ReadError::TooManyReaders.code(),
            format!("too many reads and waits run in this process; at most {MAX_CALLS} can run"),
            None,
        ),
        Fault::Internal => internal,
    };
    // SAFETY: `env` belongs to this scope on the JS thread, and so does each value.
    let made = unsafe {
        let raw = raw_create_error(env.raw(), code, &message);
        if raw.is_null() {
            return napi::Error::new(Status::GenericFailure, message);
        }
        attach(env, raw, attributes).and_then(|()| Unknown::from_napi_value(env.raw(), raw))
    };
    made.map_or_else(|error| error, napi::Error::from)
}

fn attach(env: &Env, raw: sys::napi_value, attributes: Option<Json>) -> Result<()> {
    let Some(Json::Object(attributes)) = attributes else {
        return Ok(());
    };
    // SAFETY: `raw` is an Error object of this scope on the JS thread.
    let mut object = unsafe { Object::from_napi_value(env.raw(), raw) }?;
    for (name, value) in attributes {
        object.set_named_property(&name, value)?;
    }
    Ok(())
}

/// The attributes of an error of a state: the outer `None` is a question of a kind that
/// this addon does not know.
fn attributes(error: &ReadError) -> Option<Option<Json>> {
    let mut all = match error {
        ReadError::NeedsYes { .. } => json!({ "reason": "yes", "why": null }),
        ReadError::NeedsStart { why, .. } => json!({ "reason": "start", "why": why }),
        ReadError::NeedsSecret { why, .. } => json!({ "reason": "secret", "why": why }),
        ReadError::NeedsValue {
            title,
            questions,
            why,
            list,
            ..
        } => {
            let questions = questions.iter().map(asked).collect::<Option<Vec<_>>>()?;
            json!({ "title": title, "questions": questions, "why": why, "list": list })
        }
        ReadError::NoAnswer { .. } | ReadError::NoProgram { .. } | ReadError::Template { .. } => {
            json!({})
        }
        _ => return Some(None),
    };
    all["text"] = json!(error.text());
    all["version"] = json!(error.version());
    Some(Some(all))
}

fn asked(question: &Question) -> Option<Json> {
    let kind = match question.kind {
        QuestionKind::List => "list",
        QuestionKind::FreeText => "text",
        QuestionKind::Pending => "pending",
        _ => return None,
    };
    let uses = question.uses.iter();
    let uses: Vec<Json> = uses
        .map(|used| json!({ "line": used.line, "text": used.text }))
        .collect();
    Some(json!({
        "name": question.name,
        "kind": kind,
        "choices": question.choices,
        "uses": uses,
        "moreUses": question.more_uses,
    }))
}

fn reading_value(env: &Env, reading: Option<Reading>) -> Result<sys::napi_value> {
    let value = reading.map_or(Json::Null, |reading| {
        let state = match reading.state {
            Freshness::Now => "now",
            // A state that this addon does not know is not the better one.
            _ => "old",
        };
        json!({
            "text": reading.text,
            "state": state,
            "end": reading.end,
            "version": reading.version,
        })
    });
    // SAFETY: `env` belongs to this scope on the JS thread.
    unsafe { Json::to_napi_value(env.raw(), value) }
}

fn nothing(env: &Env, (): ()) -> Result<sys::napi_value> {
    // SAFETY: `env` belongs to this scope on the JS thread.
    unsafe { <()>::to_napi_value(env.raw(), ()) }
}

// ── An engine and its calls ───────────────────────────────────────────────────

/// An engine that JavaScript holds, with its calls and its end.
struct Open {
    held: Held,
    /// Said at once by a `close`, before the engine ends.
    closed: AtomicBool,
    /// The calls of this engine with no result yet.
    running: Mutex<usize>,
    none_runs: Condvar,
    closing: Mutex<Closing>,
}

enum Closing {
    NotAsked,
    /// Each `close` that waits for the one end.
    Waiting(Vec<Deferred>),
    Done,
}

impl Open {
    fn new(held: Held) -> Self {
        Self {
            held,
            closed: AtomicBool::new(false),
            running: Mutex::new(0),
            none_runs: Condvar::new(),
            closing: Mutex::new(Closing::NotAsked),
        }
    }

    fn ready(&self) -> std::result::Result<(), ReadError> {
        if self.closed.load(Ordering::SeqCst) {
            Err(ReadError::Closed)
        } else {
            self.held.ready()
        }
    }

    /// End the engine, and wait until each of its threads has ended.
    fn end(&self) {
        let ended = self.held.end();
        // The end has the time limits of the requests of the engine, so the loop ends.
        while !ended.within(END_LOOK) {}
        let running = held(&self.running);
        // Each call of a closed engine ends at the end of its slice.
        drop(
            self.none_runs
                .wait_while(running, |running| *running > 0)
                .unwrap_or_else(PoisonError::into_inner),
        );
    }
}

/// One call of an engine that has no result yet.
struct Running(Arc<Open>);

impl Running {
    fn new(open: &Arc<Open>) -> Self {
        *held(&open.running) += 1;
        Self(Arc::clone(open))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        *held(&self.0.running) -= 1;
        self.0.none_runs.notify_all();
    }
}

/// The page `page` when it has a version other than `seen`, at most `limit` from now.
/// `None`: no change in time, or `stop` was said.
#[allow(clippy::too_many_arguments)]
fn in_slices(
    ready: impl Fn() -> std::result::Result<(), ReadError>,
    engine: &mds_runtime::Engine,
    page: &str,
    answers: &HashMap<String, String>,
    seen: Option<&str>,
    limit: Duration,
    stop: &AtomicBool,
) -> std::result::Result<Option<Reading>, ReadError> {
    let answers: Vec<(&str, &str)> = answers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let began = Instant::now();
    // Each slice takes its time or a rest, so the limit ends the loop.
    loop {
        ready()?;
        if stop.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let left = limit.saturating_sub(began.elapsed());
        let got = engine.wait_slice(page, &answers, seen, left);
        // A close that ran meanwhile.
        ready()?;
        match got {
            Ok(None) if began.elapsed() < limit => {}
            got => return got,
        }
    }
}

/// A `read` gives a page or says why not.
fn page_now(
    got: std::result::Result<Option<Reading>, ReadError>,
) -> std::result::Result<Option<Reading>, ReadError> {
    got.and_then(|reading| match reading {
        Some(reading) => Ok(Some(reading)),
        None => Err(ReadError::NoAnswer {
            text: None,
            version: None,
        }),
    })
}

/// The end of the engine of one `read`, which its thread waits for after the result.
type Ending = (Arc<Ended>, Option<Place>);

/// The page of `path` with an engine of its own.
fn one_page(
    path: &Path,
    answers: &HashMap<String, String>,
    stop: &AtomicBool,
) -> (
    std::result::Result<Option<Reading>, ReadError>,
    Option<Ending>,
) {
    if stop.load(Ordering::SeqCst) {
        return (Ok(None), None);
    }
    let (engine, page) = match mds_runtime::Engine::open_page(path) {
        Ok(opened) => opened,
        Err(error) => return (Err(error), None),
    };
    let held = Held::new(engine);
    let got = in_slices(
        || held.ready(),
        held.engine(),
        &page,
        answers,
        None,
        FIRST_READ,
        stop,
    );
    let ended = Arc::clone(held.end());
    (page_now(got), Some((ended, ENDING.take())))
}

/// A promise that is settled from a thread of its own with the result of `work`. The
/// thread then drops `running`, and waits for the end that `work` names. Until the promise
/// settles, the end of the environment says `stop`.
fn promised<T: Send + 'static>(
    env: &Env,
    work: impl FnOnce() -> (Outcome<T>, Option<Ending>) + Send + 'static,
    value: ToValue<T>,
    running: Option<Running>,
    stop: Option<Arc<Stop>>,
) -> Result<sys::napi_value> {
    let hooked = match stop {
        Some(stop) => Some(
            stop_at_end(env, &stop)
                .ok_or_else(|| napi::Error::from_reason("internal compiler error"))?,
        ),
        None => None,
    };
    let (deferred, promise) = env.create_deferred::<sys::napi_value, Resolve>()?;
    let promise = promise.raw();
    on_own_thread(spawn_live, work, move |done| {
        let (outcome, ending) = done.unwrap_or((Err(Fault::Internal), None));
        settle(deferred, outcome, value, hooked);
        drop(running);
        if let Some((ended, _place)) = ending {
            while !ended.within(END_LOOK) {}
        }
    });
    Ok(promise)
}

/// A promise that rejects with `fault`. No thread starts.
fn refused(env: &Env, fault: Fault) -> Result<sys::napi_value> {
    let (deferred, promise) = env.create_deferred::<sys::napi_value, Resolve>()?;
    let promise = promise.raw();
    settle::<()>(deferred, Err(fault), nothing, None);
    Ok(promise)
}

/// `{ done, cancel }`: the promise of a call, and the function that ends its thread.
fn cancellable(env: &Env, done: sys::napi_value, stop: Arc<Stop>) -> Result<sys::napi_value> {
    let cancel = env.create_function_from_closure::<(), (), _>("cancel", move |_| {
        stop.said.store(true, Ordering::SeqCst);
        Ok(())
    })?;
    let mut call = Object::new(env)?;
    // SAFETY: `done` is a promise of this scope on the JS thread.
    let done = unsafe { Unknown::from_napi_value(env.raw(), done) }?;
    call.set_named_property("done", done)?;
    call.set_named_property("cancel", cancel)?;
    Ok(call.raw())
}

/// The answers of a call, as `compile` takes them.
fn answers_of(env: &Env, ask: Option<Unknown<'_>>) -> Result<HashMap<String, String>> {
    ask.map_or_else(|| Ok(HashMap::new()), |ask| extract_answers(env, ask))
}

/// The path as it is now: a later change of the working folder does not move it.
fn fixed_path(path: String) -> PathBuf {
    std::path::absolute(&path).unwrap_or_else(|_| PathBuf::from(path))
}

// ── The exports ───────────────────────────────────────────────────────────────

/// A reader of the pages of one live folder. Make one with `Engine.open`.
#[napi]
pub struct Engine {
    open: Arc<Open>,
}

fn engine_value(env: &Env, held: Held) -> Result<sys::napi_value> {
    let engine = Engine {
        open: Arc::new(Open::new(held)),
    };
    // SAFETY: `env` belongs to this scope on the JS thread.
    unsafe { ToNapiValue::to_napi_value(env.raw(), engine) }
}

impl Engine {
    /// One call on a thread of its own, when the engine is open and a place is free.
    fn call(
        &self,
        env: &Env,
        work: impl FnOnce(&Open, &AtomicBool) -> std::result::Result<Option<Reading>, ReadError>
            + Send
            + 'static,
    ) -> Result<sys::napi_value> {
        let stop = Arc::new(Stop::default());
        let done = match (self.open.ready(), CALLS.take()) {
            (Err(error), _) => refused(env, Fault::Read(error))?,
            (Ok(()), None) => refused(env, Fault::Busy)?,
            (Ok(()), Some(place)) => {
                let (open, told) = (Arc::clone(&self.open), Arc::clone(&stop));
                let work = move || {
                    // Given back before the result, so the caller can use it at once.
                    let _place = place;
                    (work(&open, &told.said).map_err(Fault::Read), None)
                };
                let running = Some(Running::new(&self.open));
                promised(env, work, reading_value, running, Some(Arc::clone(&stop)))?
            }
        };
        cancellable(env, done, stop)
    }
}

#[napi]
impl Engine {
    /// An engine of the live folder `folder`: a promise of an `Engine`.
    #[napi(js_name = "open", ts_return_type = "Promise<Engine>")]
    pub fn open_engine(env: Env, folder: String) -> Result<sys::napi_value> {
        let folder = fixed_path(folder);
        let work = move || {
            let opened = mds_runtime::Engine::open(folder);
            (opened.map(Held::new).map_err(Fault::Read), None)
        };
        promised(&env, work, engine_value, None, None)
    }

    /// The page `page` now.
    #[napi(
        js_name = "read",
        ts_return_type = "{ done: Promise<object>, cancel: () => void }"
    )]
    pub fn read_page(
        &self,
        env: Env,
        page: String,
        ask: Option<Unknown>,
    ) -> Result<sys::napi_value> {
        let answers = answers_of(&env, ask)?;
        self.call(&env, move |open, stop| {
            let ready = || open.ready();
            let engine = open.held.engine();
            page_now(in_slices(
                ready, engine, &page, &answers, None, FIRST_READ, stop,
            ))
        })
    }

    /// The page when it has a version other than `seen`; `null` when nothing changed in
    /// `timeoutMs` milliseconds.
    #[napi(
        js_name = "wait",
        ts_return_type = "{ done: Promise<object | null>, cancel: () => void }"
    )]
    pub fn wait_page(
        &self,
        env: Env,
        page: String,
        ask: Option<Unknown>,
        seen: Option<String>,
        timeout_ms: f64,
    ) -> Result<sys::napi_value> {
        let answers = answers_of(&env, ask)?;
        let limit = limit_of(timeout_ms).ok_or_else(|| {
            throw_options_error(&env, "timeoutMs must be a finite number of 0 or more")
        })?;
        self.call(&env, move |open, stop| {
            let ready = || open.ready();
            let engine = open.held.engine();
            in_slices(ready, engine, &page, &answers, seen.as_deref(), limit, stop)
        })
    }

    /// End each thread of the engine: a promise that resolves when they have ended. A
    /// second `close` waits for the same end.
    #[napi(js_name = "close", ts_return_type = "Promise<void>")]
    pub fn close_engine(&self, env: Env) -> Result<sys::napi_value> {
        let (deferred, promise) = env.create_deferred::<sys::napi_value, Resolve>()?;
        let promise = promise.raw();
        self.open.closed.store(true, Ordering::SeqCst);
        let mut closing = held(&self.open.closing);
        match &mut *closing {
            Closing::Done => settle(deferred, Ok(()), nothing, None),
            Closing::Waiting(waiting) => waiting.push(deferred),
            Closing::NotAsked => {
                *closing = Closing::Waiting(vec![deferred]);
                drop(closing);
                let (ends, said) = (Arc::clone(&self.open), Arc::clone(&self.open));
                on_own_thread(
                    spawn_live,
                    move || ends.end(),
                    move |ended| {
                        let next = match ended {
                            Ok(()) => Closing::Done,
                            Err(Broken) => Closing::NotAsked,
                        };
                        let Closing::Waiting(waiting) =
                            std::mem::replace(&mut *held(&said.closing), next)
                        else {
                            return;
                        };
                        for deferred in waiting {
                            let outcome = ended.as_ref().copied().map_err(|_| Fault::Internal);
                            settle(deferred, outcome, nothing, None);
                        }
                    },
                );
            }
        }
        Ok(promise)
    }
}

/// The page of `path`, a template or a page file of a live folder. Each call opens an
/// engine, reads and closes it, and its result does not wait for the close.
#[napi(
    js_name = "read",
    ts_return_type = "{ done: Promise<object>, cancel: () => void }"
)]
pub fn read_once(env: Env, path: String, ask: Option<Unknown>) -> Result<sys::napi_value> {
    let answers = answers_of(&env, ask)?;
    let stop = Arc::new(Stop::default());
    let place = if ENDING.full() { None } else { CALLS.take() };
    let done = match place {
        None => refused(&env, Fault::Busy)?,
        Some(place) => {
            let (path, told) = (fixed_path(path), Arc::clone(&stop));
            let work = move || {
                let _place = place;
                let (got, ending) = one_page(&path, &answers, &told.said);
                (got.map_err(Fault::Read), ending)
            };
            promised(&env, work, reading_value, None, Some(Arc::clone(&stop)))?
        }
    };
    cancellable(&env, done, stop)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::mpsc::{channel, Receiver};
    use std::thread;

    use std::result::Result;

    use super::*;

    fn spawn(run: Box<dyn FnOnce() + Send>) -> io::Result<()> {
        thread::Builder::new().spawn(run).map(drop)
    }

    fn settled(
        spawn: Spawn,
        work: impl FnOnce() -> u32 + Send + 'static,
    ) -> Receiver<Result<u32, Broken>> {
        let (said, heard) = channel();
        on_own_thread(spawn, work, move |result| said.send(result).unwrap());
        heard
    }

    /// Exactly one result comes, and no second one.
    fn one(heard: &Receiver<Result<u32, Broken>>) -> Result<u32, Broken> {
        let result = heard.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(heard.recv_timeout(Duration::from_secs(10)).is_err());
        result
    }

    #[test]
    fn work_runs_on_its_own_thread_and_is_settled_one_time() {
        let caller = thread::current().id();
        let heard = settled(spawn, move || u32::from(thread::current().id() != caller));
        assert_eq!(one(&heard), Ok(1));
    }

    #[test]
    fn a_panic_and_a_thread_that_can_not_start_are_settled_as_broken() {
        assert_eq!(one(&settled(spawn, || panic!("planted"))), Err(Broken));
        let none: Spawn = |_| Err(io::Error::from(io::ErrorKind::WouldBlock));
        assert_eq!(one(&settled(none, || 7)), Err(Broken));
    }

    #[test]
    fn a_place_is_given_up_to_the_count_and_comes_back() {
        static TWO: Places = Places::new(2);
        let first = TWO.take().expect("a first place");
        let _second = TWO.take().expect("a second place");
        assert!(TWO.take().is_none(), "a third place");
        drop(first);
        assert!(TWO.take().is_some(), "the place did not come back");
    }

    /// The hooks of an environment as a list, as Node-API keeps them.
    #[derive(Default)]
    struct Listed(RefCell<Vec<(Hook, *mut c_void)>>);

    impl Hooks for Listed {
        fn add(&self, hook: Hook, arg: *mut c_void) -> bool {
            self.0.borrow_mut().push((hook, arg));
            true
        }

        fn remove(&self, _hook: Hook, arg: *mut c_void) -> bool {
            self.0.borrow_mut().retain(|(_, listed)| *listed != arg);
            true
        }
    }

    impl Listed {
        fn len(&self) -> usize {
            self.0.borrow().len()
        }

        /// The end of the environment: each hook that is left runs.
        fn end(&self) {
            for (hook, arg) in self.0.take() {
                // SAFETY: the list holds what `stop_at_end` gave it, and gives it one time.
                unsafe { hook(arg) };
            }
        }
    }

    #[test]
    fn a_call_that_settles_leaves_no_hook() {
        let env = Listed::default();
        for _ in 0..200 {
            let stop = Arc::new(Stop::default());
            let hooked = stop_at_end(&env, &stop).expect("a hook");
            assert_eq!(env.len(), 1);

            unhook(&env, hooked);

            assert_eq!(env.len(), 0);
            assert_eq!(Arc::strong_count(&stop), 1, "the hook kept its handle");
            assert!(!stop.said.load(Ordering::SeqCst), "a good call was stopped");
        }
    }

    #[test]
    fn the_end_of_an_environment_stops_each_call_that_still_runs() {
        let env = Listed::default();
        let stops = [(); 3].map(|()| Arc::new(Stop::default()));
        let [first, second, third] = stops
            .each_ref()
            .map(|stop| stop_at_end(&env, stop).expect("a hook"));
        unhook(&env, first);

        env.end();

        let said = stops
            .each_ref()
            .map(|stop| stop.said.load(Ordering::SeqCst));
        assert_eq!(said, [false, true, true]);
        // A call that settles after the end frees nothing two times.
        unhook(&env, second);
        unhook(&env, third);
        for stop in &stops {
            assert_eq!(Arc::strong_count(stop), 1);
        }
    }

    #[test]
    fn a_time_limit_is_a_finite_count_of_milliseconds_of_0_or_more() {
        assert_eq!(limit_of(1_500.0), Some(Duration::from_millis(1_500)));
        assert_eq!(limit_of(0.0), Some(Duration::ZERO));
        assert_eq!(limit_of(-0.0), Some(Duration::ZERO));
        assert_eq!(limit_of(f64::MAX), Some(Duration::MAX));
        for bad in [-1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(limit_of(bad), None, "{bad}");
        }
    }
}
