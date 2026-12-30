//! Windows: a person closes the console window of `mds start`. Windows ends the process
//! when a handler of `CTRL_CLOSE_EVENT` returns, and the one of `ctrlc` returns at once.
//! So this handler asks for the same stop as a signal, and returns only when the run
//! wrote its stop texts.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::core::BOOL;
use windows_sys::Win32::System::Console::{SetConsoleCtrlHandler, CTRL_CLOSE_EVENT};

/// The longest wait for the run. Windows ends the process about 5 seconds after the
/// close, so a longer wait has no use.
const WAIT: Duration = Duration::from_secs(5);
const STEP: Duration = Duration::from_millis(10);

/// Where the handler asks for the stop. A handler of Windows gets no value of ours.
static STOP: OnceLock<SyncSender<()>> = OnceLock::new();
static ENDED: AtomicBool = AtomicBool::new(false);

/// The run that a close waits for. Its drop, also after an error or a panic, ends the
/// wait.
#[must_use]
pub(crate) struct Run(());

impl Drop for Run {
    fn drop(&mut self) {
        ENDED.store(true, Ordering::SeqCst);
    }
}

/// Send `stop` when the console window closes, and wait until the result is dropped.
/// Call it after each other handler, because Windows calls the last one first. A program
/// has one run.
pub(crate) fn take(stop: SyncSender<()>) -> io::Result<Run> {
    if STOP.set(stop).is_err() {
        return Err(io::Error::other("the close of the window is taken already"));
    }
    // SAFETY: `on_event` has the signature of a handler, it is a function of this program,
    // so it lives as long as the process, and it reads only statics that are safe to share
    // between threads.
    if unsafe { SetConsoleCtrlHandler(Some(on_event), 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Run(()))
}

/// Windows calls this on a thread of its own. It has nothing that can panic, it prints
/// nothing, and it takes no lock that the run holds.
extern "system" fn on_event(event: u32) -> BOOL {
    if event != CTRL_CLOSE_EVENT {
        // Not handled: the handler of `ctrlc` gets it.
        return 0;
    }
    if let Some(stop) = STOP.get() {
        // A full channel holds a stop already.
        let _ = stop.try_send(());
    }
    let began = Instant::now();
    while !ENDED.load(Ordering::SeqCst) && began.elapsed() < WAIT {
        thread::sleep(STEP);
    }
    1
}
