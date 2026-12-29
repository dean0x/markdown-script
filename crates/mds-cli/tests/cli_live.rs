//! `mds start` and `mds stop`: a folder that runs in a window, and each way it stops.

mod common;
mod live_support;
#[allow(dead_code)]
mod net_listener;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use live_support::{remote, run, server, until, Home, Run};
use mds_runtime::state::{Owner, Starter};
use net_listener::{answer, Server};

const RUNS: &str = "This window keeps it fresh.";

/// The text on a page after its folder stopped.
const STOPPED: &str = "the engine stopped";

/// The path of the page `name` as a message shows it.
fn shown(name: &str) -> String {
    Path::new("notes").join(name).display().to_string()
}

/// A folder with one page that says `A` and sends nothing.
fn plain() -> Home {
    let home = Home::new();
    home.template("plain", "A\n");
    home
}

/// `mds start notes`, run until its pages are reported.
#[track_caller]
fn started(home: &Home) -> Run {
    let start = Run::start(home.mds(&["start", "notes"]));
    start.wait("Ctrl-C stops it");
    start
}

/// Stop the folder from another process, and give the output of the run that ended.
#[track_caller]
fn stopped(home: &Home, start: Run) -> String {
    let (code, text) = run(home.mds(&["stop", "notes"]));
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        text,
        "Stopped. The pages of notes now say that they are not kept current.\n"
    );
    let (code, text) = start.finish();
    assert_eq!(code, Some(0), "{text}");
    text
}

#[test]
fn a_folder_with_no_address_needs_no_terminal_and_stops_from_another_window() {
    let home = plain();
    let start = started(&home);
    let text = start.text();
    let report = format!(
        "1 page is live: {}. To make your own, read {}, or tell your agent to read it.\n\
         {RUNS} Ctrl-C stops it, and then the page says so.\n",
        shown("plain.md"),
        shown("LIVE.md")
    );
    assert_eq!(text, report);
    assert!(home.page("plain").contains('A'));

    let text = stopped(&home, start);
    assert!(text.contains("Stopped by `mds stop`."), "{text}");
    assert!(
        home.page("plain").contains(STOPPED),
        "{}",
        home.page("plain")
    );
}

#[test]
fn stop_with_no_program_says_so_and_makes_nothing() {
    let home = plain();
    let before = home.files();
    let (code, text) = run(home.mds(&["stop", "notes"]));
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(text, "No program keeps notes.\n");
    assert_eq!(home.files(), before);
    let (code, text) = run(home.mds(&["stop", "missing"]));
    assert_eq!(code, Some(2), "{text}");
    assert!(!home.temp.path().join("missing").exists());
}

/// The test holds the folder and never looks for the request: `mds stop` waits its whole
/// time, names the process and leaves it.
#[test]
fn a_program_that_does_not_stop_is_named_and_left_alone() {
    let home = plain();
    let live = home.live();
    let _lock = live.claim(Starter::Window).unwrap();
    let (code, text) = run(home.mds(&["stop", "notes"]));
    assert_eq!(code, Some(2), "{text}");
    let pid = std::process::id();
    assert_eq!(
        text,
        format!("The program (process {pid}) did not stop in 30 seconds. It still keeps notes.\n")
    );
    let owner = live.owner_now().unwrap().expect("the folder is still held");
    assert!(live.stop_asked(&owner));
}

#[test]
fn a_request_to_stop_another_run_does_nothing() {
    let home = plain();
    let start = started(&home);
    let live = home.live();
    let owner = live.owner_now().unwrap().unwrap();
    let others = [
        Owner {
            pid: owner.pid + 1,
            ..owner
        },
        Owner {
            started: owner.started - 1,
            ..owner
        },
    ];
    for (round, other) in (1..).zip(others) {
        live.ask_to_stop(&other).unwrap();
        // The lines come from the loop that also looks for the request.
        home.template("plain", "@if\n");
        start.wait_times("has an error", round);
        home.template("plain", "A\n");
        start.wait_times("good again", round);
        assert_eq!(live.owner_now().unwrap(), Some(owner), "{other:?}");
    }
    stopped(&home, start);
}

