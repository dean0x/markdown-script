//! The call `read`: a path of a template or of a page file gives the page of the program
//! that holds its live folder, or a typed error. It makes nothing on disk.
//!
//! Each test gives its own state folder, never that of the user. A rule of time is proven
//! by a gate or by the clock of the reader, never by a sleep.

// The error of a read is large by its fields; a test returns it as it is.
#![allow(clippy::result_large_err)]

mod support;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime};

use mds::{list_sends_virtual_fs, AllowItem, SecretValue};
use mds_runtime::client::AskLimits;
use mds_runtime::folder::{Running, Setup};
use mds_runtime::read::{
    holding_folder, read_from, Freshness, ReadError, ReadLimits, Reading, FIRST_READ,
};
use mds_runtime::refresh::Clock as _;
use mds_runtime::secrets::SecretStore;
use mds_runtime::snapshot::Files;
use mds_runtime::state::Starter;
use mds_runtime::trust::{give, Grant, PersonAtTerminal};
use mds_runtime::Question;
use support::live::Hands;
use support::running::{until, Folder};
use support::site::LIMIT;
use support::{reply, Server, World};

const TWO: &str = "---\nask:\n  service: [billing, search]\n  env: [prod, test]\n---\n\
                   {{ask.service}} in {{ask.env}}.\n";
const ONE: &str =
    "---\nask:\n  service: [billing, search]\n---\n# Deploy\n\n{{ask.service}} now.\n";
const FREE: &str = "---\nask:\n  who: text\n---\nHello {{ask.who}}.\n";

/// The names of `questions`.
fn names(questions: &[Question]) -> Vec<&str> {
    let questions = questions.iter();
    questions.map(|question| question.name.as_str()).collect()
}

fn still(folder: &Folder) -> Setup {
    let mut setup = folder.setup();
    setup.watchers = None;
    setup.look_every = Duration::from_secs(3600);
    setup
}

#[track_caller]
fn looked(running: &Running) {
    assert!(running.look_now(LIMIT), "the look did not end");
    assert!(running.settle(LIMIT), "the publisher did not end");
}

#[track_caller]
fn running(templates: &[(&str, &str)]) -> (Folder, Running) {
    let live = Folder::new();
    for (name, text) in templates {
        live.template(name, text);
    }
    let running = live.start_with(still(&live));
    looked(&running);
    (live, running)
}

/// Wait until the file `file` holds `part` and the program shows it: the file is written
/// first.
#[track_caller]
fn holds(live: &Folder, running: &Running, file: &str, part: &str) {
    live.holds(file, part);
    assert!(running.settle(LIMIT), "the publisher did not end");
}

/// The variables of the test: its own base, and never that of the user.
fn variables(world: &World) -> impl FnMut(&str) -> Option<OsString> {
    let base: OsString = world.temp.path().join("base").into();
    move |name| matches!(name, "HOME" | "XDG_STATE_HOME" | "LOCALAPPDATA").then(|| base.clone())
}

fn read_with(
    world: &World,
    clock: &Hands,
    path: &Path,
    answers: &[(&str, &str)],
    first_text: Duration,
) -> Result<Reading, ReadError> {
    let limits = ReadLimits {
        first_text,
        ask: AskLimits::default(),
    };
    read_from(variables(world), clock, path, answers, &limits)
}

/// Read the file `file` of the live folder with the clock of its program.
fn read(live: &Folder, file: &str, answers: &[(&str, &str)]) -> Result<Reading, ReadError> {
    let path = live.path(file);
    read_with(&live.world, &live.clock, &path, answers, FIRST_READ)
}

#[track_caller]
fn text(live: &Folder, file: &str, answers: &[(&str, &str)]) -> Reading {
    match read(live, file, answers) {
        Ok(reading) => reading,
        Err(error) => panic!("{file}: {error}"),
    }
}

#[track_caller]
fn fails(live: &Folder, file: &str, answers: &[(&str, &str)]) -> ReadError {
    match read(live, file, answers) {
        Ok(reading) => panic!("{file}: {}", reading.text),
        Err(error) => error,
    }
}

