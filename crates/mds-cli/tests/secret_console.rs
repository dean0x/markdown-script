//! Windows: `mds secret set` asks for the value in a console and shows nothing of it. A
//! pseudo console types an invented value. The Unix side is in `tests/cli_secret.rs`.
#![cfg(windows)]

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

#[allow(dead_code)]
mod pseudo_console;
use pseudo_console::Console;

const VALUE: &str = "invented-value-not-real-4711";
/// The end of the prompt, without the space after it: a console can draw a space in
/// another way.
const PROMPT_END: &str = "shown:";

/// The variables that give a run a home of its own in `folder`.
fn home(folder: &Path) -> [(&'static str, OsString); 3] {
    let local = folder.join("local");
    std::fs::create_dir_all(&local).unwrap();
    [
        ("HOME", folder.as_os_str().to_owned()),
        ("LOCALAPPDATA", local.into_os_string()),
        ("NO_COLOR", OsString::from("1")),
    ]
}

/// Type `keys` at the prompt of `mds secret set KEY`. The result is the exit code, all
/// that the console showed, and what `mds secret list` says after it.
fn typed_at_the_prompt(keys: &str) -> (u32, String, String) {
    let temp = tempfile::tempdir().unwrap();
    let mds = PathBuf::from(env!("CARGO_BIN_EXE_mds"));
    let set = home(temp.path());
    let arguments = "secret set KEY --for https://api.example";
    let mut console = Console::start(&mds, arguments, temp.path(), &set);
    console.shows(PROMPT_END);
    console.type_keys(keys);
    let code = console.exit_code();
    let shown = console.close();

    let listed = Command::new(&mds)
        .args(["secret", "list"])
        .envs(set)
        .output()
        .unwrap();
    assert!(listed.status.success());
    (code, shown, String::from_utf8(listed.stdout).unwrap())
}

#[test]
fn the_console_shows_nothing_of_the_value() {
    let (code, shown, listed) = typed_at_the_prompt(&format!("{VALUE}\r"));
    assert!(!shown.contains(VALUE), "the console shows the value");
    assert_eq!(code, 0, "{shown}");
    assert!(listed.contains("KEY  https://api.example"), "{listed}");
}

#[test]
fn a_paste_of_two_lines_stores_nothing() {
    let (code, shown, listed) = typed_at_the_prompt(&format!("{VALUE}\rsecond-line\r"));
    for line in [VALUE, "second-line"] {
        assert!(
            !shown.contains(line),
            "the console shows a line of the paste"
        );
    }
    assert_eq!(code, 1, "{shown}");
    assert!(listed.contains("No secret is set."), "{listed}");
}

/// The control: this console does show what a person types at a prompt with its echo on.
#[test]
fn a_prompt_with_its_echo_on_shows_the_value() {
    let temp = tempfile::tempdir().unwrap();
    let shell = PathBuf::from(env::var_os("ComSpec").expect("the shell of Windows"));
    let arguments = "/d /c set /p typed=shown:";
    let mut console = Console::start(&shell, arguments, temp.path(), &[]);
    console.shows(PROMPT_END);
    console.type_keys(&format!("{VALUE}\r"));
    console.shows(VALUE);
    console.exit_code();
}