#[test]
fn a_second_start_names_the_first_and_changes_nothing() {
    let home = plain();
    let start = started(&home);
    let pid = start.child.id();
    let before = home.files();
    for (folder, which) in [
        ("notes", "this folder"),
        ("notes/_templates", "a folder around this folder"),
        (".", "a folder inside this folder"),
    ] {
        let (code, text) = run(home.mds(&["start", folder]));
        assert_eq!(code, Some(2), "{folder}: {text}");
        assert!(
            text.contains(&format!("{which} is in use by a window (process {pid})")),
            "{folder}: {text}"
        );
        assert_eq!(home.files(), before, "{folder}");
    }
    stopped(&home, start);
}

/// The one address file below the home.
fn address_file(home: &Home) -> PathBuf {
    let files = home.files();
    let mut found = files.keys().filter(|path| path.ends_with("address.json"));
    let file = found.next().expect("no address file").clone();
    assert!(found.next().is_none());
    file
}

#[test]
fn a_program_of_another_version_is_not_touched() {
    let fake = Server::plain(|_| {
        let status = r#"{"program":"0.0.1","revision":1,"pages":[],"refused":[],"limit":null,"kept":[],"add_to_ignore":[],"faults":[],"watching_off":null,"gone":false}"#;
        Some(answer(
            "200 OK",
            "Content-Type: application/json\r\n",
            status,
        ))
    });
    let home = plain();
    home.allow_all();
    let start = started(&home);
    let file = address_file(&home);
    let real = fs::read_to_string(&file).unwrap();
    let mut address: serde_json::Value = serde_json::from_str(&real).unwrap();
    address["port"] = fake.port.into();
    fs::write(&file, address.to_string()).unwrap();

    let other = "is kept by mds 0.0.1";
    let again = "Stop it with Ctrl-C in its window, then run `mds start";
    for args in [
        &["stop", "notes"][..],
        &["allow", "notes"],
        &["allow", "notes", "--remove"],
        &["start", "notes"],
    ] {
        let (code, text) = run(home.mds(args));
        assert_eq!(code, Some(2), "{args:?}: {text}");
        assert!(text.contains(other), "{args:?}: {text}");
        assert!(text.contains(again), "{args:?}: {text}");
    }
    let live = home.live();
    let owner = live.owner_now().unwrap().expect("the program still runs");
    assert!(!live.stop_asked(&owner), "a request was written");

    // Control: the same program with its own version takes the stop.
    fs::write(&file, real).unwrap();
    stopped(&home, start);
}

#[test]
fn with_allow_net_nothing_is_asked_or_stored_and_no_other_address_is_sent_to() {
    let (listed, other) = (server(), server());
    let home = Home::new();
    home.template("in", &remote(listed.port));
    home.template("out", &remote(other.port));
    let origin = format!("http://127.0.0.1:{}", listed.port);
    let start = Run::start(home.mds(&["start", "notes", "--allow-net", &origin]));
    let text = start.wait("Ctrl-C stops it");
    assert!(
        text.contains(&format!(
            "_templates/out.mds: needs http://127.0.0.1:{}, which is not in --allow-net.\n",
            other.port
        )),
        "{text}"
    );
    assert!(!text.contains("[y/N]"), "{text}");
    assert!(home.page("in").contains("id seven"), "{}", home.page("in"));
    assert!(!home.page("out").contains("id seven"));
    stopped(&home, start);
    assert!(home.allowed().is_empty());
    assert!(listed.connections() >= 1);
    assert_eq!(other.connections(), 0);

    // Control: with the other address in the list, the request goes out.
    let both = format!("{origin},http://127.0.0.1:{}", other.port);
    let start = Run::start(home.mds(&["start", "notes", "--allow-net", &both]));
    start.wait("Ctrl-C stops it");
    stopped(&home, start);
    assert!(other.connections() >= 1);
}

#[test]
fn with_allow_net_a_free_answer_in_a_url_is_refused_with_its_reason() {
    let home = Home::new();
    home.template(
        "free",
        "---\ndata:\n  b: {url: 'http://127.0.0.1:1/{{ask.q}}'}\nask:\n  q: text\n---\n{{b.id}}\n",
    );
    let start = Run::start(home.mds(&["start", "notes", "--allow-net", "http://127.0.0.1:1"]));
    let text = start.wait("Ctrl-C stops it");
    assert!(
        text.contains("takes free text from the question `q`. `--allow-net` does not permit"),
        "{text}"
    );
    stopped(&home, start);

    let (code, text) = run(home.mds(&["start", "notes", "--allow-net", "ftp://a.test"]));
    assert_eq!(code, Some(2), "{text}");
    assert!(text.contains("--allow-net item"), "{text}");
}