/// Give the yes for what the page `name` sends.
fn allow(live: &Folder, name: &str) {
    let files = Files::new(live.folder.path(), live.clock.clone());
    let entry = live.path(&format!("_templates/{name}.mds"));
    let seen = list_sends_virtual_fs(files.page(&entry).unwrap(), entry.to_str().unwrap(), None);
    let person = PersonAtTerminal::stated_by_the_caller();
    give(&live.folder, person, &seen.unwrap(), &[]).unwrap();
}

/// A run with a list that does not name the address: a new start is its own error, with
/// the address. Control: a run with an empty list stands for a yes that can not be used,
/// and its page still waits for a yes.
#[test]
fn only_a_run_with_a_list_that_names_an_address_needs_a_new_start() {
    let server = Server::replying(reply("200 OK", &[], "{}"));
    let template = format!(
        "---\ndata:\n  u: {{url: '{}'}}\n---\n{{{{u.id}}}}\n",
        server.url("/a")
    );
    let other = AllowItem::parse("http://127.0.0.1:1").unwrap();
    for items in [vec![other], Vec::new()] {
        let listed = !items.is_empty();
        let live = Folder::new();
        live.template("deploy", &template);
        let mut setup = still(&live);
        setup.grant = Some(Grant::for_run(&items, &[]).unwrap());
        let running = live.start_with(setup);
        looked(&running);

        assert_eq!(running.status().allow_net, listed);
        match fails(&live, "deploy.md", &[]) {
            ReadError::NeedsStart { why: Some(why), .. } if listed => {
                assert!(why.ends_with(&server.url("")), "{why}");
            }
            ReadError::NeedsYes { .. } if !listed => {}
            other => panic!("{listed}: {other:?}"),
        }
    }
    assert_eq!(server.count(), 0);
}

/// A page with a secret waits for the yes first, and names no command before it. Then it
/// waits for the secret, and says the command that a person runs; with both origins when
/// the secret is set for another one.
#[test]
fn a_page_waits_for_the_yes_and_then_for_its_secret() {
    const RUN: &str = "A person must run `mds secret set KEY --for https://127.0.0.1:2` in a \
                       terminal.";
    let live = Folder::new();
    live.template(
        "keyed",
        "---\ndata:\n  k:\n    url: 'https://127.0.0.1:2/k'\n    headers: {authorization: \
         {secret: KEY, prefix: ''}}\n---\n{{k.id}}\n",
    );
    let running = live.start_with(still(&live));
    looked(&running);
    match fails(&live, "keyed.md", &[]) {
        ReadError::NeedsYes { text, .. } => assert!(!text.contains("mds secret"), "{text}"),
        other => panic!("before the yes: {other:?}"),
    }

    let needs_secret = |why_first: &str| {
        looked(&running);
        let error = fails(&live, "keyed.md", &[]);
        assert_eq!(error.code(), "mds::needs_yes");
        let why = format!("{why_first} {RUN}");
        match error {
            ReadError::NeedsSecret {
                why: Some(found),
                text,
                ..
            } => {
                assert_eq!(found, why);
                assert!(text.contains(&why), "{text}");
                assert!(text.contains("Do not set it for them."), "{text}");
            }
            other => panic!("after the yes: {other:?}"),
        }
    };
    allow(&live, "keyed");
    needs_secret("The secret `KEY` is not set.");

    let secrets = SecretStore::beside(&live.folder);
    let other = mds_runtime::secrets::https_origin("https://other.example").unwrap();
    let value = SecretValue::new("invented".to_owned()).unwrap();
    secrets.set_secret("KEY", &other, value, None).unwrap();
    needs_secret(
        "The secret `KEY` is set for https://other.example, and the page sends it to \
         https://127.0.0.1:2.",
    );
}

