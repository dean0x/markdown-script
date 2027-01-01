//! `mds start` and `mds stop`: a folder that runs in a window, and each way it stops.

mod common;
mod live_support;
#[allow(dead_code)]
mod net_listener;

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use live_support::{address_file, outputs, remote, run, server, started, until, Home, Run, KEYED};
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

/// Stop the folder from another process, and give the output of the run that ended.
#[track_caller]
fn stopped(home: &Home, start: Run) -> String {
    let (code, text) = run(home.mds(&["stop", "notes"]));
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(text, "Stopped. No program keeps notes now.\n");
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
         {RUNS} Ctrl-C stops it, and then the page says so.\n\
         To start it by itself after you restart the computer: mds start notes --autostart\n",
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

#[test]
fn a_program_of_another_version_is_not_touched() {
    let fake = Server::plain(|_| {
        let status = r#"{"program":"0.0.1","revision":1,"pages":[],"refused":[],"limit":null,"kept":[],"add_to_ignore":[],"faults":[],"watching_off":null,"gone":false,"allow_net":false}"#;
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

/// A run with a list names each secret that it can send, and each other address that can
/// get a value which a secret opened, at its start and also with `--quiet`.
#[test]
fn with_allow_net_the_start_names_each_secret_that_the_run_can_send() {
    const SENDS: &str = "This run can send your secret `KEY` to https://a.test.\n";
    const PASSES: &str =
        "This run can send a value that your secret `KEY` opens to https://b.test.\n";
    for (list, passes) in [
        ("https://a.test,https://b.test", true),
        // The page waits for `b.test`; the run can still send the secret.
        ("https://a.test", false),
    ] {
        for quiet in [true, false] {
            let home = Home::new();
            home.template("keyed", KEYED);
            let mut args = vec!["start", "notes", "--allow-net", list];
            args.extend(quiet.then_some("--quiet"));
            let start = Run::start(home.mds(&args));
            until("no page", || home.notes().join("keyed.md").exists());
            let text = start.wait(SENDS);
            assert_eq!(text.matches(SENDS).count(), 1, "{text}");
            assert_eq!(text.matches(PASSES).count(), usize::from(passes), "{text}");
            stopped(&home, start);
        }
    }
    // Control: a run with no secret says nothing of one.
    let server = server();
    let home = Home::new();
    home.template("plain", &remote(server.port));
    let origin = format!("http://127.0.0.1:{}", server.port);
    let start = Run::start(home.mds(&["start", "notes", "--allow-net", &origin]));
    let text = start.wait("Ctrl-C stops it");
    assert!(!text.contains("secret"), "{text}");
    stopped(&home, start);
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
fn a_redirect_to_another_address_is_named_in_the_window_and_in_the_status() {
    let elsewhere = server();
    let location = format!("http://localhost:{}/secret-place?key=zq", elsewhere.port);
    let source = Server::plain(move |_| {
        let header = format!("Location: {location}\r\n");
        Some(answer("302 Found", &header, ""))
    });
    let home = Home::new();
    home.template("node", &remote(source.port));
    home.allow_all();
    let start = started(&home);
    let why = format!(
        "g: no value from http://127.0.0.1:{}: the server sends the reader to \
         http://localhost:{}, and a live page does not follow that. If you trust that \
         address, write the final address in the template",
        source.port, elsewhere.port
    );
    start.wait(&format!("{}: no answer now: {why}\n", shown("node.md")));
    let (code, status, errors) = outputs(home.mds(&["status", "notes"]));
    assert_eq!((code, errors.as_str()), (Some(0), ""), "{status}");
    assert!(
        status.contains(&format!("  {}: no answer now: {why}\n", shown("node.md"))),
        "{status}"
    );
    let page = home.page("node");
    for text in [&start.text(), &status] {
        assert!(!text.contains("secret-place"), "{text}");
    }
    for part in ["secret-place", "zq", "localhost"] {
        assert!(!page.contains(part), "{page}");
    }
    stopped(&home, start);
    assert_eq!(elsewhere.connections(), 0);
}

/// A value that ends with no new one: the page has the reason, and no error of its own.
#[test]
fn the_window_says_why_a_page_that_was_live_has_no_answer_now() {
    let count = AtomicUsize::new(0);
    let source = Server::plain(move |_| {
        Some(if count.fetch_add(1, Ordering::SeqCst) == 0 {
            let json = "Content-Type: application/json\r\n";
            answer("200 OK", json, r#"{"id":"1"}"#)
        } else {
            answer("500 Internal Server Error", "", "")
        })
    });
    let home = Home::new();
    let template = format!(
        "---\ndata:\n  g: {{url: 'http://127.0.0.1:{}/g', cache: 10s}}\n---\n\
         @if g.id == \"1\":\nopen\n@end\n",
        source.port
    );
    home.template("node", &template);
    home.allow_all();
    let start = started(&home);

    start.wait(&format!(
        "{}: no answer now: g (127.0.0.1:{}): the server answered with HTTP status 500\n",
        shown("node.md"),
        source.port
    ));
    stopped(&home, start);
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

    /// As `nohup` starts it, so that it goes on when its terminal closes.
    #[test]
    fn a_start_with_the_hang_up_ignored_goes_on_after_one() {
        let home = plain();
        home.template("second", "B\n");
        let mut command = home.mds(&["start", "notes"]);
        common::ignore_hang_up(&mut command);
        let start = Run::start(command);
        start.wait(RUNS_MANY);
        start.signal(libc::SIGHUP);
        std::thread::sleep(std::time::Duration::from_secs(1));
        assert!(!start.text().contains("Stopped"), "{}", start.text());
        assert!(!home.page("plain").contains(STOPPED));

        start.signal(libc::SIGTERM);
        let (code, text) = start.finish();
        assert_eq!(code, Some(0), "{text}");
        for page in ["plain", "second"] {
            assert!(home.page(page).contains(STOPPED), "{page}");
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
    fn a_stop_of_a_moved_folder_says_in_one_sentence_that_no_page_got_the_stop_text() {
        let home = plain();
        home.template("second", "B\n");
        let start = Run::start(home.mds(&["start", "notes"]));
        start.wait(RUNS_MANY);
        fs::rename(home.notes(), home.notes().with_file_name("moved")).unwrap();
        start.wait("the live folder is another folder now");
        start.signal(libc::SIGINT);
        let (code, text) = start.finish();
        assert_eq!(code, Some(0), "{text}");
        let said = "Stopped. The folder is not at its path now, so its pages did not get the \
                    stop text.\n";
        assert!(text.ends_with(said), "{text}");
        assert!(!text.contains("plain.md: did not get"), "{text}");
        assert!(!text.contains("kept current"), "{text}");
    }

    #[test]
    fn a_stop_that_wrote_no_page_says_that_no_page_got_the_stop_text() {
        let home = plain();
        home.put("plain.md", "my own notes\n");
        let start = Run::start(home.mds(&["start", "notes"]));
        start.wait("Ctrl-C stops it");
        start.signal(libc::SIGINT);
        let (code, text) = start.finish();
        assert_eq!(code, Some(0), "{text}");
        assert!(
            text.ends_with("Stopped. No page got the stop text.\n"),
            "{text}"
        );
        assert_eq!(home.page("plain"), "my own notes\n");
    }

    #[test]
    fn a_stop_of_a_folder_with_no_page_left_says_only_that_it_stopped() {
        let home = plain();
        let start = Run::start(home.mds(&["start", "notes"]));
        start.wait("Ctrl-C stops it");
        fs::remove_file(home.notes().join("_templates/plain.mds")).unwrap();
        until("the page goes", || !home.notes().join("plain.md").exists());
        start.signal(libc::SIGINT);
        let (code, text) = start.finish();
        assert_eq!(code, Some(0), "{text}");
        assert!(text.ends_with("\nStopped.\n"), "{text}");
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

// ── What Git reports after a stop ───────────────────────────────────────────

/// What Git reports of the live folder.
#[track_caller]
fn reported(home: &Home) -> Vec<String> {
    let args = ["status", "--porcelain", "--untracked-files=all"];
    git(home, &args).lines().map(str::to_owned).collect()
}

/// A folder in a repository with the pages `plain` and `team`, started and stopped.
fn stopped_in_a_repository() -> Home {
    let home = Home::new();
    git(&home, &["init", "-q"]);
    home.template("plain", "A\n");
    home.template("team", "my own words\n");
    let start = started(&home);
    until("the folder has not each page", || {
        home.page("plain").contains('A') && home.page("team").contains("my own words")
    });
    stopped(&home, start);
    home
}

/// `mv _templates/team.mds team.md`, also over a page, which is read-only.
fn make_team_ordinary(home: &Home) {
    let page = home.notes().join("team.md");
    #[cfg(windows)]
    fs::remove_file(&page).unwrap();
    fs::rename(home.notes().join("_templates/team.mds"), page).unwrap();
}

/// `mds stop` for a folder that no program keeps, with what it says.
#[track_caller]
fn stop_again(home: &Home) -> String {
    let (code, text) = run(home.mds(&["stop", "notes"]));
    assert_eq!(code, Some(0), "{text}");
    text
}

const NEW: [&str; 2] = ["?? LIVE.md", "?? _templates/plain.mds"];

#[test]
fn a_stop_frees_the_name_of_a_file_that_is_no_live_page() {
    let home = stopped_in_a_repository();
    make_team_ordinary(&home);
    assert_eq!(reported(&home), NEW, "Git still hides the file");
    assert_eq!(stop_again(&home), "No program keeps notes.\n");
    assert_eq!(reported(&home), [NEW[0], NEW[1], "?? team.md"]);
}

/// Git must not report a page only because it can not be read: it can hold a private
/// value.
#[cfg(unix)]
#[test]
fn a_stop_keeps_the_name_of_a_page_that_can_not_be_read() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = stopped_in_a_repository();
    make_team_ordinary(&home);
    let plain = home.notes().join("plain.md");
    let mode = |mode| fs::set_permissions(&plain, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o000);
    let text = stop_again(&home);
    let status = reported(&home);
    mode(0o400);
    assert_eq!(text, "No program keeps notes.\n");
    assert_eq!(status, [NEW[0], NEW[1], "?? team.md"]);
}

#[test]
fn a_stop_writes_no_block_into_an_exclude_file_that_has_none() {
    let home = stopped_in_a_repository();
    let exclude = home.notes().join(".git/info/exclude");
    fs::write(&exclude, "# mine\n").unwrap();
    assert_eq!(stop_again(&home), "No program keeps notes.\n");
    assert_eq!(fs::read(&exclude).unwrap(), b"# mine\n");
}

/// The repository is not of the folder any more, as after `git init --separate-git-dir`.
#[test]
fn a_stop_is_good_when_the_exclude_file_is_not_its_to_write() {
    let home = stopped_in_a_repository();
    make_team_ordinary(&home);
    let moved = home.temp.path().join("home/data.git");
    fs::rename(home.notes().join(".git"), &moved).unwrap();
    let link = format!("gitdir: {}\n", moved.display());
    fs::write(home.notes().join(".git"), link).unwrap();
    let exclude = moved.join("info/exclude");
    let before = fs::read(&exclude).unwrap();

    let text = stop_again(&home);
    let said = "No program keeps notes.\n\
                Git can still ignore a file that is not a live page: the exclude file of Git \
                can not be written: the repository is outside the work tree and does not \
                name it.\n";
    assert_eq!(text, said);
    assert_eq!(fs::read(&exclude).unwrap(), before);
}

/// A run with a list permits what the templates read at its start. A page that it does
/// not permit needs a new start, and no yes helps it: a template that came later, an
/// address that is not in the list, and a changed request with its last text.
#[test]
fn a_run_with_a_list_says_that_a_page_needs_a_new_start() {
    let (listed, other) = (server(), server());
    let home = Home::new();
    home.template("in", &remote(listed.port));
    let origin = format!("http://127.0.0.1:{}", listed.port);
    let start = Run::start(home.mds(&["start", "notes", "--allow-net", &origin]));
    start.wait("Ctrl-C stops it");
    assert!(home.page("in").contains("id seven"), "{}", home.page("in"));

    let why = |port: u16| {
        format!(
            "the run permits only the addresses that its templates read at its start. Start \
             the folder again with an --allow-net that names http://127.0.0.1:{port}"
        )
    };
    let line = |page: &str, port: u16| {
        format!(
            "{}: needs a new start: {}.\n",
            shown(&format!("{page}.md")),
            why(port)
        )
    };
    home.template("late", &remote(listed.port));
    start.wait(&line("late", listed.port));
    home.template("far", &remote(other.port));
    start.wait(&line("far", other.port));
    // A new data source of a listed address.
    home.put("_templates/cfg.json", r#"{"id":"1"}"#);
    home.template(
        "in",
        &format!(
            "---\ndata:\n  cfg: ./cfg.json\n  g: {{url: '{origin}/g/{{{{cfg.id}}}}', cache: \
             1h}}\n---\nid {{{{g.id}}}}\n"
        ),
    );
    start.wait(&line("in", listed.port));

    const NOTICE: &str = "This page waits for a new start of its live folder by the owner of \
                          this computer. Do not start it for them.\n";
    let new = home.page("late");
    assert!(new.starts_with(NOTICE), "{new}");
    assert!(!new.contains("OLD:") && !new.contains("id seven"), "{new}");
    let kept = home.page("in");
    assert!(
        kept.starts_with(&format!("{NOTICE}OLD: The value below is from ")),
        "{kept}"
    );
    assert!(
        kept.contains(". It gets no new value before the new start.\n\nid seven\n"),
        "{kept}"
    );

    let (code, out, errors) = outputs(home.mds(&["read", "notes/late.md"]));
    assert_eq!((code, out.as_str()), (Some(7), ""), "{errors}");
    assert_eq!(
        errors,
        format!(
            "notes/late.md: needs a new start of its live folder before it reads a network \
             address. A person must stop the program of notes and start it again with \
             `--allow-net`. A program must not do this for them.\n  {}\n",
            why(listed.port)
        )
    );

    let (code, status, errors) = outputs(home.mds(&["status", "notes"]));
    assert_eq!((code, errors.as_str()), (Some(0), ""), "{status}");
    for page in ["far", "in", "late"] {
        let port = if page == "far" {
            other.port
        } else {
            listed.port
        };
        let said = format!(
            "  {}: needs a new start: {}\n",
            shown(&format!("{page}.md")),
            why(port)
        );
        assert!(status.contains(&said), "{said:?}:\n{status}");
    }
    let (_, all, _) = outputs(home.mds(&["status"]));
    assert!(all.contains(". Pages: needs a new start: 3."), "{all}");
    assert!(!start.text().contains("needs your yes"), "{}", start.text());
    stopped(&home, start);
    assert_eq!(other.connections(), 0);
    assert!(home.allowed().is_empty());
}
