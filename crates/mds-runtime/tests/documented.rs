//! The Rust example of `docs/libraries.md` runs as it is written, against a folder that a
//! program keeps.

// The error of a read is large by its fields; the example returns it as it is.
#![allow(clippy::result_large_err)]

mod support;

use std::fs;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use mds_runtime::refresh::SystemClock;
use support::running::Folder;

mod example {
    include!("documented/live_pages.rs");

    pub fn run() -> Result<(), mds_runtime::ReadError> {
        main()
    }
}

/// Set for the child alone: it runs the example in the folder of its test.
const CHILD: &str = "MDS_TEST_DOCUMENTED_EXAMPLE";
/// The longest that the child runs.
const CHILD_LIMIT: Duration = Duration::from_secs(60);

#[test]
fn the_example_in_a_child() {
    if std::env::var_os(CHILD).is_some() {
        example::run().unwrap();
    }
}

#[test]
fn the_documented_example_runs_against_a_started_folder() {
    // A checkout on Windows can have CRLF line ends.
    let document = include_str!("../../../docs/libraries.md").replace("\r\n", "\n");
    let written = include_str!("documented/live_pages.rs").replace("\r\n", "\n");
    assert!(
        document.contains(&format!("```rust\n{written}```")),
        "docs/libraries.md does not hold the example of this test"
    );

    let live = Folder::new();
    let page = "---\nask:\n  team: [billing, operations]\n---\nNotes of {{ask.team}}.\n";
    live.template("escalate", page);
    let mut setup = live.setup();
    setup.clock = Arc::new(SystemClock);
    let _running = live.start_with(setup);

    // The child has the state folder of the test, never that of the user.
    let base = live.home().join("base");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "the_example_in_a_child", "--nocapture"])
        .current_dir(live.home())
        .env(CHILD, "1")
        .env("HOME", &base)
        .env("XDG_STATE_HOME", &base)
        .env("LOCALAPPDATA", &base)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A change while the example waits ends its wait. A rename gives the whole new template:
    // no compile reads it while it is empty.
    let next = live.home().join("next.mds");
    let template = live.path("_templates/escalate.mds");
    let end = Instant::now() + CHILD_LIMIT;
    let mut changes = 0;
    while child.try_wait().unwrap().is_none() && Instant::now() < end {
        thread::sleep(Duration::from_secs(1));
        changes += 1;
        fs::write(&next, format!("{page}Change {changes}.\n")).unwrap();
        fs::rename(&next, &template).unwrap();
    }
    // A child that still runs at the limit is stopped with SIGKILL.
    let _ = child.kill();
    let ended = child.wait_with_output().unwrap();

    let shown = String::from_utf8_lossy(&ended.stdout);
    let errors = String::from_utf8_lossy(&ended.stderr);
    assert!(ended.status.success(), "{shown}{errors}");
    assert!(shown.contains("Notes of operations."), "{shown}");
    assert!(shown.contains("Change "), "{shown}");
}
