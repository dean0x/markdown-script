//! The answers on demand. A page with two questions or with a free answer has no answer in
//! its file. A program asks the live folder for the page with its answers.
//!
//! "Sends nothing" is proved by the count of connections of a server on `127.0.0.1`. A
//! rule of time is proven by a gate or by the clock of the test, never by a sleep.

mod support;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use mds::{
    compile_step_virtual_fs, compile_with_deps_opts, list_sends_virtual_fs, AllowItem,
    CompileOptions, CompiledOutput, VirtualFs,
};
use mds_fetch::Driven;
use mds_runtime::address::{Address, Limits, Sources, FIRST_TEXT, MAX_ASKED};
use mds_runtime::changes::Watching;
use mds_runtime::client::{self, AskError, AskLimits, Kind, PageAnswer, ShownPage};
use mds_runtime::folder::{Running, Setup, Status};
use mds_runtime::publisher::{
    Answered, Guard, PageSpec, Publisher, Unanswered, LEASE_AFTER, MAX_DEMAND_COMPILES,
    MAX_ON_DEMAND, MAX_QUEUED_REQUESTS,
};
use mds_runtime::refresh::{MAX_DEMAND_SENDS, WINDOW};
use mds_runtime::snapshot::{Files, Waited};
use mds_runtime::state::Starter;
use mds_runtime::store::MAX_DEMAND_VALUES;
use mds_runtime::trust::{give, remove, Grant, PersonAtTerminal};
use support::live::{Hands, Live};
use support::running::{until, Folder};
use support::site::{pass, settle, specs, Checks, Site, LIMIT};
use support::{reply, Server, World};

const MARKER: &str = "zq-marker-answer";
const TWO: &str = "---\nask:\n  service: [billing, search]\n  env: [prod, test]\n---\n\
                   # Deploy\n\n{{ask.service}} in {{ask.env}}.\n";
const FREE: &str = "---\nask:\n  who: text\n---\n# Greet\n\nHello {{ask.who}}.\n";
const ONE: &str =
    "---\nask:\n  service: [billing, search, \"two words\"]\n---\n# Deploy\n\n{{ask.service}} now.\n";

// ── A folder that runs ──────────────────────────────────────────────────────

/// A setup that looks only when a test says so.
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

/// A folder with the templates `templates`.
fn folder_of(templates: &[(&str, &str)]) -> Folder {
    let live = Folder::new();
    for (name, text) in templates {
        live.template(name, text);
    }
    live
}

#[track_caller]
fn started(live: &Folder, setup: Setup) -> Running {
    let running = live.start_with(setup);
    looked(&running);
    running
}

#[track_caller]
fn running(templates: &[(&str, &str)]) -> (Folder, Running) {
    let live = folder_of(templates);
    let running = started(&live, still(&live));
    (live, running)
}

fn allow(live: &Folder, name: &str) {
    let files = Files::new(live.folder.path(), live.clock.clone());
    let entry = live.path(&format!("_templates/{name}.mds"));
    let seen = list_sends_virtual_fs(files.page(&entry).unwrap(), entry.to_str().unwrap(), None);
    let person = PersonAtTerminal::stated_by_the_caller();
    give(&live.folder, person, &seen.unwrap(), &[]).unwrap();
}

fn asked(
    live: &Folder,
    page: &str,
    answers: &[(&str, &str)],
    seen: Option<&str>,
    wait: Duration,
) -> Result<PageAnswer, AskError> {
    let limits = AskLimits::default();
    let wait = (!wait.is_zero()).then_some(wait);
    client::ask_page(&live.folder, page, answers, seen, wait, &limits)
}

#[track_caller]
fn ask(live: &Folder, page: &str, answers: &[(&str, &str)]) -> PageAnswer {
    asked(live, page, answers, None, Duration::ZERO).unwrap()
}

#[track_caller]
fn text_of(answer: &PageAnswer) -> ShownPage {
    match &answer.shown {
        Some(shown) => shown.clone(),
        None => panic!("no text: {:?}", answer.error),
    }
}

/// The names of the questions of `shown`.
fn names(shown: &ShownPage) -> Vec<&str> {
    let questions = shown.questions.iter();
    questions.map(|question| question.name.as_str()).collect()
}

/// The lines of `text` that hold something.
fn lines(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .collect()
}

/// The lines of a page file without its notice and its last line.
fn body(text: &str) -> Vec<&str> {
    let frame = |line: &str| {
        [
            "Valid until ",
            "Values were ",
            "Confirmed on ",
            "<!-- live page",
        ]
        .iter()
        .any(|start| line.starts_with(start))
    };
    lines(text)
        .into_iter()
        .filter(|line| !frame(line))
        .collect()
}

/// What `mds` gives for `template` with `answers`.
fn mds_text(template: &str, answers: &[(&str, &str)]) -> String {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("page.mds");
    fs::write(&file, template).unwrap();
    let answers: HashMap<String, String> = answers
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    let options = CompileOptions::default().with_answers(answers);
    match compile_with_deps_opts(&file, None, options).unwrap().output {
        CompiledOutput::Markdown(text) => text,
        _ => panic!("messages"),
    }
}

#[track_caller]
fn is_the_text_of_mds(live: &Folder, template: &str, answers: &[(&str, &str)]) {
    let answer = ask(live, "deploy", answers);
    assert_eq!(answer.page, "deploy");
    let shown = text_of(&answer);
    assert_eq!(shown.state, Kind::Now, "{}", shown.text);
    assert_eq!(body(&shown.text), lines(&mds_text(template, answers)));
    assert!(
        shown
            .text
            .ends_with("<!-- live page, made by mds start from _templates/deploy.mds -->\n"),
        "{}",
        shown.text
    );
}

/// The compiles that began; the guard also runs each connection, with no name.
fn compiles(live: &Folder) -> usize {
    let began = live.checks.began();
    began.iter().filter(|page| !page.is_empty()).count()
}

// ── The text ────────────────────────────────────────────────────────────────

#[test]
fn two_questions_give_the_text_that_mds_gives_and_the_end_line() {
    let (live, _running) = running(&[("deploy", TWO)]);
    assert!(live.holds("deploy.md", "mds read").contains("`env`"));

    is_the_text_of_mds(&live, TWO, &[("service", "billing"), ("env", "prod")]);
    is_the_text_of_mds(&live, TWO, &[("service", "search"), ("env", "test")]);
}

