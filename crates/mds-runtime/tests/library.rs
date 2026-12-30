//! The public calls of the library: `read` and `Engine`, with a program that keeps the
//! folder and with none.
//!
//! Each test gives its own state folder, never that of the user. A test of "no request"
//! counts the requests of a server of its own.

// The error of a read is large by its fields; a test returns it as it is.
#![allow(clippy::result_large_err)]

mod support;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant, SystemTime};

use mds::{list_sends_virtual_fs, SecretValue};
use mds_runtime::client::AskLimits;
use mds_runtime::engine::{read_path_from, Probe};
use mds_runtime::folder::{Running, Setup};
use mds_runtime::read::{read_from, ReadLimits};
use mds_runtime::refresh::Clock;
use mds_runtime::secrets::SecretStore;
use mds_runtime::snapshot::Files;
use mds_runtime::state::{LiveFolder, Starter};
use mds_runtime::trust::{self, give, PersonAtTerminal};
use mds_runtime::{Engine, Freshness, Question, QuestionKind, ReadError, Reading};
use support::live::Hands;
use support::running::{until, Folder};
use support::site::LIMIT;
use support::{reply, Gate, Server, World};

const MINUTE: Duration = Duration::from_secs(60);

/// A server that answers each request with the number of the request as `id`.
fn counting() -> Server {
    let count = AtomicUsize::new(0);
    Server::scripted(move |_| {
        let id = count.fetch_add(1, Ordering::SeqCst) + 1;
        reply(
            "200 OK",
            &[("content-type", "application/json")],
            &format!(r#"{{"id":"{id}"}}"#),
        )
    })
}

/// A page that shows the `id` of `url`.
fn fetching(url: &str) -> String {
    format!("---\ndata:\n  u: {{url: '{url}', cache: 1m}}\n---\nid {{{{u.id}}}}\n")
}

/// A page whose question gives the address that it reads.
fn choosing(server: &Server) -> String {
    format!(
        "---\ndata:\n  v: {{url: '{}/{{{{ask.service}}}}'}}\nask:\n  service: [billing, search]\n\
         ---\n{{{{ask.service}}}} has {{{{v.id}}}}.\n",
        server.url("")
    )
}

const TWO: &str = "---\nask:\n  service: [billing, search]\n  env: [prod, test]\n---\n\
                   {{ask.service}} in {{ask.env}}.\n";

/// The variables of the test: its own base, and never that of the user.
fn variables(world: &World) -> impl FnMut(&str) -> Option<OsString> {
    let base: OsString = world.temp.path().join("base").into();
    move |name| matches!(name, "HOME" | "XDG_STATE_HOME" | "LOCALAPPDATA").then(|| base.clone())
}

#[track_caller]
fn engine_at(world: &World, clock: &Arc<Hands>, folder: &Path) -> Engine {
    let limits = ReadLimits::default();
    Engine::open_from(variables(world), clock.clone(), folder, limits).unwrap()
}

#[track_caller]
fn engine(live: &Folder) -> Engine {
    engine_at(&live.world, &live.clock, live.folder.path())
}

fn open_error(world: &World, folder: &Path) -> Option<ReadError> {
    let limits = ReadLimits::default();
    Engine::open_from(variables(world), Hands::new(), folder, limits).err()
}

#[track_caller]
fn reads(engine: &Engine, page: &str, answers: &[(&str, &str)]) -> Reading {
    match engine.read(page, answers) {
        Ok(reading) => reading,
        Err(error) => panic!("{page}: {error:?}: {:?}", error.text()),
    }
}

#[track_caller]
fn fails(engine: &Engine, page: &str, answers: &[(&str, &str)]) -> ReadError {
    match engine.read(page, answers) {
        Ok(reading) => panic!("{page}: {}", reading.text),
        Err(error) => error,
    }
}

/// The page that the program of the folder gives.
#[track_caller]
fn from_program(live: &Folder, file: &str, answers: &[(&str, &str)]) -> Result<Reading, ReadError> {
    let limits = ReadLimits {
        first_text: LIMIT,
        ask: AskLimits::default(),
    };
    let path = live.path(file);
    read_from(
        variables(&live.world),
        &*live.clock,
        &path,
        answers,
        &limits,
    )
}

/// Give the yes for what the page `name` of `folder` sends.
fn allow_in(folder: &LiveFolder, clock: &Arc<Hands>, name: &str) {
    let files = Files::new(folder.path(), clock.clone());
    let entry = folder.path().join(format!("_templates/{name}.mds"));
    let seen = list_sends_virtual_fs(files.page(&entry).unwrap(), entry.to_str().unwrap(), None);
    let person = PersonAtTerminal::stated_by_the_caller();
    give(folder, person, &seen.unwrap()).unwrap();
}

fn allow(live: &Folder, name: &str) {
    allow_in(&live.folder, &live.clock, name);
}

fn still(live: &Folder) -> Setup {
    let mut setup = live.setup();
    setup.watchers = None;
    setup.look_every = Duration::from_secs(3600);
    setup
}

#[track_caller]
fn running(live: &Folder) -> Running {
    let running = live.start_with(still(live));
    assert!(running.look_now(LIMIT), "the look did not end");
    assert!(running.settle(LIMIT), "the publisher did not end");
    running
}

/// A live folder with `templates`, and no program.
fn folder(templates: &[(&str, &str)]) -> Folder {
    let live = Folder::new();
    for (name, text) in templates {
        live.template(name, text);
    }
    live
}

/// Each file and folder below `roots`, with its time and its bytes.
fn all_below(roots: &[PathBuf]) -> BTreeMap<PathBuf, (SystemTime, Vec<u8>)> {
    let mut found = BTreeMap::new();
    let mut pending = roots.to_vec();
    for _ in 0..4096 {
        let Some(path) = pending.pop() else { break };
        let meta = fs::symlink_metadata(&path).unwrap();
        let bytes = if meta.is_dir() {
            let entries = fs::read_dir(&path).unwrap();
            pending.extend(entries.map(|entry| entry.unwrap().path()));
            Vec::new()
        } else {
            fs::read(&path).unwrap()
        };
        found.insert(path, (meta.modified().unwrap(), bytes));
    }
    assert!(pending.is_empty(), "too many files");
    found
}

/// Wait, at most [`LIMIT`], until a read of `page` gives what `good` takes.
#[track_caller]
fn comes<T>(
    engine: &Engine,
    page: &str,
    good: impl Fn(Result<Reading, ReadError>) -> Option<T>,
) -> T {
    until(&format!("{page} did not come"), || {
        good(engine.read(page, &[]))
    })
}

// ── With a program ──────────────────────────────────────────────────────────

#[test]
fn a_program_that_keeps_the_folder_gives_its_own_page() {
    let server = counting();
    let live = folder(&[("deploy", &fetching(&server.url("/d")))]);
    allow(&live, "deploy");
    let _running = running(&live);
    live.holds("deploy.md", "id 1");
    let library = engine(&live);

    let got = reads(&library, "deploy.md", &[]);

    assert_eq!(got, from_program(&live, "deploy.md", &[]).unwrap());
    assert!(got.text.contains("id 1"), "{}", got.text);
    assert_eq!(reads(&library, "deploy", &[]), got, "a name with no `.md`");
    let (path, limits) = (live.path("deploy.md"), ReadLimits::default());
    let var = variables(&live.world);
    let once = read_path_from(var, live.clock.clone(), &path, &[], limits).unwrap();
    assert_eq!(once, got, "one read takes the page of the program too");
    assert_eq!(server.count(), 1, "the engine sent a request of its own");
}

#[test]
fn a_program_of_another_version_is_silent_and_both_versions_are_named() {
    let live = folder(&[]);
    let own = live.folder.claim(Starter::Window).unwrap();
    drop(mds_runtime::address::Address::open(&live.folder, &own).unwrap());
    let other = Server::replying(reply(
        "200 OK",
        &[("content-type", "application/json")],
        r#"{"program":"9.0.0","new":1}"#,
    ));
    let file = live
        .world
        .state_files()
        .into_iter()
        .find(|file| file.ends_with("address.json"))
        .unwrap();
    let mut kept: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    kept["port"] = other.port.into();
    fs::write(&file, serde_json::to_vec(&kept).unwrap()).unwrap();
    let library = engine(&live);

    let error = fails(&library, "deploy", &[]);

    assert!(matches!(error, ReadError::Silent { .. }), "{error:?}");
    let text = error.to_string();
    assert!(text.contains("9.0.0"), "{text}");
    assert!(text.contains(mds_runtime::client::PROGRAM), "{text}");
}

// ── With no program ─────────────────────────────────────────────────────────

#[test]
fn with_no_program_the_engine_makes_only_the_page_that_is_asked_for() {
    let server = counting();
    let live = folder(&[
        ("deploy", &fetching(&server.url("/d"))),
        ("other", &fetching(&server.url("/o"))),
    ]);
    allow(&live, "deploy");
    allow(&live, "other");
    let library = engine(&live);

    let got = reads(&library, "deploy.md", &[]);

    assert!(got.text.contains("id 1"), "{}", got.text);
    assert_eq!(got.state, Freshness::Now);
    assert_eq!(got.version.len(), 64);
    assert_eq!(server.count(), 1, "{:?}", server.heads());
    assert!(
        server.heads()[0].starts_with("get /d "),
        "{:?}",
        server.heads()
    );
    let none = fails(&library, "absent", &[]);
    assert!(matches!(none, ReadError::NoSuchPage), "{none:?}");
}

#[test]
fn an_answer_sends_only_the_requests_of_that_answer() {
    let server = counting();
    let live = folder(&[("deploy", &choosing(&server))]);
    allow(&live, "deploy");
    let library = engine(&live);

    let got = reads(&library, "deploy", &[("service", "search")]);

    assert!(got.text.contains("search has 1."), "{}", got.text);
    let heads = server.heads();
    assert_eq!(heads.len(), 1, "{heads:?}");
    assert!(heads[0].starts_with("get /search "), "{heads:?}");

    // The file of one answer of the list is that answer.
    let by_name = reads(&library, "deploy/service-search.md", &[]);
    assert_eq!(by_name, got);
    assert_eq!(server.count(), 1);

    // The page of the list asks for an answer, and reads no address.
    match fails(&library, "deploy", &[]) {
        ReadError::NeedsValue { questions, .. } => assert_eq!(questions[0].name, "service"),
        other => panic!("{other:?}"),
    }
    assert_eq!(server.count(), 1);
    let wrong = fails(&library, "deploy", &[("service", "mail")]);
    assert!(matches!(wrong, ReadError::NeedsValue { .. }), "{wrong:?}");
    let twice = fails(&library, "deploy", &[("service", "a"), ("service", "b")]);
    assert!(matches!(twice, ReadError::BadAnswers), "{twice:?}");
}

#[test]
fn the_engine_and_the_program_give_the_same_text_for_a_page() {
    let server = Server::replying(reply(
        "200 OK",
        &[("content-type", "application/json")],
        r#"{"id":"7"}"#,
    ));
    let live = folder(&[
        ("deploy", &fetching(&server.url("/d"))),
        ("ops/plain", "# Plain\n\ntext\n"),
        ("two", TWO),
        ("choice", &choosing(&server)),
        ("broken", "@if nothing:\n"),
    ]);
    allow(&live, "deploy");
    allow(&live, "choice");
    let asked: [(&str, &[(&str, &str)]); 5] = [
        ("deploy.md", &[]),
        ("ops/plain.md", &[]),
        ("two.md", &[("service", "search"), ("env", "test")]),
        ("choice.md", &[("service", "billing")]),
        ("broken.md", &[]),
    ];
    let library = engine(&live);
    let text = |got: Result<Reading, ReadError>| match got {
        Ok(reading) => (reading.text, Some(reading.version), reading.end),
        Err(error) => (
            error.text().unwrap_or_default().to_owned(),
            error.version().map(str::to_owned),
            None,
        ),
    };
    let own: Vec<_> = asked
        .iter()
        .map(|(file, answers)| text(library.read(file, answers)))
        .collect();
    drop(library);

    let _running = running(&live);
    live.holds("choice/service-billing.md", "billing has 7.");
    for ((file, answers), own) in asked.iter().zip(own) {
        let kept = text(from_program(&live, file, answers));
        assert!(own.0.contains("<!-- live page"), "{file}: {}", own.0);
        assert_eq!(own, kept, "{file}");
    }
}

#[test]
fn open_read_wait_and_close_write_nothing_on_disk() {
    let server = counting();
    let live = folder(&[
        ("deploy", &fetching(&server.url("/d"))),
        ("unasked", &fetching(&server.url("/u"))),
        ("choice", &choosing(&server)),
        ("broken", "@if nothing:\n"),
    ]);
    allow(&live, "deploy");
    allow(&live, "choice");
    let roots = [
        live.folder.path().to_owned(),
        live.world.temp.path().join("base"),
    ];
    let before = all_below(&roots);

    let library = engine(&live);
    let got = reads(&library, "deploy", &[]);
    reads(&library, "choice", &[("service", "search")]);
    fails(&library, "unasked", &[]);
    fails(&library, "broken", &[]);
    let same = library.wait(
        "deploy",
        &[],
        Some(&got.version),
        Duration::from_millis(2500),
    );
    assert!(matches!(same, Ok(None)), "{same:?}");
    library.close();

    assert_eq!(server.count(), 2, "the values were read");
    assert_eq!(all_below(&roots), before);

    // The control: a program writes.
    drop(running(&live));
    assert_ne!(all_below(&roots), before);
}

// ── The yes ─────────────────────────────────────────────────────────────────

#[test]
fn a_page_with_no_yes_sends_nothing_and_a_yes_counts_while_the_engine_is_open() {
    let server = counting();
    // A folder that no `mds` command saw: it has no record and no yes.
    let world = World::new();
    let notes = world.path("notes");
    let template = notes.join("_templates/deploy.mds");
    fs::create_dir_all(template.parent().unwrap()).unwrap();
    fs::write(&template, fetching(&server.url("/d"))).unwrap();
    let clock = Hands::new();
    let library = engine_at(&world, &clock, &notes);

    let waits = fails(&library, "deploy", &[]);

    assert!(matches!(waits, ReadError::NeedsYes { .. }), "{waits:?}");
    assert_eq!(server.count(), 0);
    let seen = waits.version().unwrap().to_owned();
    let same = library.wait("deploy", &[], Some(&seen), Duration::from_millis(300));
    assert!(matches!(same, Ok(None)), "{same:?}");

    let recorded = world.state().live(&notes).unwrap();
    allow_in(&recorded, &clock, "deploy");
    let got = library
        .wait("deploy", &[], Some(&seen), Duration::from_secs(8))
        .unwrap()
        .expect("the yes did not count");
    assert!(got.text.contains("id 1"), "{}", got.text);

    // The yes goes while a reader waits.
    let began = Instant::now();
    let after = thread::scope(|scope| {
        let waiting = scope.spawn(|| library.wait("deploy", &[], Some(&got.version), MINUTE));
        thread::sleep(Duration::from_millis(300));
        trust::remove(&recorded).unwrap();
        waiting.join().unwrap()
    });
    assert!(
        matches!(after, Err(ReadError::NeedsYes { .. })),
        "{after:?}"
    );
    assert!(
        began.elapsed() < Duration::from_secs(8),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(server.count(), 1);
}

/// A yes is of one folder. A folder that is made again at the same path has none, also
/// for an engine that was open all the time.
#[test]
fn a_folder_that_is_made_again_while_an_engine_is_open_has_no_yes() {
    let server = counting();
    let template = fetching(&server.url("/d"));
    let live = folder(&[("deploy", &template)]);
    allow(&live, "deploy");
    let library = engine(&live);
    let first = reads(&library, "deploy", &[]);
    assert!(first.text.contains("id 1"), "{}", first.text);

    fs::remove_dir_all(live.folder.path()).unwrap();
    live.template("deploy", &template);

    let waits = fails(&library, "deploy", &[]);

    assert!(matches!(waits, ReadError::NeedsYes { .. }), "{waits:?}");
    let kept = waits.text().unwrap_or_default();
    assert!(!kept.contains("id 1"), "{kept}");
    // The value of the old yes is due again, and the thread of the engine has turns.
    live.clock.pass(120);
    thread::sleep(Duration::from_secs(3));
    let still = fails(&library, "deploy", &[]);
    assert!(matches!(still, ReadError::NeedsYes { .. }), "{still:?}");
    assert_eq!(server.count(), 1);
}

#[test]
fn a_program_that_starts_inside_or_around_the_folder_ends_the_pages_of_an_engine() {
    for (other, which) in [
        ("outer/notes/inner", "a folder inside this folder is in use"),
        ("outer", "a folder around this folder is in use"),
    ] {
        let server = counting();
        let live = Folder::at(World::new(), "outer/notes");
        live.template("deploy", &fetching(&server.url("/d")));
        allow(&live, "deploy");
        let library = engine(&live);
        let first = reads(&library, "deploy", &[]);
        assert!(first.text.contains("id 1"), "{}", first.text);

        let program = live.world.folder(other);
        let held = program.claim(Starter::Window).unwrap();
        let refused = fails(&library, "deploy", &[]);

        assert!(
            matches!(&refused, ReadError::State(why) if why.starts_with(which)),
            "{refused:?}"
        );
        // The value is due again, and the thread of the engine has turns.
        live.clock.pass(120);
        thread::sleep(Duration::from_secs(3));
        assert_eq!(server.count(), 1, "{other}");
        drop(held);
    }
}

// ── Which folder ────────────────────────────────────────────────────────────

#[test]
fn a_folder_of_templates_works_and_each_other_folder_is_refused() {
    let world = World::new();
    let notes = world.path("outer/notes");
    fs::create_dir_all(notes.join("_templates")).unwrap();
    fs::write(notes.join("_templates/plain.mds"), "plain\n").unwrap();
    let clock = Hands::new();

    let got = reads(&engine_at(&world, &clock, &notes), "plain", &[]);
    assert!(got.text.contains("plain"), "{}", got.text);
    let bare = world.path("bare");
    let none = open_error(&world, &bare);
    assert!(matches!(none, Some(ReadError::NotInLiveFolder)), "{none:?}");
    let absent = open_error(&world, &world.temp.path().join("absent"));
    assert!(
        matches!(absent, Some(ReadError::NotInLiveFolder)),
        "{absent:?}"
    );

    // A folder that holds the state folder could show its records in a page.
    fs::create_dir_all(world.temp.path().join("_templates")).unwrap();
    let over_state = open_error(&world, world.temp.path());
    assert!(
        matches!(over_state, Some(ReadError::State(_))),
        "{over_state:?}"
    );

    let around = world.path("outer");
    fs::create_dir_all(around.join("_templates")).unwrap();
    let inner = world.path("outer/notes/sub");
    fs::create_dir_all(inner.join("_templates")).unwrap();
    let opened_before = engine_at(&world, &clock, &notes);
    let kept = world.state().live(&notes).unwrap();
    let _lock = kept.claim(Starter::Window).unwrap();
    for folder in [&around, &inner] {
        let refused = open_error(&world, folder);
        let Some(ReadError::State(why)) = refused else {
            panic!("{}: {refused:?}", folder.display());
        };
        assert!(why.contains("folder"), "{why}");
    }
    drop(opened_before);
}

#[test]
fn read_takes_a_template_or_a_page_file_also_in_a_folder_with_no_record() {
    let world = World::new();
    let notes = world.path("notes");
    fs::create_dir_all(notes.join("_templates/ops")).unwrap();
    fs::write(notes.join("_templates/ops/deploy.mds"), "deploy now\n").unwrap();
    let read = |path: PathBuf| {
        let limits = ReadLimits::default();
        read_path_from(variables(&world), Hands::new(), &path, &[], limits)
    };

    let by_template = read(notes.join("_templates/ops/deploy.mds")).unwrap();
    let by_page = read(notes.join("ops/deploy.md")).unwrap();

    assert!(
        by_template.text.contains("deploy now"),
        "{}",
        by_template.text
    );
    assert_eq!(by_page, by_template);
    assert!(!notes.join("ops").exists(), "a page file was written");
    let outside = read(world.path("bare").join("a.md"));
    assert!(
        matches!(outside, Err(ReadError::NotInLiveFolder)),
        "{outside:?}"
    );
}

// ── Changes ─────────────────────────────────────────────────────────────────

#[test]
fn a_changed_template_or_data_file_counts_at_the_next_look() {
    let live = folder(&[("plain", "---\ndata:\n  d: ../d.json\n---\nfirst {{d.n}}\n")]);
    live.put("d.json", r#"{"n":"one"}"#);
    let library = engine(&live);
    let first = reads(&library, "plain", &[]);
    assert!(first.text.contains("first one"), "{}", first.text);

    let next = |seen: &str| {
        let got = library.wait("plain", &[], Some(seen), Duration::from_secs(10));
        got.unwrap().expect("no new version")
    };
    live.put("d.json", r#"{"n":"two"}"#);
    let second = next(&first.version);
    assert!(second.text.contains("first two"), "{}", second.text);

    live.template("plain", "---\ndata:\n  d: ../d.json\n---\nsecond {{d.n}}\n");
    let third = next(&second.version);
    assert!(third.text.contains("second two"), "{}", third.text);

    live.template("later", "a later page\n");
    let later = comes(&library, "later", |got| got.ok());
    assert!(later.text.contains("a later page"), "{}", later.text);
    fs::remove_file(live.path("_templates/later.mds")).unwrap();
    comes(&library, "later", |got| {
        matches!(got, Err(ReadError::NoSuchPage)).then_some(())
    });
}

#[test]
fn a_program_that_starts_takes_over_and_the_engine_takes_over_again() {
    let server = counting();
    let live = folder(&[("deploy", &fetching(&server.url("/d")))]);
    allow(&live, "deploy");
    // A clock of its own: only the engine sees the time pass.
    let clock = Hands::new();
    let library = engine_at(&live.world, &clock, live.folder.path());
    let first = reads(&library, "deploy", &[]);
    assert!(first.text.contains("id 1"), "{}", first.text);
    // The control: alone, the engine reads the address again.
    clock.pass(120);
    server.wait_for(2);
    let alone = comes(&library, "deploy", |got| {
        got.ok().filter(|got| got.text.contains("id 2"))
    });

    let (waited, began, program) = thread::scope(|scope| {
        let waiting = scope.spawn(|| library.wait("deploy", &[], Some(&alone.version), MINUTE));
        thread::sleep(Duration::from_millis(300));
        let began = Instant::now();
        let program = running(&live);
        (waiting.join().unwrap(), began, program)
    });

    let waited = waited.unwrap().expect("no new version");
    assert!(waited.text.contains("id 3"), "{}", waited.text);
    assert!(
        began.elapsed() < Duration::from_secs(4),
        "{:?}",
        began.elapsed()
    );
    assert_eq!(reads(&library, "deploy", &[]), waited);
    let sent = server.count();
    assert_eq!(sent, 3);
    clock.pass(600);
    // Time for a turn of the engine, if it still had pages.
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(server.count(), sent, "the engine sent a request");

    program.stop();
    drop(program);
    let own = comes(&library, "deploy", |got| {
        got.ok().filter(|got| got.text.contains("id 4"))
    });
    assert_ne!(own.version, waited.version);
}

#[test]
fn a_wait_ends_at_its_limit_and_a_slice_is_at_most_one_second() {
    let live = folder(&[("plain", "plain\n")]);
    let library = engine(&live);
    let got = library.wait("plain", &[], None, MINUTE).unwrap().unwrap();
    assert!(got.text.contains("plain"), "{}", got.text);

    let began = Instant::now();
    let same = library.wait(
        "plain",
        &[],
        Some(&got.version),
        Duration::from_millis(1200),
    );
    assert!(matches!(same, Ok(None)), "{same:?}");
    let took = began.elapsed();
    assert!(took >= Duration::from_millis(1200), "{took:?}");
    assert!(took < Duration::from_secs(4), "{took:?}");

    let began = Instant::now();
    let same = library.wait_slice("plain", &[], Some(&got.version), MINUTE);
    assert!(matches!(same, Ok(None)), "{same:?}");
    assert!(
        began.elapsed() < Duration::from_secs(3),
        "{:?}",
        began.elapsed()
    );
}

#[test]
fn some_threads_read_and_wait_at_one_time() {
    fn shared<T: Send + Sync>() {}
    shared::<Engine>();
    let live = folder(&[("a", "page a\n"), ("b", "page b\n"), ("two", TWO)]);
    let library = engine(&live);

    thread::scope(|scope| {
        for (page, part) in [("a", "page a"), ("b", "page b"), ("a", "page a")] {
            let library = &library;
            scope.spawn(move || {
                let got = reads(library, page, &[]);
                assert!(got.text.contains(part), "{}", got.text);
                let same = library.wait(page, &[], Some(&got.version), Duration::from_millis(500));
                assert!(matches!(same, Ok(None)), "{same:?}");
            });
        }
        scope.spawn(|| {
            let got = reads(&library, "two", &[("service", "search"), ("env", "prod")]);
            assert!(got.text.contains("search in prod."), "{}", got.text);
        });
    });
}

// ── A compile that panics, a close and a fork ───────────────────────────────

#[test]
fn a_compile_that_panics_is_an_error_of_its_page_only() {
    let live = folder(&[("bad", "bad\n"), ("good", "good\n")]);
    let probe: Probe = Arc::new(|page| assert_ne!(page, "bad", "a planted panic"));
    let library = Engine::open_probed(
        variables(&live.world),
        live.clock.clone(),
        live.folder.path(),
        ReadLimits::default(),
        probe,
    )
    .unwrap();

    let bad = fails(&library, "bad", &[]);

    let ReadError::Template { why: Some(why), .. } = &bad else {
        panic!("{bad:?}");
    };
    assert!(why.contains("internal error"), "{why}");
    assert!(reads(&library, "good", &[]).text.contains("good"));
}

/// A server that holds each request until the gate opens.
fn hanging() -> (Server, Gate) {
    let gate = Gate::default();
    let held = gate.clone();
    let server = Server::scripted(move |_| {
        held.pass();
        reply("200 OK", &[], "{}")
    });
    (server, gate)
}

/// A close with a request that hangs and a wait that goes on: the wait ends with an error,
/// and no thread of the engine holds its clock or its probe after the close.
fn close_with(end: impl FnOnce(Engine)) {
    let (server, gate) = hanging();
    let live = folder(&[("plain", "plain\n"), ("slow", &fetching(&server.url("/s")))]);
    allow(&live, "slow");
    let clock = Hands::new();
    let probe: Probe = Arc::new(|_| {});
    let library = Arc::new(
        Engine::open_probed(
            variables(&live.world),
            clock.clone(),
            live.folder.path(),
            ReadLimits::default(),
            probe.clone(),
        )
        .unwrap(),
    );
    let got = reads(&library, "plain", &[]);
    let (slow, plain) = (Arc::clone(&library), Arc::clone(&library));
    let slow = thread::spawn(move || slow.read("slow", &[]));
    let waiting = thread::spawn(move || plain.wait("plain", &[], Some(&got.version), MINUTE));
    server.wait_for(1);

    library.shut();

    let slow = slow.join().unwrap();
    assert!(matches!(slow, Err(ReadError::Closed)), "{slow:?}");
    let waiting = waiting.join().unwrap();
    assert!(matches!(waiting, Err(ReadError::Closed)), "{waiting:?}");
    let after = library.read("plain", &[]);
    assert!(matches!(after, Err(ReadError::Closed)), "{after:?}");
    end(Arc::into_inner(library).expect("a thread holds the engine"));
    assert_eq!(Arc::strong_count(&clock), 1, "a thread still runs");
    assert_eq!(Arc::strong_count(&probe), 1, "a thread still runs");
    gate.open();
}

#[test]
fn a_close_ends_each_thread_of_the_engine() {
    close_with(Engine::close);
}

#[test]
fn a_drop_ends_each_thread_of_the_engine() {
    close_with(drop);
    // With no call of `shut` before it.
    let (server, gate) = hanging();
    let live = folder(&[("slow", &fetching(&server.url("/s")))]);
    allow(&live, "slow");
    let clock = Hands::new();
    let library = engine_at(&live.world, &clock, live.folder.path());
    let slow = library.wait_slice("slow", &[], None, Duration::from_millis(100));
    assert!(matches!(slow, Ok(None)), "{slow:?}");
    server.wait_for(1);

    drop(library);

    assert_eq!(Arc::strong_count(&clock), 1, "a thread still runs");
    gate.open();
}

/// The child of a fork has none of the threads of the engine: each call there gives an
/// error at once, and a drop there waits for nothing.
#[cfg(unix)]
#[test]
fn a_fork_gets_a_typed_error_at_once() {
    let live = folder(&[("plain", "plain\n")]);
    let library = engine(&live);
    reads(&library, "plain", &[]);

    // SAFETY: the child makes only calls that take no lock, and ends with `_exit`.
    let child = unsafe { libc::fork() };
    assert!(child >= 0, "no fork");
    if child == 0 {
        let read = matches!(library.read("plain", &[]), Err(ReadError::Forked));
        let wait = matches!(
            library.wait("plain", &[], Some("x"), MINUTE),
            Err(ReadError::Forked)
        );
        library.shut();
        drop(library);
        // SAFETY: ends the child with no work of the parent's threads.
        unsafe { libc::_exit(if read && wait { 0 } else { 1 }) };
    }
    let end = Instant::now() + Duration::from_secs(10);
    let status = loop {
        let mut status = 0;
        // SAFETY: a look at the child that this test made.
        let found = unsafe { libc::waitpid(child, &mut status, libc::WNOHANG) };
        if found == child {
            break status;
        }
        if Instant::now() >= end {
            // SAFETY: the child that this test made, which it has not reaped.
            unsafe { libc::kill(child, libc::SIGKILL) };
            panic!("the child did not end");
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert!(libc::WIFEXITED(status), "{status}");
    assert_eq!(libc::WEXITSTATUS(status), 0, "the child got no typed error");
    assert!(
        reads(&library, "plain", &[]).text.contains("plain"),
        "the parent goes on"
    );
}

/// A source that holds each request until the gate opens, and then answers with `1`.
fn held_source() -> (Server, Gate) {
    let gate = Gate::default();
    let held = gate.clone();
    let server = Server::scripted(move |_| {
        held.pass();
        reply(
            "200 OK",
            &[("content-type", "application/json")],
            r#"{"id":"1"}"#,
        )
    });
    (server, gate)
}

#[test]
fn a_slice_ends_in_its_time_while_the_first_text_is_not_there() {
    for with_program in [false, true] {
        let (server, gate) = held_source();
        // Two questions, so the page of these answers is made on demand.
        let template = format!(
            "---\ndata:\n  v: {{url: '{}/{{{{ask.service}}}}/{{{{ask.env}}}}'}}\nask:\n  \
             service: [billing, search]\n  env: [prod, test]\n---\nid {{{{v.id}}}}\n",
            server.url("")
        );
        let live = folder(&[("deploy", &template)]);
        allow(&live, "deploy");
        let program = with_program.then(|| running(&live));
        let compiled = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&compiled);
        let probe: Probe = Arc::new(move |page| seen.lock().unwrap().push(page.to_owned()));
        let (var, limits) = (variables(&live.world), ReadLimits::default());
        let clock = live.clock.clone();
        let library = Engine::open_probed(var, clock, live.folder.path(), limits, probe).unwrap();
        // The compile of an answer has the name of its page.
        let of_page = || {
            let mine = compiled.lock().unwrap().len();
            (mine, live.checks.of("deploy"))
        };
        let before = of_page();
        let answers = [("service", "billing"), ("env", "prod")];
        let within = Duration::from_secs(2);

        for slice in [1000, 200, 1000, 200].map(Duration::from_millis) {
            let began = Instant::now();
            let got = library.wait_slice("deploy", &answers, None, slice);
            let took = began.elapsed();
            assert!(matches!(got, Ok(None)), "program: {with_program}: {got:?}");
            assert!(
                took < within,
                "program: {with_program}: {slice:?} took {took:?}"
            );
        }
        let began = Instant::now();
        let got = library.wait("deploy", &answers, None, Duration::from_millis(1200));
        let took = began.elapsed();
        assert!(matches!(got, Ok(None)), "program: {with_program}: {got:?}");
        assert!(
            took < within,
            "program: {with_program}: the wait took {took:?}"
        );

        // One answer on demand lived through all slices: one compile and one request.
        let after = of_page();
        assert_eq!(
            (after.0 - before.0, after.1 - before.1),
            if with_program { (0, 1) } else { (1, 0) },
            "program: {with_program}"
        );
        assert_eq!(server.count(), 1, "program: {with_program}");
        gate.open();
        let got = reads(&library, "deploy", &answers);
        assert!(got.text.contains("id 1"), "{}", got.text);
        assert_eq!(server.count(), 1, "program: {with_program}");
        drop(program);
    }
}

// ── What a question needs ───────────────────────────────────────────────────

/// A page with a value from outside and two questions.
fn ticket(url: &str) -> String {
    format!(
        "---\ndata:\n  t: {{url: '{url}', cache: 1m}}\nask:\n  team: {{from: t.teams}}\n  \
         who: text\n---\n# Ticket note\n\nTicket {{{{t.id}}}} for {{{{ask.who}}}}.\n\n\
         Review team: {{{{ ask.team }}}}\n"
    )
}

/// What a reader that must answer sees of a page: its title and its questions.
#[track_caller]
fn asked_of(got: Result<Reading, ReadError>) -> (String, Vec<Question>) {
    match got {
        Err(ReadError::NeedsValue {
            title, questions, ..
        }) => (title, questions),
        other => panic!("{other:?}"),
    }
}

/// Each use of `question` as its line and its text.
fn uses(question: &Question) -> Vec<(u32, &str)> {
    let uses = question.uses.iter();
    uses.map(|used| (used.line, used.text.as_str())).collect()
}

#[test]
fn a_page_that_needs_a_value_gives_its_title_and_the_uses_of_each_question() {
    let server = Server::replying(reply(
        "200 OK",
        &[("content-type", "application/json")],
        r#"{"id":"zq-outside-value","teams":["Support","Operations"]}"#,
    ));
    let live = folder(&[("note", &ticket(&server.url("/t")))]);
    allow(&live, "note");
    let answers = [("who", "zq-other-answer")];
    let library = engine(&live);

    let (title, questions) = asked_of(library.read("note", &answers));

    assert_eq!(title, "Ticket note");
    let [team, who] = questions.as_slice() else {
        panic!("{questions:?}");
    };
    assert_eq!(team.name, "team");
    assert_eq!(team.kind, QuestionKind::List);
    assert_eq!(team.choices, ["Support", "Operations"]);
    assert_eq!(uses(team), [(12, "Review team: {{ ask.team }}")]);
    assert_eq!(team.more_uses, 0);
    assert_eq!((who.kind, who.choices.len()), (QuestionKind::FreeText, 0));
    assert_eq!(uses(who), [(10, "Ticket {{t.id}} for {{ask.who}}.")]);
    // The compile had the value and the other answer, and the lines have neither.
    assert!(server.count() > 0, "no value was read");
    let texts = questions.iter().flat_map(|question| &question.uses);
    for text in texts.map(|used| &used.text).chain([&title]) {
        assert!(!text.contains("zq-"), "{text}");
    }

    // A program gives the same, and the engine then takes it from the program.
    let program = running(&live);
    let of_program = asked_of(from_program(&live, "note.md", &answers));
    assert_eq!(of_program, (title, questions));
    assert_eq!(asked_of(library.read("note", &answers)), of_program);

    // A change of the prose alone keeps the text of the page file, and counts still.
    let moved = ticket(&server.url("/t")).replace("Review team:", "Then ask");
    live.template("note", &moved);
    assert!(program.look_now(LIMIT), "the look did not end");
    assert!(program.settle(LIMIT), "the publisher did not end");
    for got in [
        from_program(&live, "note.md", &answers),
        library.read("note", &answers),
    ] {
        let (_, questions) = asked_of(got);
        assert_eq!(uses(&questions[0]), [(12, "Then ask {{ ask.team }}")]);
    }
}

#[test]
fn a_page_with_no_heading_has_its_name_as_the_title() {
    let live = folder(&[("ops/deploy", TWO)]);
    let library = engine(&live);

    let (title, questions) = asked_of(library.read("ops/deploy.md", &[]));

    assert_eq!(title, "ops/deploy");
    let line = (6, "{{ask.service}} in {{ask.env}}.");
    assert_eq!(uses(&questions[0]), [line]);
    assert_eq!(uses(&questions[1]), [line]);
}

#[test]
fn a_list_that_waits_for_another_answer_says_so_and_the_data_entry_is_named() {
    let server = counting();
    let template = format!(
        "---\ndata:\n  h: {{url: '{}/{{{{ask.region}}}}'}}\nask:\n  region: [eu, us]\n  \
         host: {{from: h.hosts}}\n---\n{{{{ask.host}}}}\n",
        server.url("")
    );
    let live = folder(&[("deploy", &template)]);
    allow(&live, "deploy");
    let library = engine(&live);

    let (_, questions) = asked_of(library.read("deploy", &[]));

    let [region, host] = questions.as_slice() else {
        panic!("{questions:?}");
    };
    assert_eq!(uses(region), [(3, "data entry `h`")]);
    assert_eq!(
        (host.kind, host.choices.len()),
        (QuestionKind::Pending, 0),
        "{host:?}"
    );
    assert_eq!(uses(host), [(8, "{{ask.host}}")]);
    assert_eq!(server.count(), 0, "a request with no answer");
}

// ── For a binding ───────────────────────────────────────────────────────────

#[test]
fn each_error_has_the_code_of_its_fault() {
    let (text, version) = (String::new(), String::new());
    let silent = |program: Option<&str>| ReadError::Silent {
        why: "no answer in time",
        program: program.map(str::to_owned),
    };
    let none = (None, None);
    let cases = [
        (
            ReadError::NoAnswer {
                text: none.0.clone(),
                version: none.1.clone(),
            },
            "mds::no_answer",
        ),
        (
            ReadError::NoProgram {
                text: none.0,
                version: none.1,
            },
            "mds::no_answer",
        ),
        (
            ReadError::NeedsYes {
                text: text.clone(),
                version: version.clone(),
            },
            "mds::needs_yes",
        ),
        (
            ReadError::NeedsStart {
                why: None,
                text: text.clone(),
                version: version.clone(),
            },
            "mds::needs_yes",
        ),
        (
            ReadError::NeedsValue {
                title: String::new(),
                questions: Vec::new(),
                why: None,
                list: None,
                text: text.clone(),
                version: version.clone(),
            },
            "mds::needs_value",
        ),
        (
            ReadError::Template {
                why: None,
                text,
                version,
            },
            "mds::live_template",
        ),
        (ReadError::NoSuchPage, "mds::no_such_page"),
        (ReadError::NotInLiveFolder, "mds::not_live_folder"),
        (silent(None), "mds::program_silent"),
        (
            silent(Some(mds_runtime::client::PROGRAM)),
            "mds::program_silent",
        ),
        (silent(Some("9.0.0")), "mds::program_version"),
        (ReadError::BadAnswers, "mds::invalid_options"),
        (ReadError::AnswersTooLarge, "mds::resource_limit"),
        (ReadError::TooManyReaders, "mds::too_many_readers"),
        (ReadError::State(String::new()), "mds::live_state"),
        (ReadError::Closed, "mds::engine_closed"),
        (ReadError::Forked, "mds::engine_forked"),
    ];
    for (error, code) in cases {
        assert_eq!(error.code(), code, "{error:?}");
    }
}

#[test]
fn a_slice_that_ends_early_with_nothing_rests_but_not_past_its_time() {
    let live = folder(&[("plain", "plain\n")]);
    // A program holds the folder and has no address yet, as one that starts or ends.
    let _held = live.folder.claim(Starter::Window).unwrap();
    let library = engine(&live);
    let second = Duration::from_secs(1);
    let began = Instant::now();
    let mut turns = 0;
    while began.elapsed() < second {
        let got = library.wait_slice("plain", &[], None, second);
        assert!(matches!(got, Ok(None)), "{got:?}");
        turns += 1;
    }
    assert!(turns <= 11, "{turns} turns in one second");

    // The rest is not longer than the slice: 10 rests of 100 ms each take 1 s.
    let library = engine(&live);
    let began = Instant::now();
    for _ in 0..10 {
        let got = library.wait_slice("plain", &[], None, Duration::from_millis(1));
        assert!(matches!(got, Ok(None)), "{got:?}");
    }
    let took = began.elapsed();
    assert!(took < Duration::from_millis(600), "{took:?}");
}

#[test]
fn the_opener_of_a_path_gives_the_engine_and_the_name_of_the_page() {
    let live = folder(&[("ops/deploy", "deploy\n"), ("note.md", "a note\n")]);
    for (file, part) in [
        ("_templates/ops/deploy.mds", "deploy"),
        ("ops/deploy.md", "deploy"),
        // A name that ends as a page file does is the name of its page still.
        ("_templates/note.md.mds", "a note"),
    ] {
        let (var, limits) = (variables(&live.world), ReadLimits::default());
        let opened = Engine::open_page_from(var, live.clock.clone(), live.path(file), limits);
        let (library, page) = opened.unwrap_or_else(|error| panic!("{file}: {error:?}"));
        let got = library.wait(&page, &[], None, MINUTE).unwrap().unwrap();
        assert!(got.text.contains(part), "{file}: {}", got.text);
        assert!(library.ready().is_ok());
    }
}

/// An engine that keeps its folder itself waits for the secret of a page, and sees it
/// with no new open. The sender of an engine does not know the certificate of the server
/// of this test, so no request with the value goes.
#[test]
fn an_engine_sees_a_secret_that_is_set_after_its_open() {
    let (server, _) = Server::secure(|_| reply("200 OK", &[], "{}"));
    let url = format!("https://127.0.0.1:{}", server.port);
    let live = folder(&[(
        "keyed",
        &format!(
            "---\ndata:\n  k:\n    url: '{url}/k'\n    headers: {{authorization: {{secret: KEY, \
             prefix: ''}}}}\n---\n{{{{k.id}}}}\n"
        ),
    )]);
    allow(&live, "keyed");
    let library = engine(&live);
    comes(&library, "keyed.md", |read| {
        matches!(read, Err(ReadError::NeedsSecret { .. })).then_some(())
    });

    let to = mds_runtime::secrets::https_origin(&url).unwrap();
    let value = SecretValue::new("invented".to_owned()).unwrap();
    SecretStore::beside(&live.folder)
        .set_secret("KEY", &to, value, None)
        .unwrap();
    live.clock.pass(3);
    comes(&library, "keyed.md", |read| {
        matches!(read, Err(ReadError::NoAnswer { .. })).then_some(())
    });
    let heads = server.heads();
    assert!(
        heads.iter().all(|head| !head.contains("authorization")),
        "a request went"
    );
}

/// The clock of [`Hands`], which is `ahead` for the thread that reads only: that thread
/// sees an end that the publisher did not come to yet.
struct Skewed {
    hands: Arc<Hands>,
    reader: ThreadId,
    ahead: Mutex<Duration>,
    /// The looks at the time by the reader.
    looks: AtomicUsize,
}

impl Clock for Skewed {
    fn wall(&self) -> SystemTime {
        let now = self.hands.wall();
        if thread::current().id() != self.reader {
            return now;
        }
        self.looks.fetch_add(1, Ordering::SeqCst);
        now + *self.ahead.lock().unwrap()
    }

    fn mono(&self) -> Instant {
        self.hands.mono()
    }
}

#[test]
fn the_end_of_a_text_is_a_state_of_its_own() {
    for with_program in [false, true] {
        let server = Server::scripted(|_| {
            reply(
                "200 OK",
                &[("content-type", "application/json")],
                r#"{"id":"1"}"#,
            )
        });
        let template = format!(
            "---\ndata:\n  v: {{url: '{}', cache: 5m}}\n---\n@if v.id == \"1\":\nid {{{{v.id}}}}\n@end\n",
            server.url("/d")
        );
        let live = folder(&[("deploy", &template)]);
        allow(&live, "deploy");
        let _program = with_program.then(|| running(&live));
        if with_program {
            live.holds("deploy.md", "id 1");
        }
        let clock = Arc::new(Skewed {
            hands: live.clock.clone(),
            reader: thread::current().id(),
            ahead: Mutex::new(Duration::ZERO),
            looks: AtomicUsize::new(0),
        });
        let (var, limits) = (variables(&live.world), ReadLimits::default());
        let library = Engine::open_from(var, clock.clone(), live.folder.path(), limits).unwrap();
        let good = reads(&library, "deploy", &[]);
        assert!(good.end.is_some(), "{good:?}");

        // The read comes when the end is over and the next answer is not there.
        *clock.ahead.lock().unwrap() = Duration::from_secs(3600);
        let over = fails(&library, "deploy", &[]);
        assert_eq!(over.code(), "mds::no_answer", "{with_program}");
        let ended = over.version().expect("a version").to_owned();
        assert_ne!(ended, good.version, "{with_program}");
        // A wait that saw the good text hears of the end that a program gives. With no
        // program, the publisher of the engine shows the end of its page itself.
        if with_program {
            let heard = library
                .wait("deploy", &[], Some(&good.version), MINUTE)
                .unwrap_err();
            assert_eq!(heard.version(), Some(ended.as_str()));
        }
        // A wait that saw the end holds, and rests between its looks.
        clock.looks.store(0, Ordering::SeqCst);
        let held = library.wait("deploy", &[], Some(&ended), Duration::from_secs(1));
        assert_eq!(held.unwrap(), None, "{with_program}");
        let looks = clock.looks.load(Ordering::SeqCst);
        assert!(looks <= 30, "{with_program}: {looks} looks in one second");

        // The same text with a new end is a new version.
        *clock.ahead.lock().unwrap() = Duration::ZERO;
        live.clock.pass(3600);
        let again = until("no new end", || {
            library
                .wait("deploy", &[], Some(&ended), Duration::from_secs(2))
                .ok()
                .flatten()
                .filter(|got| got.end != good.end)
        });
        assert_eq!(again.version, good.version, "{with_program}");
    }
}

/// A page that can never have a text has no file. A reader hears why at once, a wait that
/// saw this holds, and it ends when the template is repaired.
#[test]
fn a_page_that_can_never_have_a_text_says_why_at_once() {
    let server = Server::scripted(|_| {
        reply(
            "200 OK",
            &[("content-type", "application/json")],
            r#"{"id":"1"}"#,
        )
    });
    let message = "@message system:\nhi\n@end\n".to_owned();
    let forever = format!(
        "---\ndata:\n  v: {{url: '{}', cache: forever}}\n---\n@if v.id == \"1\":\nid\n@end\n",
        server.url("/d")
    );
    let cases = [(&message, "`@message`"), (&forever, "forever")];
    for with_program in [false, true] {
        for (template, reason) in cases {
            let live = folder(&[("deploy", template)]);
            allow(&live, "deploy");
            let program = with_program.then(|| running(&live));
            let limits = ReadLimits {
                first_text: Duration::from_secs(8),
                ask: AskLimits::default(),
            };
            let (var, clock) = (variables(&live.world), live.clock.clone());
            let library = Engine::open_from(var, clock, live.folder.path(), limits).unwrap();

            let error = fails(&library, "deploy", &[]);
            assert_eq!(
                error.code(),
                "mds::live_template",
                "{with_program}: {error}"
            );
            let ReadError::Template { why, .. } = &error else {
                panic!("{error:?}");
            };
            assert!(why.as_deref().unwrap().contains(reason), "{why:?}");
            let seen = error.version().expect("a version").to_owned();
            assert!(live.read("deploy.md").is_none(), "a file was made");
            let held = library.wait("deploy", &[], Some(&seen), Duration::from_secs(1));
            assert_eq!(held.unwrap(), None, "{with_program}");

            let repaired = thread::scope(|scope| {
                let waiting = scope.spawn(|| library.wait("deploy", &[], Some(&seen), MINUTE));
                thread::sleep(Duration::from_millis(300));
                live.template("deploy", "repaired\n");
                // The clock stands: it passes, so the next look comes.
                live.clock.pass(120);
                if let Some(program) = &program {
                    assert!(program.look_now(LIMIT), "the look did not end");
                }
                waiting.join().unwrap()
            });
            let repaired = repaired.unwrap().expect(reason);
            assert!(repaired.text.contains("repaired"), "{}", repaired.text);
        }
    }
}

/// The control of the refusal above: a first answer that is slow is waited for.
#[test]
fn a_slow_first_answer_is_waited_for() {
    for with_program in [false, true] {
        let (server, gate) = held_source();
        let live = folder(&[("deploy", &fetching(&server.url("/d")))]);
        allow(&live, "deploy");
        let _program = with_program.then(|| running(&live));
        let library = engine(&live);
        let got = thread::scope(|scope| {
            let reading = scope.spawn(|| library.read("deploy", &[]));
            thread::sleep(Duration::from_secs(1));
            gate.open();
            reading.join().unwrap()
        });
        assert!(got.unwrap().text.contains("id 1"), "{with_program}");
    }
}

/// Put `port` into the address of the program of `live`.
fn ask_at(live: &Folder, port: u16) {
    let file = live
        .world
        .state_files()
        .into_iter()
        .find(|file| file.ends_with("address.json"))
        .unwrap();
    let mut kept: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    kept["port"] = port.into();
    fs::write(&file, serde_json::to_vec(&kept).unwrap()).unwrap();
}

#[test]
fn a_program_that_does_not_answer_holds_a_call_for_a_short_time() {
    let live = folder(&[]);
    let own = live.folder.claim(Starter::Window).unwrap();
    drop(mds_runtime::address::Address::open(&live.folder, &own).unwrap());
    // It takes each connection and never answers.
    let silent = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    ask_at(&live, silent.local_addr().unwrap().port());
    let (second, short) = (Duration::from_secs(1), Duration::from_secs(4));

    let library = engine(&live);
    let began = Instant::now();
    let got = library.wait("deploy", &[], None, second);
    assert!(began.elapsed() < short, "{:?}", began.elapsed());
    assert_eq!(got.unwrap(), None);

    // A close during a wait.
    let library = engine(&live);
    thread::scope(|scope| {
        let waiting = scope.spawn(|| {
            let began = Instant::now();
            let got = library.wait("deploy", &[], None, second);
            (began.elapsed(), got)
        });
        thread::sleep(Duration::from_millis(300));
        library.shut();
        let (took, got) = waiting.join().unwrap();
        assert!(took < short, "{took:?}");
        assert!(matches!(got, Err(ReadError::Closed)), "{got:?}");
    });

    // A read hears of it after the grace of a program that starts or ends.
    let library = engine(&live);
    let began = Instant::now();
    let error = fails(&library, "deploy", &[]);
    assert!(matches!(error, ReadError::Silent { .. }), "{error:?}");
    assert!(began.elapsed() < short * 2, "{:?}", began.elapsed());

    // The control: a program that needs 1.5 s for an answer still gives the text.
    let answer = serde_json::json!({
        "program": mds_runtime::client::PROGRAM,
        "page": "deploy",
        "shown": {"state": "now", "version": "a".repeat(64), "revision": 1,
                  "end": null, "text": "slow-value", "title": null, "questions": []},
        "error": null,
    })
    .to_string();
    let slow = Server::scripted(move |_| {
        thread::sleep(Duration::from_millis(1500));
        reply("200 OK", &[("content-type", "application/json")], &answer)
    });
    ask_at(&live, slow.port);
    assert_eq!(reads(&engine(&live), "deploy", &[]).text, "slow-value");
}

/// A source that answered and then fails leaves its last value, which a reader gets as old.
#[test]
fn a_reader_gets_the_last_value_of_a_source_that_fails_as_old() {
    let gone = Arc::new(AtomicBool::new(false));
    let failing = Arc::clone(&gone);
    let server = Server::scripted(move |_| {
        if failing.load(Ordering::SeqCst) {
            reply("500 Internal Server Error", &[], "")
        } else {
            let headers = [("content-type", "application/json")];
            reply("200 OK", &headers, r#"{"id":"1"}"#)
        }
    });
    let template = format!(
        "---\ndata:\n  v: {{url: '{}', cache: 5m}}\n---\nid {{{{v.id}}}}\n",
        server.url("/d")
    );
    let live = folder(&[("deploy", &template)]);
    allow(&live, "deploy");
    let program = running(&live);
    live.holds("deploy.md", "id 1");
    let library = engine(&live);
    assert_eq!(reads(&library, "deploy", &[]).state, Freshness::Now);

    gone.store(true, Ordering::SeqCst);
    live.clock.pass(3600);
    assert!(program.look_now(LIMIT), "the look did not end");

    let old = comes(&library, "deploy", |got| {
        got.ok().filter(|got| got.state == Freshness::Old)
    });
    assert!(old.text.contains("id 1"), "{}", old.text);
}
