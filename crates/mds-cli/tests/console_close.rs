//! Windows: a close of the console window, proved with a real close event. A pseudo console
//! runs a program, and `ClosePseudoConsole` makes Windows send `CTRL_CLOSE_EVENT` to it.
#![cfg(windows)]

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::sync_channel;
use std::thread;
use std::time::Duration;

/// The handler of `mds start`, so that a small program of this file can also use it.
#[path = "../src/live/console_close.rs"]
mod console_close;
#[allow(dead_code)]
mod pseudo_console;
use pseudo_console::{until, Console, LIMIT};

/// Set for the small program of the control: `with` or `without` the handler.
const CONTROL: &str = "MDS_CLOSE_CONTROL";
/// The test that is the small program.
const PROGRAM: &str = "the_small_program_of_the_control";
/// How long the stop of the small program takes.
const SLOW_STOP: Duration = Duration::from_secs(1);

// ── `mds start` ─────────────────────────────────────────────────────────────

#[test]
fn a_close_of_the_console_window_writes_the_stop_text_of_each_page() {
    let temp = tempfile::tempdir().unwrap();
    let notes = temp.path().join("notes");
    fs::create_dir_all(notes.join("_templates")).unwrap();
    let pages: Vec<String> = (0..20).map(|page| format!("p{page}")).collect();
    for page in &pages {
        let template = notes.join("_templates").join(format!("{page}.mds"));
        fs::write(template, "alpha\n").unwrap();
    }
    // A home of its own, so the real state folder is not touched.
    let home = temp.path().join("home");
    fs::create_dir_all(home.join("local")).unwrap();
    let set = [
        ("HOME", home.clone().into_os_string()),
        ("LOCALAPPDATA", home.join("local").into_os_string()),
        ("NO_COLOR", OsString::from("1")),
    ];
    let mds = PathBuf::from(env!("CARGO_BIN_EXE_mds"));
    let mut console = Console::start(&mds, "start notes", temp.path(), &set);

    let text =
        |page: &String| fs::read_to_string(notes.join(format!("{page}.md"))).unwrap_or_default();
    until("the pages are not live", || {
        pages.iter().all(|page| text(page).contains("alpha"))
    });
    for page in &pages {
        assert!(!text(page).contains("NOT LIVE since"), "{}", text(page));
    }

    let output = console.close();
    for page in &pages {
        let text = text(page);
        assert!(
            text.contains("NOT LIVE since") && text.contains("alpha"),
            "{page} has no stop text:\n{text}\nThe console wrote:\n{output}"
        );
    }
}

// ── The control ─────────────────────────────────────────────────────────────

/// Not a test of its own: the small program of the control, which runs only when
/// [`CONTROL`] is set. It takes a stop as `mds start` does, and its stop takes
/// [`SLOW_STOP`] before it writes its file.
#[test]
fn the_small_program_of_the_control() {
    let Ok(handler) = env::var(CONTROL) else {
        return;
    };
    let (sent, signals) = sync_channel(1);
    let signal = sent.clone();
    ctrlc::set_handler(move || {
        let _ = signal.try_send(());
    })
    .unwrap();
    // After `ctrlc`, as in `mds start`.
    let _run = (handler == "with").then(|| console_close::take(sent).unwrap());
    fs::write("ready", "").unwrap();
    signals.recv_timeout(LIMIT).expect("no stop came");
    thread::sleep(SLOW_STOP);
    fs::write("stopped", "").unwrap();
}

/// Whether the small program wrote the end of its stop after the close of its console.
fn finishes_its_stop(handler: &str) -> bool {
    let temp = tempfile::tempdir().unwrap();
    let set = [(CONTROL, OsString::from(handler))];
    let arguments = format!("--exact {PROGRAM} --nocapture");
    let program = env::current_exe().unwrap();
    let mut console = Console::start(&program, &arguments, temp.path(), &set);
    until(
        "the control did not run: the small program is not ready",
        || temp.path().join("ready").exists(),
    );
    console.close();
    temp.path().join("stopped").exists()
}

#[test]
fn only_the_handler_of_the_close_gives_the_stop_its_time() {
    assert!(
        !finishes_its_stop("without"),
        "the control did not run: a close did not end a program with no handler of ours"
    );
    assert!(
        finishes_its_stop("with"),
        "the handler did not wait for the stop"
    );
}