#[test]
fn a_free_answer_takes_200_characters_and_not_201() {
    let (live, _running) = running(&[("deploy", FREE)]);
    let longest = "é".repeat(200);
    let longer = "q".repeat(201);

    is_the_text_of_mds(&live, FREE, &[("who", "the reader")]);
    is_the_text_of_mds(&live, FREE, &[("who", &longest)]);
    let refused = ask(&live, "deploy", &[("who", &longer)]);
    let shown = text_of(&refused);
    let error = refused.error.unwrap();

    assert_eq!(shown.state, Kind::NeedsValue);
    assert_eq!(names(&shown), ["who"]);
    assert!(error.contains("the answer to `who` is wrong"), "{error}");
    assert!(!error.contains(&longer) && !shown.text.contains(&longer));
}

#[test]
fn a_list_and_a_free_answer_give_one_page() {
    let template = "---\nask:\n  service: [billing, search]\n  note: text\n---\n\
                    {{ask.service}}: {{ask.note}}\n";
    let (live, _running) = running(&[("deploy", template)]);

    is_the_text_of_mds(
        &live,
        template,
        &[("service", "search"), ("note", "a & b=c?")],
    );
}

#[test]
fn an_answer_that_has_a_file_comes_from_it_with_no_compile() {
    let (live, running) = running(&[("deploy", ONE)]);
    live.holds("deploy/service-billing.md", "billing now.");
    looked(&running);
    let file = live.read("deploy/service-billing.md").unwrap();
    let before = compiles(&live);

    let answer = ask(&live, "deploy", &[("service", "billing")]);

    assert_eq!(answer.page, "deploy");
    assert_eq!(text_of(&answer).text, file);
    assert_eq!(compiles(&live), before, "a compile was made");
    // A name that can not be a file name is made on demand.
    let spaced = ask(&live, "deploy", &[("service", "two words")]);
    assert!(text_of(&spaced).text.contains("two words now."));
    assert!(compiles(&live) > before, "no compile was made");
}

#[test]
fn a_list_that_is_not_known_yet_is_waited_for() {
    let live = folder_of(&[("deploy", ONE)]);
    let held = live.checks.hold("deploy");
    let running = live.start_with(still(&live));
    held.entered();
    let answer = thread::scope(|scope| {
        let asking = scope.spawn(|| ask(&live, "deploy", &[("service", "billing")]));
        until("no reader waits", || {
            (running.address_load().waiting == 1).then_some(())
        });
        held.open();
        asking.join().unwrap()
    });

    assert_eq!(
        Some(text_of(&answer).text),
        live.read("deploy/service-billing.md")
    );
}

#[test]
fn a_change_wakes_the_reader_and_the_file_page_shows_the_same_value() {
    let server_value = Arc::new(Mutex::new("one"));
    let value = Arc::clone(&server_value);
    let server = Server::scripted(move |_| {
        let body = format!(r#"{{"n":"{}"}}"#, value.lock().unwrap());
        reply("200 OK", &[("content-type", "application/json")], &body)
    });
    let data = format!("data:\n  v: {{url: '{}', cache: 1m}}\n", server.url("/v"));
    let two = format!(
        "---\n{data}ask:\n  service: [billing]\n  env: [prod]\n---\n{{{{v.n}}}} {{{{ask.env}}}}\n"
    );
    let show = format!("---\n{data}---\n{{{{v.n}}}}\n");
    let live = folder_of(&[("deploy", &two), ("show", &show)]);
    allow(&live, "deploy");
    allow(&live, "show");
    let running = started(&live, still(&live));
    live.holds("show.md", "one");
    let answers = [("service", "billing"), ("env", "prod")];
    let first = text_of(&ask(&live, "deploy", &answers));
    assert!(first.text.contains("one prod"), "{}", first.text);

    let woken = thread::scope(|scope| {
        let waits = scope.spawn(|| {
            let wait = Duration::from_secs(30);
            asked(&live, "deploy", &answers, Some(&first.version), wait).unwrap()
        });
        until("no reader waits", || {
            (running.address_load().waiting == 1).then_some(())
        });
        *server_value.lock().unwrap() = "two";
        // The value is read again before its end.
        live.clock.pass(50);
        waits.join().unwrap()
    });

    let woken = text_of(&woken);
    assert!(woken.text.contains("two prod"), "{}", woken.text);
    live.holds("show.md", "two");
}

#[test]
fn a_missing_wrong_or_unknown_answer_says_which_and_repeats_no_answer() {
    let (live, _running) = running(&[("deploy", TWO), ("plain", "plain text\n")]);
    live.holds("plain.md", "plain text");
    let cases: [(&[(&str, &str)], &str); 3] = [
        (&[("service", "billing")], "the answer to `env` is missing"),
        (
            &[("service", MARKER), ("env", "prod")],
            "the answer to `service` is wrong",
        ),
        (
            &[("service", "billing"), ("env", "prod"), ("zone", MARKER)],
            "the page has no question `zone`",
        ),
    ];

    for (answers, why) in cases {
        let answer = ask(&live, "deploy", answers);
        let shown = text_of(&answer);
        assert_eq!(answer.page, "deploy");
        assert_eq!(shown.state, Kind::NeedsValue, "{why}");
        assert_eq!(names(&shown), ["service", "env"], "{why}");
        assert!(
            answer.error.as_deref().is_some_and(|e| e.contains(why)),
            "{why}: {:?}",
            answer.error
        );
        let all = format!("{answer:?} {:?} {}", answer.error, shown.text);
        assert!(!all.contains(MARKER), "{all}");
    }
    // A page with no question is as it is, and nothing is made.
    let before = compiles(&live);
    let plain = ask(&live, "plain", &[("zone", MARKER)]);
    assert_eq!(Some(text_of(&plain).text), live.read("plain.md"));
    assert_eq!(compiles(&live), before, "a compile was made");
    let missing = asked(&live, "none", &[("a", "b")], None, Duration::ZERO);
    assert!(matches!(missing, Err(AskError::NoSuchPage)), "{missing:?}");
}

#[test]
fn the_page_of_one_answer_takes_no_other_answer() {
    let (live, _running) = running(&[("deploy", ONE)]);
    live.holds("deploy/service-billing.md", "billing now.");
    let page = "deploy/service-billing";

    let same = ask(&live, page, &[("service", "billing")]);
    let other = asked(&live, page, &[("service", "search")], None, Duration::ZERO);

    assert_eq!(
        Some(text_of(&same).text),
        live.read("deploy/service-billing.md")
    );
    assert!(matches!(other, Err(AskError::NoSuchPage)), "{other:?}");
}

#[test]
fn an_error_of_the_compile_of_an_answer_says_its_code_alone() {
    let template = "---\nask:\n  q: text\n---\n{{number(ask.q)}}\n";
    let (live, _running) = running(&[("deploy", template)]);

    let failed = ask(&live, "deploy", &[("q", MARKER)]);

    assert_eq!(text_of(&failed).state, Kind::Error);
    let error = failed.error.clone().unwrap();
    assert!(
        error.starts_with("the template has an error: mds::"),
        "{error}"
    );
    assert!(!format!("{error} {}", text_of(&failed).text).contains(MARKER));
}

// ── Nothing but the answer ──────────────────────────────────────────────────

/// Each file below `root` with its bytes, by its path.
fn files_below(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut pending = vec![root.to_owned()];
    let mut files = Vec::new();
    for _ in 0..256 {
        let Some(folder) = pending.pop() else { break };
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                let bytes = fs::read(&path).unwrap_or_default();
                files.push((path, bytes));
            }
        }
    }
    assert!(pending.is_empty(), "the folder nests too deeply");
    files.sort();
    files
}