#[test]
fn quiet_hides_the_status_lines_and_never_a_page_that_is_not_good() {
    let home = plain();
    home.template("bad", "@if\n");
    let start = Run::start(home.mds(&["start", "notes", "--quiet"]));
    start.wait("has an error");
    home.template("plain", "@if\n");
    start.wait(&format!("{}: has an error", shown("plain.md")));
    // A page that is good again is a status line. The look that reports the next error has
    // seen the good page.
    home.template("plain", "A\n");
    until("the page is not good again", || {
        home.page("plain").contains('A')
    });
    home.template("other", "@if\n");
    start.wait(&format!("{}: has an error", shown("other.md")));
    let (code, _) = run(home.mds(&["stop", "notes"]));
    assert_eq!(code, Some(0));
    let (code, text) = start.finish();
    assert_eq!(code, Some(0), "{text}");
    for line in text.lines() {
        assert!(line.contains("has an error"), "{line:?} in:\n{text}");
    }
}

#[cfg(debug_assertions)]
#[test]
fn a_page_that_panics_leaves_the_others_and_the_run_exits_101() {
    let home = plain();
    home.template("boom", "B\n");
    let mut command = home.mds(&["start", "notes"]);
    command.env("MDS_TEST_PANIC", "compile:boom");
    let start = Run::start(command);
    let text = start.wait("Ctrl-C stops it");
    assert!(text.contains("mds: internal compiler error"), "{text}");
    assert!(home.page("plain").contains('A'));
    let (code, text) = run(home.mds(&["stop", "notes"]));
    assert_eq!(code, Some(0), "{text}");
    let (code, text) = start.finish();
    assert_eq!(code, Some(101), "{text}");
    assert!(
        home.page("plain").contains(STOPPED),
        "{}",
        home.page("plain")
    );
}

/// A failed write of a status line is no panic, and the stop texts are written.
#[test]
fn a_closed_error_output_does_not_stop_the_stop_texts() {
    let home = plain();
    let mut command = home.mds(&["start", "notes"]);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(common::closed_pipe());
    let mut start = common::ChildGuard(command.spawn().unwrap());
    until("the folder has no page", || {
        home.page("plain").contains('A')
    });
    // A change that the loop reports into the closed output.
    home.template("plain", "@if\n");
    until("the page has no error", || {
        !home.page("plain").contains('A')
    });
    home.template("plain", "A\n");
    until("the page is not good again", || {
        home.page("plain").contains('A')
    });
    let (code, text) = run(home.mds(&["stop", "notes"]));
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(start.wait_status().code(), Some(0));
    assert!(
        home.page("plain").contains(STOPPED),
        "{}",
        home.page("plain")
    );
}

// ── With no template ────────────────────────────────────────────────────────

const ADD: &str = "Add the page and allow this address for this folder?";

/// A folder of ordinary pages, two of them in capitals of the extension.
fn ordinary() -> Home {
    let home = Home::new();
    for name in ["a.md", "b.md", "C.MD", "node.txt"] {
        home.put(name, "mine\n");
    }
    home.put("sub/d.md", "mine\n");
    home
}

#[test]
fn with_no_template_and_no_terminal_the_example_is_offered_and_nothing_is_made() {
    let home = ordinary();
    let before = home.files();
    let (code, text) = run(home.mds(&["start", "notes"]));
    assert_eq!(code, Some(2), "{text}");
    let offer = format!(
        "notes has 3 Markdown pages and no live page. Your pages stay as they are.\n\
         I can add one example: {}, the Node.js versions that get security fixes now.\n\
         It reads https://endoflife.date. The request sends only this address. No text of this \
         folder leaves.\n{ADD}\nA person must run this command in a terminal. Nothing is stored.\n",
        shown("node.md")
    );
    assert_eq!(text, offer);
    assert_eq!(home.files(), before);
}

// ── Git ─────────────────────────────────────────────────────────────────────

