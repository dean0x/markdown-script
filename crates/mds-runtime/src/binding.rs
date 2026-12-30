//! What the bindings for other languages share: an engine that nobody has to wait for,
//! and the message of a read error. It is no part of the public API.

// The error of a read carries what its caller needs.
#![allow(clippy::result_large_err)]

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::Duration;

use mds::host_panic::catching;

use crate::{Engine, ReadError};

/// Whether the end of an engine is done.
#[derive(Default)]
pub struct Ended {
    done: Mutex<bool>,
    changed: Condvar,
}

impl Ended {
    fn say(&self) {
        *self.done.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_all();
    }

    /// Wait at most `limit` for the end. `true`: it is done.
    #[must_use]
    pub fn within(&self, limit: Duration) -> bool {
        let done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        let (done, _) = self
            .changed
            .wait_timeout_while(done, limit, |done| !*done)
            .unwrap_or_else(PoisonError::into_inner);
        *done
    }
}

/// An engine and its end. A drop starts the end and does not wait for it.
pub struct Held {
    engine: Arc<Engine>,
    ended: OnceLock<Arc<Ended>>,
}

impl Held {
    #[must_use]
    pub fn new(engine: Engine) -> Self {
        Self {
            engine: Arc::new(engine),
            ended: OnceLock::new(),
        }
    }

    #[must_use]
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Before each call. It takes no lock, so a child of a fork does not wait here.
    ///
    /// # Errors
    ///
    /// As [`Engine`] before a call, and [`ReadError::Closed`] once the end started.
    pub fn ready(&self) -> Result<(), ReadError> {
        match self.engine.ready() {
            Ok(()) if self.ended.get().is_some() => Err(ReadError::Closed),
            other => other,
        }
    }

    /// Start the end of the engine, one time, on a thread of its own: the end waits for a
    /// request that runs.
    pub fn end(&self) -> &Arc<Ended> {
        self.ended.get_or_init(|| {
            let ended = Arc::new(Ended::default());
            let (engine, said) = (Arc::clone(&self.engine), Arc::clone(&ended));
            let spawned = thread::Builder::new()
                .name("mds-engine-end".to_owned())
                .spawn(move || {
                    // A panic leaves no reader in a wait for ever.
                    let _ = catching(AssertUnwindSafe(|| engine.shut()));
                    said.say();
                });
            // With no thread, the end is here and the caller waits for it.
            if spawned.is_err() {
                self.engine.shut();
                ended.say();
            }
            ended
        })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // In a child of a fork there is no thread to end, and the engine waits for none.
        if !matches!(self.engine.ready(), Err(ReadError::Forked)) {
            self.end();
        }
    }
}

/// The message of `error`, with the reason that a template gives, safe for a terminal.
#[must_use]
pub fn error_text(error: &ReadError) -> String {
    let mut message = error.to_string();
    if let ReadError::Template { why: Some(why), .. } = error {
        message = format!("{message}: {why}");
    }
    mds::sanitize_control_chars_wire(&message).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template_error(why: Option<&str>) -> ReadError {
        ReadError::Template {
            why: why.map(str::to_owned),
            text: "page".to_owned(),
            version: "v".to_owned(),
        }
    }

    #[test]
    fn the_message_of_a_template_error_gives_the_reason_with_no_control_character() {
        let said = error_text(&template_error(Some("no name \u{1b}[31mx")));
        assert!(
            said.starts_with("the template of the page has an error: no name "),
            "{said}"
        );
        assert!(!said.contains('\u{1b}'), "{said}");
        assert_eq!(
            error_text(&template_error(None)),
            "the template of the page has an error"
        );
        assert_eq!(error_text(&ReadError::Closed), "the engine is closed");
    }

    fn held_engine(folder: &std::path::Path) -> Held {
        std::fs::create_dir_all(folder.join("notes/_templates")).unwrap();
        let state = folder.join("state");
        let var = |name: &str| match name {
            "HOME" | "XDG_STATE_HOME" | "LOCALAPPDATA" => Some(state.clone().into_os_string()),
            _ => None,
        };
        let engine = Engine::open_from(
            var,
            Arc::new(crate::refresh::SystemClock),
            folder.join("notes"),
            crate::read::ReadLimits::default(),
        )
        .unwrap();
        Held::new(engine)
    }

    #[test]
    fn an_end_that_started_refuses_each_call_and_comes_to_be_done() {
        let folder = tempfile::tempdir().unwrap();
        let held = held_engine(folder.path());
        held.ready().unwrap();

        let first = Arc::clone(held.end());
        let refused = held.ready();
        let second = Arc::clone(held.end());

        assert!(matches!(refused, Err(ReadError::Closed)), "{refused:?}");
        assert!(Arc::ptr_eq(&first, &second), "a second end was started");
        assert!(first.within(Duration::from_secs(30)), "the end is not done");
    }
}