/// The files of the state folder whose name or content holds `part`.
fn state_with(live: &Folder, part: &str) -> Vec<PathBuf> {
    live.world
        .state_files()
        .into_iter()
        .filter(|path| {
            let bytes = fs::read(path).unwrap_or_default();
            path.to_string_lossy().contains(part) || String::from_utf8_lossy(&bytes).contains(part)
        })
        .collect()
}

/// The note files of the state folder.
fn notes(live: &Folder) -> Vec<String> {
    live.world
        .state_files()
        .into_iter()
        .filter(|file| file.parent().and_then(Path::file_name) == Some("notes".as_ref()))
        .map(|file| fs::read_to_string(file).unwrap())
        .collect()
}

#[test]
fn an_answer_changes_no_file_and_is_in_no_note() {
    let (live, running) = running(&[("deploy", FREE)]);
    live.holds("deploy.md", "mds read");
    looked(&running);
    let before = files_below(live.folder.path());
    let held = live.checks.hold_after("deploy");

    let answer = thread::scope(|scope| {
        let asking = scope.spawn(|| ask(&live, "deploy", &[("who", MARKER)]));
        held.entered();
        let notes = notes(&live);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("\"page\":\"deploy\""), "{notes:?}");
        assert!(!notes[0].contains(MARKER), "{notes:?}");
        assert_eq!(state_with(&live, MARKER), Vec::<PathBuf>::new());
        held.open();
        asking.join().unwrap()
    });

    assert!(text_of(&answer).text.contains(MARKER));
    assert!(running.settle(LIMIT));
    assert_eq!(files_below(live.folder.path()), before);
    assert_eq!(state_with(&live, MARKER), Vec::<PathBuf>::new());
    // The control: the search finds a planted one.
    let planted = live.world.temp.path().join("base").join("planted");
    fs::write(&planted, MARKER).unwrap();
    assert_eq!(state_with(&live, MARKER), [planted]);
}

/// The page names and the thread names that a guard gets.
#[derive(Default)]
struct Names {
    seen: Mutex<Vec<String>>,
}

impl Guard for Names {
    fn run(&self, page: &str, compile: &mut dyn FnMut()) -> bool {
        let thread = thread::current().name().unwrap_or_default().to_owned();
        self.seen.lock().unwrap().push(format!("{page} {thread}"));
        compile();
        false
    }
}

#[test]
fn an_answer_is_in_no_debug_error_status_or_thread_name() {
    let live = folder_of(&[("deploy", FREE), ("two", TWO)]);
    let names = Arc::new(Names::default());
    let mut setup = still(&live);
    setup.guard = names.clone();
    let running = started(&live, setup);

    let good = ask(&live, "deploy", &[("who", MARKER)]);
    let wrong = ask(&live, "two", &[("service", MARKER), ("env", MARKER)]);
    let limits = AskLimits::default();
    let status = client::status(&live.folder, &limits).unwrap();
    let missing = asked(&live, "none", &[("who", MARKER)], None, Duration::ZERO).unwrap_err();
    // The guard gets the name of the page, never the key of an answer.
    let guarded = names.seen.lock().unwrap().clone();
    let of = |page: &str| guarded.iter().any(|seen| seen.starts_with(page));
    assert!(of("deploy ") && of("two ") && !of("?"), "{guarded:?}");
    let outputs = format!(
        "{good:?} {wrong:?} {:?} {status:?} {running:?} {:?} {:?} {:?} {missing:?} {missing} {:?}",
        wrong.error,
        running.status(),
        running.published(),
        running.published().snapshot(),
        names.seen.lock().unwrap(),
    );

    // The control: the good text holds it, because the author prints it.
    assert!(text_of(&good).text.contains(MARKER));
    assert!(!outputs.contains(MARKER), "{outputs}");
    assert!(!format!("{:?}", text_of(&wrong)).contains(MARKER));
    assert!(!text_of(&wrong).text.contains(MARKER));
    // The pages of answers are in no list.
    let listed: Vec<String> = status.pages.iter().map(|page| page.page.clone()).collect();
    assert_eq!(listed, ["deploy", "two"]);
    let snapshot = running.published().snapshot();
    let listed: Vec<&str> = snapshot.pages().map(|page| page.name.as_str()).collect();
    assert_eq!(listed, ["deploy", "two"]);
    assert_eq!(running.stop(), Vec::<String>::new());
}

// ── The yes ─────────────────────────────────────────────────────────────────

/// A page whose URL takes a free answer, with `more` lines in its entry.
fn taking(url: &str, more: &str) -> String {
    format!(
        "---\ndata:\n  u:\n    url: '{url}/{{{{ask.q}}}}'\n{more}ask:\n  q: text\n---\n{{{{u.id}}}}\n"
    )
}