/// Git in `notes`' repository, with no setting of the computer.
#[track_caller]
fn git(home: &Home, args: &[&str]) -> String {
    let none = home.temp.path().join("no-config");
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t.test",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(home.notes())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &none)
        .env("HOME", home.temp.path().join("home"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn git_reports_only_the_templates_and_live_md_as_new() {
    let home = Home::new();
    git(&home, &["init", "-q"]);
    home.put("kept.md", "mine\n");
    git(&home, &["add", "kept.md"]);
    git(&home, &["commit", "-q", "-m", "one"]);
    home.template("plain", "A\n");
    let expected = "?? LIVE.md\n?? _templates/plain.mds\n?? _templates/two.mds\n";

    let start = started(&home);
    home.template("two", "B\n");
    until("no second page", || home.page("two").contains('B'));
    let new = git(&home, &["status", "--porcelain", "--untracked-files=all"]);
    assert_eq!(new, expected);
    stopped(&home, start);
    let new = git(&home, &["status", "--porcelain", "--untracked-files=all"]);
    assert_eq!(new, expected);
}

#[test]
fn a_page_name_that_git_tracks_is_refused_also_after_a_branch_switch() {
    let home = Home::new();
    git(&home, &["init", "-q"]);
    home.put("tracked.md", "theirs\n");
    home.put("later.md", "of the branch\n");
    git(&home, &["add", "tracked.md"]);
    git(&home, &["commit", "-q", "-m", "one"]);
    git(&home, &["checkout", "-q", "-b", "other"]);
    git(&home, &["add", "later.md"]);
    git(&home, &["commit", "-q", "-m", "two"]);
    git(&home, &["checkout", "-q", "main"]);
    assert!(!home.notes().join("later.md").exists());
    home.template("tracked", "MINE\n");
    home.template("later", "MINE\n");

    let start = started(&home);
    let text = start.text();
    let refused = format!("{}: is not written", shown("tracked.md"));
    assert!(text.contains(&refused), "{text}");
    assert_eq!(home.page("tracked"), "theirs\n");
    assert!(home.page("later").contains("MINE"));

    // The branch puts its own file where the page was; the page is not written again.
    git(&home, &["checkout", "-q", "other"]);
    home.template("later", "MINE AGAIN\n");
    home.template("plain", "A\n");
    until("no new page", || home.page("plain").contains('A'));
    assert_eq!(home.page("later"), "of the branch\n");
    stopped(&home, start);
    assert_eq!(home.page("later"), "of the branch\n");
    assert_eq!(home.page("tracked"), "theirs\n");
}

#[cfg(unix)]
mod signals {
    use super::*;
    use live_support::{On, Terminal};

    const RUNS_MANY: &str = "This window keeps them fresh.";

    #[test]
    fn each_signal_writes_the_stop_text_on_each_page_and_exits_0() {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            let home = plain();
            home.template("second", "B\n");
            let start = Run::start(home.mds(&["start", "notes"]));
            start.wait(RUNS_MANY);
            start.signal(signal);
            let (code, text) = start.finish();
            assert_eq!(code, Some(0), "{signal}: {text}");
            assert!(
                text.ends_with("Stopped. The pages now say that they are not kept current.\n"),
                "{signal}: {text}"
            );
            for page in ["plain", "second"] {
                assert!(home.page(page).contains(STOPPED), "{signal}: {page}");
            }
        }
    }

    #[test]
    fn a_second_signal_at_once_changes_nothing() {
        let home = plain();
        for page in 0..30 {
            home.template(&format!("p{page}"), "B\n");
        }
        let start = Run::start(home.mds(&["start", "notes"]));
        start.wait(RUNS_MANY);
        for signal in [libc::SIGINT, libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            start.signal(signal);
        }
        let (code, text) = start.finish();
        assert_eq!(code, Some(0), "{text}");
        for page in 0..30 {
            assert!(home.page(&format!("p{page}")).contains(STOPPED), "{page}");
        }
    }

    #[test]
    fn a_no_to_the_example_writes_nothing_and_exits_0() {
        for typed in ["n\n", "\n", "\u{4}"] {
            let home = ordinary();
            let before = home.files();
            let mut terminal = Terminal::start(home.mds(&["start", "notes"]), On::Both);
            terminal.answer(typed);
            let (code, text) = terminal.run.finish();
            assert_eq!(code, Some(0), "{typed:?}: {text}");
            assert!(
                text.contains("To make a page, put a template in notes/_templates/"),
                "{typed:?}: {text}"
            );
            assert_eq!(home.files(), before, "{typed:?}");
        }
    }
}