#[test]
fn a_template_path_and_a_page_path_give_the_page_also_with_no_page_file() {
    let (live, _running) = running(&[("ops/deploy", "deploy now\n"), ("two", TWO)]);
    live.holds("ops/deploy.md", "deploy now");
    let file = live.read("ops/deploy.md").unwrap();

    let by_template = text(&live, "_templates/ops/deploy.mds", &[]);
    let by_page = text(&live, "ops/deploy.md", &[]);
    fs::remove_file(live.path("ops/deploy.md")).unwrap();
    let with_no_file = text(&live, "ops/deploy.md", &[]);

    for reading in [&by_template, &by_page, &with_no_file] {
        assert_eq!(reading.text, file);
        assert_eq!(reading.state, Freshness::Now);
        assert_eq!(reading.version.len(), 64);
    }
    assert!(!format!("{by_page:?}").contains("deploy now"));
    let answers = [("service", "search"), ("env", "test")];
    let asked = text(&live, "_templates/two.mds", &answers);
    assert!(asked.text.contains("search in test."), "{}", asked.text);
}

#[test]
fn a_folder_that_a_program_holds_comes_before_a_nearer_record() {
    let (live, _running) = running(&[("sub/deploy", "deploy now\n")]);
    live.holds("sub/deploy.md", "deploy now");
    // An earlier run had a live folder at `sub`, and no program holds it now.
    live.world.state().live(&live.path("sub")).unwrap();

    let reading = text(&live, "sub/deploy.md", &[]);

    assert!(reading.text.contains("deploy now"), "{}", reading.text);
}

#[cfg(unix)]
#[test]
fn a_link_to_the_folder_is_the_folder() {
    let (live, _running) = running(&[("deploy", "deploy now\n")]);
    live.holds("deploy.md", "deploy now");
    let link = live.world.temp.path().join("link");
    std::os::unix::fs::symlink(live.folder.path(), &link).unwrap();

    let path = link.join("deploy.md");
    let reading = read_with(&live.world, &live.clock, &path, &[], FIRST_READ).unwrap();

    assert!(reading.text.contains("deploy now"));
}

#[test]
fn a_path_outside_and_a_path_with_no_page_are_their_own_errors() {
    let (live, _running) = running(&[("deploy", "deploy now\n")]);
    let outside = live.world.path("elsewhere").join("deploy.md");

    let error = read_with(&live.world, &live.clock, &outside, &[], FIRST_READ).unwrap_err();

    assert!(matches!(error, ReadError::NotInLiveFolder), "{error:?}");
    for file in [
        "none.md",
        "deploy.txt",
        "deploy",
        "_templates/deploy.md",
        "deploy.mds",
    ] {
        let error = fails(&live, file, &[]);
        assert!(matches!(error, ReadError::NoSuchPage), "{file}: {error:?}");
    }
}

#[test]
fn each_state_of_a_page_without_an_answer_is_its_own_error_with_its_text() {
    let server = Server::replying(reply("500 Internal Server Error", &[], ""));
    let data = |path: &str| {
        format!(
            "---\ndata:\n  u: {{url: '{}'}}\n---\n{{{{u.id}}}}\n",
            server.url(path)
        )
    };
    let (live, running) = running(&[
        ("broken", "@if nothing:\nx\n"),
        ("unanswered", &data("/a")),
        ("unasked", &data("/b")),
        ("two", TWO),
    ]);
    allow(&live, "unanswered");
    looked(&running);
    holds(&live, &running, "unanswered.md", "No answer now");

    match fails(&live, "unasked.md", &[]) {
        ReadError::NeedsYes { text, .. } => assert!(text.contains("yes"), "{text}"),
        other => panic!("{other:?}"),
    }
    match fails(&live, "unanswered.md", &[]) {
        ReadError::NoAnswer {
            text: Some(text), ..
        } => {
            assert!(text.contains("No answer now"), "{text}")
        }
        other => panic!("{other:?}"),
    }
    match fails(&live, "broken.md", &[]) {
        ReadError::Template {
            why: Some(why),
            text,
            ..
        } => {
            assert!(text.contains("has an error"), "{text}");
            assert!(!why.is_empty() && !why.contains('\n'), "{why:?}");
        }
        other => panic!("{other:?}"),
    }
    match fails(&live, "two.md", &[]) {
        ReadError::NeedsValue {
            questions, text, ..
        } => {
            assert_eq!(names(&questions), ["service", "env"]);
            assert!(!text.is_empty());
        }
        other => panic!("{other:?}"),
    }
    let wrong = fails(
        &live,
        "two.md",
        &[("service", "zq-marker"), ("env", "prod")],
    );
    let shown = format!("{wrong} {wrong:?}");
    assert!(
        shown.contains("the answer to `service` is wrong") && shown.contains("service, env"),
        "{shown}"
    );
    assert!(!shown.contains("zq-marker"), "{shown}");
    assert!(!wrong.text().unwrap().contains("zq-marker"));
}