#[test]
fn a_free_answer_in_a_url_needs_a_yes_and_a_yes_taken_back_stops_it() {
    let server = Server::start();
    let (live, running) = running(&[("deploy", &taking(&server.url(""), ""))]);
    let answers = [("q", "billing")];

    let refused = ask(&live, "deploy", &answers);
    assert_eq!(text_of(&refused).state, Kind::NeedsYes);
    assert_eq!(server.count(), 0);

    let refused = text_of(&refused).version;
    allow(&live, "deploy");
    looked(&running);
    let wait = Duration::from_secs(30);
    let sent = text_of(&asked(&live, "deploy", &answers, Some(&refused), wait).unwrap());
    assert_eq!(sent.state, Kind::Now, "{}", sent.text);
    assert_eq!(server.count(), 1);

    let woken = thread::scope(|scope| {
        let waits = scope.spawn(|| {
            let wait = Duration::from_secs(30);
            asked(&live, "deploy", &answers, Some(&sent.version), wait).unwrap()
        });
        until("no reader waits", || {
            (running.address_load().waiting == 1).then_some(())
        });
        remove(&live.folder).unwrap();
        looked(&running);
        waits.join().unwrap()
    });
    assert_eq!(text_of(&woken).state, Kind::NeedsYes);
    assert_eq!(server.count(), 1);
}

/// A run with `--allow-net`, and a page with a secret, send no free answer.
#[test]
fn an_origin_list_and_a_secret_refuse_a_free_answer() {
    let server = Server::start();
    let plain = taking(&server.url(""), "");
    let secret = taking(
        &format!("https://127.0.0.1:{}", server.port),
        "    headers: {authorization: {secret: KEY, prefix: ''}}\n",
    );

    let live = folder_of(&[("deploy", &plain)]);
    let files = Files::new(live.folder.path(), live.clock.clone());
    let entry = live.path("_templates/deploy.mds");
    let records =
        list_sends_virtual_fs(files.page(&entry).unwrap(), entry.to_str().unwrap(), None).unwrap();
    let item = AllowItem::parse(&server.url("")).unwrap();
    let mut setup = still(&live);
    setup.grant = Some(Grant::for_run(&[item], &records).unwrap());
    let running = started(&live, setup);
    let refused = ask(&live, "deploy", &[("q", "billing")]);
    assert_eq!(text_of(&refused).state, Kind::Error);
    let error = refused.error.unwrap();
    assert!(error.contains("does not permit free text"), "{error}");
    running.stop();

    let live = folder_of(&[("deploy", &secret)]);
    let _running = started(&live, still(&live));
    let refused = ask(&live, "deploy", &[("q", "billing")]);
    assert_eq!(text_of(&refused).state, Kind::Error);
    let error = refused.error.unwrap();
    assert!(error.contains("secret"), "{error}");
    assert_eq!(server.count(), 0);
}

// ── At the publisher ────────────────────────────────────────────────────────

fn soon() -> Instant {
    Instant::now() + LIMIT
}

fn owned(answers: &[(&str, &str)]) -> Vec<(String, String)> {
    answers
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[track_caller]
fn take(publisher: &Publisher, page: &str, answers: &[(&str, &str)]) -> Answered {
    match publisher.ask_answer(page, &owned(answers), soon()) {
        Ok(answered) => answered,
        Err(why) => panic!("no answer: {why:?}"),
    }
}

/// The first text of `answered`, and its error.
#[track_caller]
fn first(publisher: &Publisher, answered: &Answered) -> (String, Option<String>) {
    match publisher.published().wait_answer(answered, None, soon()) {
        Waited::Changed(view) => (
            view.shown.as_ref().unwrap().text.to_string(),
            view.error.clone(),
        ),
        waited => panic!("no text: {waited:?}"),
    }
}

/// Ask for a free answer and read it. The lease is held by what comes back.
#[track_caller]
fn one(publisher: &Publisher, page: &str, value: &str) -> (Answered, String, Option<String>) {
    let answered = take(publisher, page, &[("q", value)]);
    let (text, error) = first(publisher, &answered);
    (answered, text, error)
}

fn is_there(publisher: &Publisher, name: &str) -> bool {
    publisher.published().snapshot().answer(name).is_some()
}

const Q: &str = "---\nask:\n  q: text\n---\nsaid {{ask.q}}\n";

/// A folder with the page `deploy`, and a publisher that runs it.
fn published(world: &World, template: &str) -> (Site, Publisher) {
    let site = Site::new(world, "docs");
    site.template("deploy", template);
    let publisher = site.start(&["deploy"]);
    settle(&publisher);
    (site, publisher)
}

#[test]
fn the_limits_are_the_stated_numbers() {
    assert_eq!(MAX_ON_DEMAND, 32);
    assert_eq!(LEASE_AFTER, Duration::from_secs(10));
    assert_eq!(MAX_DEMAND_VALUES, 100);
    assert_eq!(MAX_DEMAND_SENDS, 200);
    assert_eq!(WINDOW, Duration::from_secs(600));
    assert_eq!(MAX_DEMAND_COMPILES, 1);
    assert_eq!(FIRST_TEXT, Duration::from_secs(8));
    assert_eq!(MAX_ASKED, 8);
    assert_eq!(MAX_QUEUED_REQUESTS, 256);
    assert_eq!(Limits::default().first_text, FIRST_TEXT);
}

#[test]
fn at_most_32_answers_are_there_and_the_oldest_without_a_reader_goes() {
    let world = World::new();
    let (_site, publisher) = published(&world, Q);
    let mut held: Vec<Answered> = (0..MAX_ON_DEMAND)
        .map(|number| one(&publisher, "deploy", &format!("n{number}")).0)
        .collect();
    let thirty_third = publisher.ask_answer("deploy", &owned(&[("q", "more")]), soon());
    assert_eq!(thirty_third.err(), Some(Unanswered::NoPlace));

    let fifth = held.remove(5).name().to_owned();
    let second = held.remove(2).name().to_owned();
    settle(&publisher);
    let (_more, text, _) = one(&publisher, "deploy", "more");

    assert!(text.contains("said more"));
    assert!(!is_there(&publisher, &second), "the older one stays");
    assert!(is_there(&publisher, &fifth), "the newer one went");
}

/// A request that waits to be seen is no answer on demand, so the limit of the answers
/// does not hold for it.
#[test]
fn readers_of_a_page_wait_to_be_seen_up_to_the_limit_of_the_queue() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("deploy", "a page\n");
    let publisher = Arc::new(site.start_unlisted());
    let (said, heard) = std::sync::mpsc::channel();
    let readers: Vec<_> = (0..=MAX_QUEUED_REQUESTS)
        .map(|_| {
            let (publisher, said) = (Arc::clone(&publisher), said.clone());
            thread::spawn(move || {
                let got = publisher.ask_answer("deploy", &[], soon()).map(drop);
                said.send(got).unwrap();
            })
        })
        .collect();

    // With no list of pages, only a reader that the queue refuses is answered.
    let first = heard.recv_timeout(LIMIT).unwrap();
    assert_eq!(first, Err(Unanswered::NoPlace));
    let second = heard.recv_timeout(Duration::from_millis(500));
    assert!(second.is_err(), "a second reader was answered: {second:?}");
    publisher.set_pages(specs(&["deploy"]));
    let got: Vec<_> = readers
        .iter()
        .skip(1)
        .map(|_| heard.recv_timeout(LIMIT).unwrap())
        .collect();

    assert_eq!(got, vec![Ok(()); MAX_QUEUED_REQUESTS]);
    for reader in readers {
        reader.join().unwrap();
    }
}

