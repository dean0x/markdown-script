//! The program that the entry of the system starts: it keeps each folder of the list in one
//! process, follows the list, and writes the stop texts of all of them at the end. It asks
//! nothing and stores no yes; each folder uses its stored yes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use mds::MdsError;
use mds_fetch::Fetcher;
use mds_runtime::autostart::{self, Listed};
use mds_runtime::folder::{Running, Setup};
use mds_runtime::publisher::Permits;
use mds_runtime::state::{Starter, StateFolder};

use super::{failed, PageGuard};
use crate::output::{ewriteln, note_watch_session_live, panic_in_handler, safe_inline};

/// The time between two looks at the list.
const LOOK: Duration = Duration::from_secs(2);
/// The time between two looks for a request to stop.
const STEP: Duration = Duration::from_millis(500);
/// The time after which a folder whose start failed is tried again.
const RETRY: Duration = Duration::from_secs(30);

/// How one folder of the list stands.
enum Held {
    Runs(Box<Running>),
    Failed(Instant),
    /// Stopped on a request. It starts again when it is put in the list again.
    Stopped,
}

struct Kept {
    /// The mark of the folder in the list.
    added: u64,
    held: Held,
}

/// The hidden command of the entry. `root` is the state folder that holds this program.
pub(crate) fn run_autostart(root: &Path) -> Result<i32, MdsError> {
    let program = std::env::current_exe().map_err(|_| failed("this program has no path"))?;
    let state = autostart::state_of_copy(root, &program).map_err(failed)?;
    // The system can make a console window for this program; it must not stay.
    #[cfg(windows)]
    autostart::windows::leave_console();
    let (sent, signals) = sync_channel(1);
    crate::signals::take_stop_signals(move || {
        panic_in_handler("ctrlc");
        // A full channel holds a stop already.
        let _ = sent.try_send(());
    })
    .map_err(failed)?;
    // A status line that can not be written does not change the exit code: the system
    // gives this program no place for one.
    note_watch_session_live();

    let permits = Permits::new();
    let mut folders = BTreeMap::new();
    loop {
        // A list that can not be read changes nothing of what runs.
        if let Ok(list) = autostart::listed(&state) {
            follow(&state, &list, &mut folders, &permits);
        }
        if stop_within(&signals, &mut folders) {
            stop_all(&folders);
            return Ok(0);
        }
    }
}

/// Wait until the next look at the list, and stop each folder that is asked to stop.
/// `true`: a signal came.
fn stop_within(signals: &Receiver<()>, folders: &mut BTreeMap<String, Kept>) -> bool {
    let end = Instant::now() + LOOK;
    while Instant::now() < end {
        match signals.recv_timeout(STEP) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return true,
            Err(RecvTimeoutError::Timeout) => {}
        }
        for kept in folders.values_mut() {
            if matches!(&kept.held, Held::Runs(running) if running.stop_asked()) {
                // The drop of the run writes its stop texts.
                kept.held = Held::Stopped;
            }
        }
    }
    false
}

/// Stop each folder that left the list, and start each folder that is new in it.
fn follow(
    state: &StateFolder,
    list: &[Listed],
    folders: &mut BTreeMap<String, Kept>,
    permits: &Arc<Permits>,
) {
    folders.retain(|path, kept| {
        list.iter()
            .any(|listed| listed.path == *path && listed.added == kept.added)
    });
    for listed in list {
        let due = match folders.get(&listed.path) {
            None => true,
            Some(Kept {
                held: Held::Failed(at),
                ..
            }) => at.elapsed() >= RETRY,
            Some(_) => false,
        };
        if !due {
            continue;
        }
        let path = PathBuf::from(&listed.path);
        let held = match start_listed(state, &path, permits) {
            Ok(running) => {
                autostart::clear_failure(state, &path);
                Held::Runs(Box::new(running))
            }
            Err(why) => {
                ewriteln!("{}", safe_inline(&why));
                // With no reason on disk the command that waits says that no answer came.
                let _ = autostart::record_failure(state, &path, &why);
                Held::Failed(Instant::now())
            }
        };
        folders.insert(
            listed.path.clone(),
            Kept {
                added: listed.added,
                held,
            },
        );
    }
}

/// Start the folder at `path` with its stored yes.
fn start_listed(
    state: &StateFolder,
    path: &Path,
    permits: &Arc<Permits>,
) -> Result<Running, String> {
    let live = state.live(path).map_err(|error| error.to_string())?;
    let setup = Setup::new(
        Starter::Autostart,
        Arc::new(PageGuard),
        Arc::clone(permits),
        Box::new(|policy| Fetcher::new(policy, &[])),
    );
    Running::start_folder(Arc::new(live), setup).map_err(|error| error.to_string())
}

/// Write the stop texts of all folders at one time, so that the pages that decide come
/// first in each.
fn stop_all(folders: &BTreeMap<String, Kept>) {
    thread::scope(|scope| {
        for kept in folders.values() {
            if let Held::Runs(running) = &kept.held {
                scope.spawn(move || running.stop());
            }
        }
    });
}
