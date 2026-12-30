//! A Git repository of a test, with its own home and config.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mds_runtime::repo::GitProgram;

/// The settings of the Git of a test: nothing of the computer that runs it.
pub fn settings(command: &mut Command, home: &Path) {
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("GIT_")
        {
            command.env_remove(key);
        }
    }
    command
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
}

/// The Git that the writer of a test runs.
pub fn program(home: &Path) -> GitProgram {
    let home = home.to_path_buf();
    GitProgram::default().set_up(move |command| settings(command, &home))
}

/// Run `git <args>` in `folder` and give what it says.
#[track_caller]
pub fn git(home: &Path, folder: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    settings(&mut command, home);
    let output = command
        .current_dir(folder)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout).unwrap()
}

/// A new repository at `folder`, which is made.
pub fn init(home: &Path, folder: &Path) -> PathBuf {
    fs::create_dir_all(folder).unwrap();
    git(home, folder, &["init", "-q", "-b", "main"]);
    fs::canonicalize(folder).unwrap()
}

/// The files that Git reports as new or changed, in name order.
pub fn status(home: &Path, folder: &Path) -> Vec<String> {
    let text = git(
        home,
        folder,
        &["status", "--porcelain", "--untracked-files=all"],
    );
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    lines.sort();
    lines
}