#[test]
fn an_answer_lives_while_a_reader_waits_and_10_seconds_longer() {
    let world = World::new();
    let (site, publisher) = published(&world, Q);
    let (held, _, _) = one(&publisher, "deploy", "a");
    let again = take(&publisher, "deploy", &[("q", "a")]);
    let name = held.name().to_owned();
    assert_eq!(again.name(), name, "one answer for two readers");

    drop(again);
    pass(&site, &publisher, 60);
    assert!(is_there(&publisher, &name), "a reader still waits");

    // A panic of the reader drops its lease too.
    let panicked = thread::spawn(move || {
        let _held = held;
        panic!("the reader panics");
    });
    assert!(panicked.join().is_err());
    pass(&site, &publisher, 9);
    assert!(is_there(&publisher, &name), "it went too early");
    pass(&site, &publisher, 1);
    assert!(!is_there(&publisher, &name), "it stays");
}

/// A URL page with `count` entries, each of which takes the free answer.
fn entries(url: &str, count: usize) -> String {
    let data: String = (0..count)
        .map(|n| format!("  v{n}: {{url: '{url}/{n}/{{{{ask.q}}}}'}}\n"))
        .collect();
    let body: String = (0..count).map(|n| format!("{{{{v{n}.id}}}} ")).collect();
    format!("---\nask:\n  q: text\ndata:\n{data}---\n{body}\n")
}

/// A folder whose page `deploy` takes the answer into `count` URLs, with a yes, and whose
/// page `file` reads a value of its own.
fn sending(world: &World, server: &Server, count: usize) -> (Site, Publisher) {
    let site = Site::new(world, "docs");
    site.template("deploy", &entries(&server.url(""), count));
    let file = format!(
        "---\ndata:\n  u: {{url: '{}'}}\n---\nfile value {{{{u.id}}}}\n",
        server.url("/file")
    );
    site.template("file", &file);
    site.allow(&["deploy", "file"]);
    let publisher = site.start(&["deploy"]);
    settle(&publisher);
    (site, publisher)
}

#[test]
fn all_answers_use_at_most_100_values_and_a_file_page_still_gets_its_value() {
    let (world, server) = (World::new(), Server::start());
    let (site, publisher) = sending(&world, &server, 5);
    let held: Vec<Answered> = (0..MAX_DEMAND_VALUES / 5)
        .map(|number| {
            let (answered, text, error) = one(&publisher, "deploy", &format!("n{number}"));
            assert_eq!(error, None, "{text}");
            answered
        })
        .collect();
    assert_eq!(server.count(), MAX_DEMAND_VALUES);

    let (_over, text, error) = one(&publisher, "deploy", "over");

    let error = error.unwrap();
    assert!(error.contains("use 100 values"), "{error}");
    assert!(text.contains("No answer now"), "{text}");
    assert_eq!(server.count(), MAX_DEMAND_VALUES);
    publisher.set_pages(specs(&["deploy", "file"]));
    site.writer.wait_for("file", "file value 1");
    assert_eq!(held.len(), 20);
}

#[test]
fn all_answers_cause_at_most_200_sends_in_10_minutes_and_a_file_page_still_sends() {
    let (world, server) = (World::new(), Server::start());
    let (site, publisher) = sending(&world, &server, 1);
    for number in 0..MAX_DEMAND_SENDS {
        let (_, text, error) = one(&publisher, "deploy", &format!("n{number}"));
        assert_eq!(error, None, "{number}: {text}");
    }
    assert_eq!(server.count(), MAX_DEMAND_SENDS);

    let (over, text, error) = one(&publisher, "deploy", "over");
    let error = error.unwrap();
    assert!(error.contains("200 requests in 10 minutes"), "{error}");
    assert!(error.contains(" s"), "no time: {error}");
    assert!(text.contains("No answer now"), "{text}");
    assert_eq!(server.count(), MAX_DEMAND_SENDS);

    publisher.set_pages(specs(&["deploy", "file"]));
    site.writer.wait_for("file", "file value 1");
    assert_eq!(server.count(), MAX_DEMAND_SENDS + 1);
    drop(over);
    // The window is 10 minutes.
    pass(&site, &publisher, 601);
    let (_, _, error) = one(&publisher, "deploy", "later");
    assert_eq!(error, None);
}