#[test]
fn a_name_that_left_its_list_needs_a_value() {
    let (live, running) = running(&[("deploy", ONE)]);
    live.holds("deploy/service-search.md", "search now.");

    live.template("deploy", &ONE.replace(", search", ""));
    looked(&running);
    holds(&live, &running, "deploy/service-search.md", "no longer");

    match fails(&live, "deploy/service-search.md", &[]) {
        ReadError::NeedsValue {
            title,
            questions,
            list,
            ..
        } => {
            assert_eq!(names(&questions), ["service"]);
            assert_eq!(list.as_deref(), Some("deploy"));
            // The reader sees what the list page asks.
            assert_eq!(title, "Deploy");
            assert_eq!(questions[0].choices, ["billing"]);
            assert_eq!(questions[0].uses[0].text, "{{ask.service}} now.");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_end_that_is_over_by_the_clock_of_the_reader_is_no_answer() {
    let server = Server::start();
    let page = format!(
        "---\ndata:\n  u: {{url: '{}'}}\n---\n@if u.id == \"1\":\nvalue {{{{u.id}}}}\n@end\n",
        server.url("/a")
    );
    let (live, running) = running(&[("deploy", &page)]);
    allow(&live, "deploy");
    looked(&running);
    holds(&live, &running, "deploy.md", "value 1");
    let reading = text(&live, "deploy.md", &[]);
    assert!(reading.end.is_some(), "{}", reading.text);
    let late = Hands::new();
    late.set_wall(live.clock.wall() + Duration::from_secs(24 * 60 * 60));

    let path = live.path("deploy.md");
    let error = read_with(&live.world, &late, &path, &[], FIRST_READ).unwrap_err();

    assert!(
        matches!(error, ReadError::NoAnswer { text: None, .. }),
        "{error:?}"
    );
    // A clock before the end reads it.
    let early = Hands::new();
    early.set_wall(SystemTime::UNIX_EPOCH);
    assert!(read_with(&live.world, &early, &path, &[], FIRST_READ).is_ok());
}

#[test]
fn the_first_text_of_an_answer_is_waited_for() {
    let (live, running) = running(&[("deploy", FREE)]);
    let held = live.checks.hold("deploy");

    let reading = thread::scope(|scope| {
        let reads = scope.spawn(|| text(&live, "deploy.md", &[("who", "reader")]));
        held.entered();
        until("no reader waits", || {
            (running.address_load().waiting == 1).then_some(())
        });
        held.open();
        reads.join().unwrap()
    });

    assert!(reading.text.contains("Hello reader."), "{}", reading.text);
}

#[test]
fn a_page_that_was_never_written_is_waited_for_and_no_longer_than_its_time() {
    let live = Folder::new();
    live.template("plain", "plain text\n");
    let held = live.checks.hold("plain");
    let running = live.start_with(still(&live));
    held.entered();
    let path = live.path("plain.md");
    let brief = Duration::from_millis(200);

    let late = read_with(&live.world, &live.clock, &path, &[], brief).unwrap_err();

    assert!(
        matches!(late, ReadError::NoAnswer { text: None, .. }),
        "{late:?}"
    );
    until("a reader still waits", || {
        (running.address_load().waiting == 0).then_some(())
    });
    let reading = thread::scope(|scope| {
        let reads = scope.spawn(|| text(&live, "plain.md", &[]));
        until("no reader waits", || {
            (running.address_load().waiting == 1).then_some(())
        });
        held.open();
        reads.join().unwrap()
    });
    assert!(reading.text.contains("plain text"), "{}", reading.text);
}

#[test]
fn answers_that_can_not_be_sent_and_too_many_readers_are_their_own_errors() {
    let (live, running) = running(&[("deploy", FREE)]);
    let long = "é".repeat(200);
    let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let large: Vec<(&str, &str)> = names.iter().map(|name| (*name, long.as_str())).collect();

    let error = fails(&live, "deploy.md", &large);
    assert!(matches!(error, ReadError::AnswersTooLarge), "{error:?}");
    let error = fails(&live, "deploy.md", &[("who", "a"), ("who", "b")]);
    assert!(matches!(error, ReadError::BadAnswers), "{error:?}");
    drop(running);
    let mut setup = still(&live);
    setup.address.waiters = 0;
    let running = live.start_with(setup);
    looked(&running);
    let error = fails(&live, "deploy.md", &[("who", "a")]);
    assert!(matches!(error, ReadError::TooManyReaders), "{error:?}");
}

#[test]
fn a_stop_while_a_reader_waits_is_no_program() {
    let (live, running) = running(&[("deploy", FREE)]);
    let held = live.checks.hold("deploy");

    let error = thread::scope(|scope| {
        let reads = scope.spawn(|| fails(&live, "deploy.md", &[("who", "a")]));
        held.entered();
        running.stop();
        let error = reads.join().unwrap();
        held.open();
        error
    });

    assert!(
        matches!(error, ReadError::NoProgram { text: Some(_), .. }),
        "{error:?}"
    );
}

// ── Nothing on disk, and no program ─────────────────────────────────────────

/// Each entry below `root`, with the bytes of each file, by its path.
fn entries_below(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut pending = vec![root.to_owned()];
    let mut entries = Vec::new();
    for _ in 0..256 {
        let Some(folder) = pending.pop() else { break };
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                entries.push((path.clone(), Vec::new()));
                pending.push(path);
            } else {
                let bytes = fs::read(&path).unwrap_or_default();
                entries.push((path, bytes));
            }
        }
    }
    assert!(pending.is_empty(), "the folder nests too deeply");
    entries.sort();
    entries
}

#[test]
fn with_no_program_read_starts_nothing_and_makes_nothing() {
    // No program ever ran: there is no state folder, and none is made.
    let world = World::new();
    let notes = world.path("notes");
    fs::create_dir_all(&notes).unwrap();
    let before = entries_below(world.temp.path());
    let clock = Hands::new();
    let path = notes.join("deploy.md");

    let error = read_with(&world, &clock, &path, &[], FIRST_READ).unwrap_err();

    assert!(matches!(error, ReadError::NotInLiveFolder), "{error:?}");
    assert_eq!(entries_below(world.temp.path()), before);

    // A program ran once: the folder is recorded, and nothing else is made.
    let folder = world.folder("notes");
    drop(folder.claim(Starter::Window).unwrap());
    let before = entries_below(world.temp.path());

    let error = read_with(&world, &clock, &path, &[("a", "b")], FIRST_READ).unwrap_err();

    assert!(
        matches!(error, ReadError::NoProgram { text: None, .. }),
        "{error:?}"
    );
    assert_eq!(entries_below(world.temp.path()), before);
    // The control: a new folder shows.
    fs::create_dir(world.temp.path().join("planted")).unwrap();
    assert_ne!(entries_below(world.temp.path()), before);
}

#[test]
fn a_program_with_no_address_does_not_answer() {
    let world = World::new();
    let folder = world.folder("notes");
    let _own = folder.claim(Starter::Window).unwrap();
    let path = world.path("notes").join("deploy.md");

    let error = read_with(&world, &Hands::new(), &path, &[], FIRST_READ).unwrap_err();

    assert!(matches!(error, ReadError::Silent { .. }), "{error:?}");
}

#[test]
fn the_first_text_has_30_seconds() {
    assert_eq!(FIRST_READ, Duration::from_secs(30));
    assert_eq!(ReadLimits::default().first_text, FIRST_READ);
}

#[test]
fn the_live_folder_that_holds_a_path_is_known_also_with_no_program() {
    let world = World::new();
    let notes = world.path("notes");
    world.folder("notes");
    let held =
        |path: &Path| holding_folder(variables(&world), path).map(|live| live.path().to_owned());

    let top = notes.canonicalize().unwrap();
    assert_eq!(held(&notes.join("ops/deploy.md")), Some(top.clone()));
    assert_eq!(held(&notes.join("_templates/ops/deploy.mds")), Some(top));
    assert_eq!(held(&world.path("elsewhere.md")), None);
}