/// A free answer in a URL gives a new request each time. A request that no page uses is
/// forgotten.
#[test]
fn the_named_requests_do_not_grow_with_new_free_answers() {
    let (world, server, clock) = (World::new(), Server::start(), Hands::new());
    let template = taking(&server.url(""), "");
    let mut live = Live::open(&world, "notes", &clock);
    live.allow(&template);
    let request = |number: usize| {
        let answers = HashMap::from([("q".to_owned(), format!("answer {number}"))]);
        let driven = live.driver.drive_from(&HashMap::new(), |context, state| {
            let files = HashMap::from([("main.mds".to_owned(), template.clone())]);
            let options = CompileOptions::default().with_answers(answers.clone());
            compile_step_virtual_fs(
                VirtualFs::new(files),
                "main.mds",
                None,
                options,
                context,
                state,
            )
        });
        match driven.unwrap() {
            Driven::Missing(mut requests) => requests.remove(0),
            _ => panic!("no request"),
        }
    };
    let file = request(1_000_000);
    live.values.ask(live.mark, "file.mds", &file).unwrap().ok();

    for number in 0..1000 {
        let user = format!("?{number}");
        // A send that is refused names the request too.
        let _ = live.values.ask(live.mark, &user, &request(number));
        live.values.drop_user(&user);
    }

    until("the requests stay", || {
        (live.values.named_count() == 1).then_some(())
    });
    live.values.drop_user("file.mds");
    until("the last request stays", || {
        (live.values.named_count() == 0).then_some(())
    });
}

#[test]
fn a_row_of_slow_answers_does_not_hold_a_file_page() {
    let words = |word: &str| format!("@define word():\n{word}\n@end\n\n@export word\n");
    let imports = "@import \"../words.mds\"\n\nsaid {{ask.q}} {{word()}}\n";
    let template = format!("---\nask:\n  q: text\n---\n{imports}");
    let live = folder_of(&[("deploy", &template), ("other", "one\n")]);
    live.put("words.mds", &words("early"));
    let running = started(&live, still(&live));
    live.holds("other.md", "one");
    looked(&running);
    let held = live.checks.hold("deploy");
    let before = live.checks.of("deploy");

    thread::scope(|scope| {
        let first = scope.spawn(|| ask(&live, "deploy", &[("q", "a")]));
        held.entered();
        let second = scope.spawn(|| ask(&live, "deploy", &[("q", "b")]));
        until("two readers do not wait", || {
            (running.address_load().waiting == 2).then_some(())
        });

        live.template("other", "two\n");
        live.put("words.mds", &words("late"));
        // A look alone: `settle` would wait for the held compile.
        assert!(running.look_now(LIMIT), "the look did not end");
        live.holds("other.md", "two");
        // A change of a file that `deploy` reads makes its file page again, beside the
        // held answer.
        // The second answer, which was queued before both, waits for the first one.
        until("no compile of the file page", || {
            (live.checks.of("deploy") >= before + 2).then_some(())
        });
        assert_eq!(live.checks.of("deploy"), before + 2);
        held.open();
        assert!(text_of(&first.join().unwrap()).text.contains("said a"));
        assert!(text_of(&second.join().unwrap()).text.contains("said b"));
    });
}

#[test]
fn an_answer_follows_its_template_and_leaves_with_its_page() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("deploy", "---\nask:\n  q: text\n---\nfirst {{ask.q}}\n");
    site.template("moved", "---\nask:\n  q: text\n---\nmoved {{ask.q}}\n");
    let publisher = site.start(&["deploy"]);
    settle(&publisher);
    let (held, text, _) = one(&publisher, "deploy", "a");
    assert!(text.contains("first a"));
    let shown = |held: &Answered| {
        let snapshot = publisher.published().snapshot();
        let view = snapshot.answer(held.name()).unwrap();
        assert_eq!(view.name, "deploy");
        (
            view.shown.as_ref().unwrap().text.to_string(),
            view.error.clone(),
        )
    };
    let change = |text: &str| {
        site.template("deploy", text);
        publisher.files_changed(vec![site.path("_templates/deploy.mds")]);
        settle(&publisher);
    };

    change("---\nask:\n  q: text\n---\nsecond {{ask.q}}\n");
    assert!(shown(&held).0.contains("second a"));

    // An error: the good text stays for one second.
    change("---\nask:\n  q: text\n---\n@if nothing:\n{{ask.q}}\n");
    assert!(shown(&held).0.contains("second a"));
    pass(&site, &publisher, 1);
    let (text, error) = shown(&held);
    assert!(text.contains("has an error"), "{text}");
    assert!(error.is_some());

    change("---\nask:\n  q: text\n---\nthird {{ask.q}}\n");
    assert!(shown(&held).0.contains("third a"));
    site.checks.panic_on("deploy");
    change("---\nask:\n  q: text\n---\nfourth {{ask.q}}\n");
    assert!(shown(&held).1.unwrap().contains("an internal error"));

    publisher.set_pages(vec![PageSpec {
        name: "deploy".to_owned(),
        template: "_templates/moved.mds".to_owned(),
    }]);
    settle(&publisher);
    assert!(shown(&held).1.unwrap().contains("an internal error"));
    assert_eq!(
        site.checks.began().last().map(String::as_str),
        Some("deploy")
    );

    publisher.set_pages(Vec::new());
    settle(&publisher);
    let gone = publisher.published().wait_answer(&held, None, soon());
    assert!(matches!(gone, Waited::Gone), "{gone:?}");
}

#[test]
fn an_answer_of_a_moved_template_is_made_from_the_new_one() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("deploy", "---\nask:\n  q: text\n---\nfirst {{ask.q}}\n");
    site.template("moved", "---\nask:\n  q: text\n---\nmoved {{ask.q}}\n");
    let publisher = site.start(&["deploy"]);
    settle(&publisher);
    let (held, _, _) = one(&publisher, "deploy", "a");

    publisher.set_pages(vec![PageSpec {
        name: "deploy".to_owned(),
        template: "_templates/moved.mds".to_owned(),
    }]);
    settle(&publisher);

    let snapshot = publisher.published().snapshot();
    let view = snapshot.answer(held.name()).unwrap();
    assert!(view.shown.as_ref().unwrap().text.contains("moved a"));
}

#[test]
fn a_stop_gives_a_waiting_reader_the_stop_text() {
    let (live, running) = running(&[("deploy", Q)]);
    let sent = text_of(&ask(&live, "deploy", &[("q", "a")]));

    let woken = thread::scope(|scope| {
        let waits = scope.spawn(|| {
            let wait = Duration::from_secs(30);
            asked(&live, "deploy", &[("q", "a")], Some(&sent.version), wait).unwrap()
        });
        until("no reader waits", || {
            (running.address_load().waiting == 1).then_some(())
        });
        assert_eq!(running.stop(), Vec::<String>::new());
        waits.join().unwrap()
    });

    let shown = text_of(&woken);
    assert_eq!(shown.state, Kind::Stopped, "{}", shown.text);
    assert_eq!(live.checks.of("deploy"), 2);
}

#[test]
fn a_stop_gives_a_reader_that_waits_for_its_first_text_the_stop_text() {
    let (live, running) = running(&[("deploy", Q)]);
    live.holds("deploy.md", "mds read");
    let held = live.checks.hold("deploy");

    let woken = thread::scope(|scope| {
        let waits = scope.spawn(|| ask(&live, "deploy", &[("q", "a")]));
        held.entered();
        assert_eq!(running.stop(), Vec::<String>::new());
        let woken = waits.join().unwrap();
        held.open();
        woken
    });

    assert_eq!(text_of(&woken).state, Kind::Stopped);
}

/// Read the local files of the page again by the clock, in a newer round beside the one
/// that runs. A change that is told would drop the older one.
fn read_again_by_the_clock(site: &Site, publisher: &Publisher) {
    site.clock.pass(8 * 60);
    publisher.wake();
}

/// A compile that ends after a newer one asked for another value takes that value from the
/// page: the newer one then names it again.
#[test]
fn a_request_that_an_older_compile_forgot_is_named_again() {
    let server = Server::scripted(|head| {
        let path = head.split_whitespace().nth(1).unwrap_or("/");
        let body = format!(r#"{{"n":"{}"}}"#, &path[1..]);
        reply("200 OK", &[("content-type", "application/json")], &body)
    });
    let world = World::new();
    let site = Site::new(&world, "docs");
    let template = |word: &str| {
        format!(
            "---\ndata:\n  d: ./d.json\n  v: {{url: '{}/{{{{d.p}}}}'}}\n---\n\
             @if d.p != \"\":\n{word} {{{{v.n}}}}\n@end\n",
            server.url("")
        )
    };
    site.template("a", &template("first"));
    site.put("_templates/d.json", r#"{"p": "one"}"#);
    site.allow(&["a"]);
    let publisher = site.start(&["a"]);
    site.writer.wait_for("a", "first one");
    settle(&publisher);

    let (asks, older) = (site.checks.hold_after("a"), site.checks.hold_after("a"));
    site.template("a", &template("second"));
    publisher.files_changed(vec![site.path("_templates/a.mds")]);
    asks.entered();
    asks.open();
    older.entered();
    let (asks, newer) = (site.checks.hold_after("a"), site.checks.hold_after("a"));
    site.put("_templates/d.json", r#"{"p": "two"}"#);
    read_again_by_the_clock(&site, &publisher);
    asks.entered();
    asks.open();
    newer.entered();
    older.open();
    site.writer.wait_for("a", "second one");
    newer.open();

    site.writer.wait_for("a", "second two");
    settle(&publisher);
    let snapshot = publisher.published().snapshot();
    assert_eq!(snapshot.page("a").unwrap().error, None);
}

/// The same when the newer compile is the first one of a page with a list.
#[test]
fn a_request_of_a_new_list_that_an_older_compile_forgot_is_named_again() {
    let server = Server::scripted(|_| {
        let json = [("content-type", "application/json")];
        reply("200 OK", &json, r#"{"names":["x"]}"#)
    });
    let world = World::new();
    let site = Site::new(&world, "docs");
    let data = |entry: &str, path: &str| {
        format!("data:\n  {entry}: {{url: '{}/{path}'}}\n", server.url(""))
    };
    let plain = |word: &str| {
        let data = data("w", "one");
        format!("---\n{data}  d: ./d.json\n---\n@if d.p != \"\":\n{word} {{{{w.names}}}}\n@end\n")
    };
    let list = format!(
        "---\nask:\n  s: {{from: v.names}}\n{}---\nfor {{{{ask.s}}}}\n",
        data("v", "two")
    );
    site.put("_templates/d.json", r#"{"p": "here"}"#);
    // The yes is for both requests, each of its own entry.
    site.template("a", &list);
    site.allow(&["a"]);
    site.template("a", &plain("first"));
    site.allow(&["a"]);
    let publisher = site.start(&["a"]);
    site.writer.wait_for("a", "first");
    settle(&publisher);

    let change = || publisher.files_changed(vec![site.path("_templates/a.mds")]);
    let (asks, older) = (site.checks.hold_after("a"), site.checks.hold_after("a"));
    site.template("a", &plain("second"));
    change();
    asks.entered();
    asks.open();
    older.entered();
    let (asks, newer) = (site.checks.hold_after("a"), site.checks.hold_after("a"));
    site.template("a", &list);
    read_again_by_the_clock(&site, &publisher);
    asks.entered();
    asks.open();
    newer.entered();
    older.open();
    site.writer.wait_for("a", "second");
    newer.open();

    site.writer.wait_for("a", "for x");
    settle(&publisher);
    let snapshot = publisher.published().snapshot();
    assert_eq!(snapshot.page("a").unwrap().error, None);
}

/// While the first text is not there, a reader waits for it, also with a version that it
/// saw and with no `wait`. Then it gets the page with no text.
#[test]
fn no_text_yet_is_no_change_and_is_said_after_the_time_of_a_first_text() {
    let live = folder_of(&[("deploy", Q)]);
    let mut setup = still(&live);
    setup.address.first_text = Duration::from_millis(300);
    let running = started(&live, setup);
    live.holds("deploy.md", "mds read");
    let held = live.checks.hold("deploy");
    let seen = "ab".repeat(32);
    let began = Instant::now();

    let late = asked(&live, "deploy", &[("q", "a")], Some(&seen), Duration::ZERO).unwrap();

    assert!(began.elapsed() >= Duration::from_millis(300), "no wait");
    assert_eq!(late.shown, None);
    assert_eq!(late.page, "deploy");
    let error = late.error.unwrap();
    assert!(error.contains("the answer is not ready"), "{error}");
    held.open();
    assert!(running.settle(LIMIT));
}

/// A `wait` that the request names, also zero, is the longest time for the first text too.
#[test]
fn a_named_wait_is_the_longest_time_for_the_first_text() {
    let live = folder_of(&[("deploy", Q)]);
    let mut setup = still(&live);
    setup.address.first_text = Duration::from_secs(6);
    let running = started(&live, setup);
    live.holds("deploy.md", "mds read");
    let held = live.checks.hold("deploy");
    let within = Duration::from_secs(3);

    for wait in [Duration::ZERO, Duration::from_secs(1)] {
        let (limits, answers) = (AskLimits::default(), [("q", "a")]);
        let began = Instant::now();
        let late = client::ask_page(&live.folder, "deploy", &answers, None, Some(wait), &limits);
        let took = began.elapsed();

        assert!(
            took >= wait && took < wait + within,
            "{wait:?} took {took:?}"
        );
        let late = late.unwrap();
        assert_eq!(late.shown, None);
        let error = late.error.unwrap();
        assert!(error.contains("the answer is not ready"), "{error}");
        // A wait of zero makes the answer on demand too: its compile starts.
        if wait.is_zero() {
            held.entered();
        }
    }
    held.open();
    assert!(running.settle(LIMIT));
}

#[test]
fn a_publisher_that_hangs_gives_an_answer_in_time() {
    let world = World::new();
    let (site, publisher) = published(&world, Q);
    let publisher = Arc::new(publisher);
    let own = site.folder.claim(Starter::Window).unwrap();
    let asks = Arc::clone(&publisher);
    let sources = Sources {
        published: publisher.published(),
        status: Box::new(|| Status {
            pages: Vec::new(),
            refused: Vec::new(),
            limit: None,
            kept: Vec::new(),
            add_to_ignore: Vec::new(),
            faults: Vec::new(),
            watching: Watching::On,
            gone: false,
            allow_net: false,
        }),
        answers: Box::new(move |page, answers, until| asks.ask_answer(page, answers, until)),
        guard: Arc::new(Checks::default()),
    };
    let limits = Limits {
        first_text: Duration::from_millis(300),
        ..Limits::default()
    };
    let server = Address::open(&site.folder, &own)
        .unwrap()
        .serve(sources, limits)
        .unwrap();
    // The publisher thread hangs in a write of its file page.
    let hung = site.writer.hold("deploy");
    site.template(
        "deploy",
        "---\nask:\n  q: text\n  r: text\n---\n{{ask.q}}\n",
    );
    publisher.files_changed(vec![site.path("_templates/deploy.mds")]);
    hung.entered();

    let limits = AskLimits::default();
    let late =
        client::ask_page(&site.folder, "deploy", &[("q", "a")], None, None, &limits).unwrap();

    assert_eq!(late.shown, None);
    assert!(late.error.unwrap().contains("the answer is not ready"));
    hung.open();
    settle(&publisher);
    server.stop();
}

#[test]
fn an_answer_that_ended_the_program_is_not_made_again_until_a_file_changes() {
    let world = World::new();
    let (site, publisher) = published(&world, Q);
    let held = site.checks.hold("deploy");
    let asked = take(&publisher, "deploy", &[("q", MARKER)]);
    held.entered();
    // The program dies now: its note stays.
    let notes: Vec<PathBuf> = world
        .state_files()
        .into_iter()
        .filter(|file| file.parent().and_then(Path::file_name) == Some("notes".as_ref()))
        .collect();
    assert_eq!(notes.len(), 1);
    let kept = fs::read(&notes[0]).unwrap();
    assert!(!String::from_utf8_lossy(&kept).contains(MARKER));
    let aside = world.temp.path().join("aside");
    fs::copy(&notes[0], &aside).unwrap();
    drop(asked);
    publisher.stop();
    fs::rename(&aside, &notes[0]).unwrap();

    let again = site.after_a_crash();
    let publisher = again.start(&["deploy"]);
    settle(&publisher);
    let (_blocked, text, error) = one(&publisher, "deploy", "a");

    assert!(error.unwrap().contains("The program stopped"));
    assert!(!text.contains("said a"), "{text}");
    assert_eq!(again.checks.of("deploy"), 0);
    again.template("deploy", "---\nask:\n  q: text\n---\nfreed {{ask.q}}\n");
    publisher.files_changed(vec![again.path("_templates/deploy.mds")]);
    settle(&publisher);
    let (_, text, _) = one(&publisher, "deploy", "a");
    assert!(text.contains("freed a"), "{text}");
}

// Windows does not move a folder that a program watches.
#[cfg(unix)]
#[test]
fn a_stop_of_a_moved_folder_names_no_answer_on_demand() {
    let (live, running) = running(&[("deploy", FREE)]);
    live.holds("deploy.md", "mds read");
    let sent = text_of(&ask(&live, "deploy", &[("who", "Ana")]));
    assert!(sent.text.contains("Hello Ana."), "{}", sent.text);
    let old = live.folder.path().to_owned();
    fs::rename(&old, old.with_file_name("moved")).unwrap();
    looked(&running);

    assert_eq!(running.stop(), ["deploy"]);
}

#[test]
fn an_answer_whose_compile_can_not_start_says_why_at_once() {
    let live = folder_of(&[("deploy", FREE)]);
    let held = live.checks.hold("deploy");
    let running = live.start_with(still(&live));
    held.entered();
    // A file takes the place of the folder of the notes, as a full disk stops a note.
    let notes = live
        .world
        .state_files()
        .into_iter()
        .find_map(|file| {
            let folder = file.parent()?;
            (folder.file_name() == Some("notes".as_ref())).then(|| folder.to_owned())
        })
        .unwrap();
    held.open();
    looked(&running);
    let away = notes.with_extension("away");
    fs::rename(&notes, &away).unwrap();
    fs::write(&notes, "").unwrap();

    let from = Instant::now();
    let answer = ask(&live, "deploy", &[("who", "Ana")]);

    // Far below the time that the first text of an answer is waited for.
    assert!(from.elapsed() < Duration::from_secs(4), "{answer:?}");
    assert!(answer.shown.is_none(), "{answer:?}");
    let error = answer.error.unwrap();
    assert!(
        error.contains("the note of a compile can not be written; mds tries again"),
        "{error}"
    );
    assert!(!error.contains("Ana"), "{error}");
    running.stop();
}
