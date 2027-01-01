//! The address of a live folder: a server on 127.0.0.1 that only reads. It gives a page
//! as its file holds it, lets a reader wait for a change, gives the status of the folder,
//! and refuses each request that is not from a program that read the state folder.
//!
//! Each refusal has a control: the same request without the fault. A rule of time is
//! proven by what the other side sees, never by a sleep.

mod support;

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use mds::list_sends_virtual_fs;
use mds_runtime::address::{
    Address, Limits, Server as AddressServer, Sources, ANSWER_TIME, FIRST_TEXT, HEADER_TIME,
    MAX_CONNECTIONS, MAX_REQUEST_BYTES, MAX_WAIT, MAX_WAITERS,
};
use mds_runtime::changes::Watching;
use mds_runtime::client::{self, AskError, AskLimits, Kind, PageAnswer, MAX_ANSWER_BYTES};
use mds_runtime::folder::{FolderError, Running, Setup, Status};
use mds_runtime::page::State;
use mds_runtime::publisher::Unanswered;
use mds_runtime::snapshot::{Files, PageView, Published, Shown, Snapshot};
use mds_runtime::state::{FolderLock, LiveFolder, Starter};
use mds_runtime::trust::{give, PersonAtTerminal};
use serde_json::Value;
use support::live::page;
use support::running::{until, Folder};
use support::site::{Checks, LIMIT};
use support::{reply, Server, World};

/// A version that no page has.
const OTHER_VERSION: &str = "0000";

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

/// A running folder with one page `a` that says `one` from a data file.
fn one_page_with(limits: Limits) -> (Folder, Running) {
    let live = Folder::new();
    live.template("a", "---\ndata:\n  d: ./d.json\n---\n{{d.n}}\n");
    live.put("_templates/d.json", r#"{"n": "one"}"#);
    let mut setup = still(&live);
    setup.address = limits;
    let running = live.start_with(setup);
    live.holds("a.md", "one");
    looked(&running);
    (live, running)
}

fn one_page() -> (Folder, Running) {
    one_page_with(Limits::default())
}

/// Give the data file another value, and look.
fn rewrite(live: &Folder, running: &Running, value: &str) {
    live.put("_templates/d.json", &format!(r#"{{"n": "{value}"}}"#));
    looked(running);
}

fn allow(live: &Folder, name: &str) {
    let files = Files::new(live.folder.path(), live.clock.clone());
    let entry = live.path(&format!("_templates/{name}.mds"));
    let seen = list_sends_virtual_fs(files.page(&entry).unwrap(), entry.to_str().unwrap(), None);
    let person = PersonAtTerminal::stated_by_the_caller();
    give(&live.folder, person, &seen.unwrap(), &[]).unwrap();
}

// ── The address file ────────────────────────────────────────────────────────

fn address_file(world: &World) -> PathBuf {
    let found = world
        .state_files()
        .into_iter()
        .find(|path| path.file_name().is_some_and(|name| name == "address.json"));
    found.expect("the folder has no address file")
}

/// The port and the random part, as the state folder keeps them.
fn address(world: &World) -> (u16, String) {
    let file: Value = serde_json::from_slice(&fs::read(address_file(world)).unwrap()).unwrap();
    let port = u16::try_from(file["port"].as_u64().unwrap()).unwrap();
    (port, file["secret"].as_str().unwrap().to_owned())
}

// ── A client of its own ─────────────────────────────────────────────────────

/// What came back. `status` 0: the connection was closed with no answer.
struct Got {
    status: u16,
    head: String,
    body: String,
}

impl Got {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

/// Read to the end of the connection.
#[track_caller]
fn finish(mut stream: TcpStream) -> Got {
    stream.set_read_timeout(Some(LIMIT)).unwrap();
    let mut all = Vec::new();
    if let Err(error) = stream.read_to_end(&mut all) {
        assert!(
            !matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
            "the server did not close the connection"
        );
    }
    let text = String::from_utf8(all).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split(' ')
        .nth(1)
        .map_or(0, |status| status.parse().unwrap());
    Got {
        status,
        head: head.to_owned(),
        body: body.to_owned(),
    }
}

fn connect(port: u16) -> TcpStream {
    TcpStream::connect(("127.0.0.1", port)).unwrap()
}

/// Send `request`, and give the open connection.
fn open(port: u16, request: &str) -> TcpStream {
    let mut stream = connect(port);
    // A server that refuses early can close before all bytes are sent.
    let _ = stream.write_all(request.as_bytes());
    stream
}

#[track_caller]
fn send(port: u16, request: &str) -> Got {
    finish(open(port, request))
}

/// A request with the line `line` and the headers `headers`.
fn request(line: &str, headers: &[&str]) -> String {
    let headers: String = headers.iter().map(|h| format!("{h}\r\n")).collect();
    format!("{line}\r\n{headers}\r\n")
}

/// The right request for `path`, which begins with `/`, below the random part.
fn right(port: u16, secret: &str, path: &str) -> String {
    let host = format!("Host: 127.0.0.1:{port}");
    request(&format!("GET /{secret}{path} HTTP/1.1"), &[&host])
}

#[track_caller]
fn get(world: &World, path: &str) -> Got {
    let (port, secret) = address(world);
    send(port, &right(port, &secret, path))
}

/// The page `name`, which the address has.
#[track_caller]
fn page_of(world: &World, name: &str) -> Value {
    let got = get(world, &format!("/page/{name}"));
    assert_eq!(got.status, 200, "{}", got.head);
    got.json()
}

/// The text of the page `name` at the address.
#[track_caller]
fn text_of(world: &World, name: &str) -> String {
    page_of(world, name)["shown"]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A request that waits for `name` to be other than it is now.
#[track_caller]
fn waiter(world: &World, name: &str) -> TcpStream {
    let version = page_of(world, name)["shown"]["version"]
        .as_str()
        .unwrap()
        .to_owned();
    let (port, secret) = address(world);
    let path = format!("/page/{name}?seen={version}&wait=60");
    open(port, &right(port, &secret, &path))
}

/// Whether nothing came yet on a connection that is open.
fn has_no_answer(stream: &TcpStream) -> bool {
    stream.set_nonblocking(true).unwrap();
    let mut byte = [0];
    let got = stream.peek(&mut byte);
    stream.set_nonblocking(false).unwrap();
    matches!(got, Err(error) if error.kind() == ErrorKind::WouldBlock)
}

// ── A server alone ──────────────────────────────────────────────────────────

/// A server with pages that a test makes, and no publisher.
struct Alone {
    published: Arc<Published>,
    world: World,
    server: AddressServer,
    checks: Arc<Checks>,
    /// The next question for the status panics.
    fails: Arc<AtomicBool>,
    _own: FolderLock,
}

fn view(name: &str, text: &str) -> PageView {
    PageView {
        name: name.to_owned(),
        shown: Some(Shown {
            text: text.into(),
            state: State::NeedsYes { kept: None },
            end: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_900_000_000)),
            version: "ab".repeat(32),
            revision: 7,
        }),
        error: None,
        no_file: None,
        of_list: None,
        asks: None,
    }
}

fn no_status(fails: &Arc<AtomicBool>) -> Box<dyn Fn() -> Status + Send + Sync> {
    let fails = Arc::clone(fails);
    Box::new(move || {
        assert!(!fails.swap(false, Ordering::SeqCst), "the test panics here");
        Status {
            pages: Vec::new(),
            refused: Vec::new(),
            limit: None,
            kept: Vec::new(),
            add_to_ignore: Vec::new(),
            faults: Vec::new(),
            watching: Watching::On,
            gone: false,
            allow_net: false,
        }
    })
}

fn alone(limits: Limits, pages: Vec<PageView>) -> Alone {
    let alone = alone_unlisted(limits);
    alone.published.switch(Snapshot::new(1, None, pages));
    alone
}

/// A server before the first list of pages.
fn alone_unlisted(limits: Limits) -> Alone {
    let world = World::new();
    let folder = world.folder("notes");
    let own = folder.claim(Starter::Window).unwrap();
    let published = Arc::new(Published::new());
    let checks = Arc::new(Checks::default());
    let fails = Arc::new(AtomicBool::new(false));
    let sources = Sources {
        published: Arc::clone(&published),
        status: no_status(&fails),
        answers: Box::new(|_, _, _| Err(Unanswered::Stopped)),
        guard: checks.clone(),
    };
    let server = Address::open(&folder, &own)
        .unwrap()
        .serve(sources, limits)
        .unwrap();
    Alone {
        published,
        world,
        server,
        checks,
        fails,
        _own: own,
    }
}

// ── The right request ───────────────────────────────────────────────────────

#[test]
fn the_limits_are_the_stated_numbers() {
    assert_eq!(MAX_CONNECTIONS, 64);
    assert_eq!(MAX_WAITERS, 32);
    assert_eq!(MAX_REQUEST_BYTES, 8 * 1024);
    assert_eq!(HEADER_TIME, Duration::from_secs(5));
    assert_eq!(MAX_WAIT, Duration::from_secs(60));
    assert_eq!(ANSWER_TIME, Duration::from_secs(10));
    assert_eq!(FIRST_TEXT, Duration::from_secs(8));
    let limits = Limits {
        connections: MAX_CONNECTIONS,
        waiters: MAX_WAITERS,
        request_bytes: MAX_REQUEST_BYTES,
        header_time: HEADER_TIME,
        wait: MAX_WAIT,
        answer_time: ANSWER_TIME,
        first_text: FIRST_TEXT,
    };
    assert_eq!(Limits::default(), limits);
}

#[test]
fn a_get_gives_the_page_and_a_head_gives_the_same_head_with_no_body() {
    let (live, _running) = one_page();
    let (port, secret) = address(&live.world);

    let got = get(&live.world, "/page/a");

    assert_eq!(got.status, 200, "{}", got.head);
    let page = got.json();
    assert_eq!(page["program"], env!("CARGO_PKG_VERSION"));
    assert_eq!(page["page"], "a");
    assert_eq!(page["shown"]["state"], "now");
    assert_eq!(page["shown"]["end"], Value::Null);
    assert_eq!(page["shown"]["version"].as_str().unwrap().len(), 64);
    assert!(page["shown"]["revision"].as_u64().unwrap() > 0);
    assert_eq!(page["shown"]["questions"], serde_json::json!([]));
    assert_eq!(page["error"], Value::Null);
    assert_eq!(page["shown"]["text"], live.read("a.md").unwrap());
    for header in [
        "Connection: close",
        "Cache-Control: no-store",
        "X-Content-Type-Options: nosniff",
        "Content-Type: application/json",
        &format!("Content-Length: {}", got.body.len()),
    ] {
        assert!(got.head.contains(header), "no {header:?} in {}", got.head);
    }

    let host = format!("Host: 127.0.0.1:{port}");
    let head = send(
        port,
        &request(&format!("HEAD /{secret}/page/a HTTP/1.0"), &[&host]),
    );
    assert_eq!(head.status, 200);
    assert_eq!(head.head, got.head);
    assert_eq!(head.body, "");
}

#[test]
fn each_fault_of_a_request_is_refused_with_its_code() {
    let (live, _running) = one_page();
    let (port, secret) = address(&live.world);
    let host = format!("Host: 127.0.0.1:{port}");
    let host = host.as_str();
    let line = format!("GET /{secret}/page/a HTTP/1.1");
    let line = line.as_str();
    let other: String = secret.chars().rev().collect();
    assert_ne!(other, secret);
    let at = |path: &str| format!("GET /{secret}{path} HTTP/1.1");

    // The control of each row: the request with no fault.
    assert_eq!(send(port, &request(line, &[host])).status, 200);
    let zero = request(line, &[host, "Content-Length: 0"]);
    assert_eq!(send(port, &zero).status, 200);
    assert_eq!(send(port, &request(&at("/status"), &[host])).status, 200);

    let localhost = format!("Host: localhost:{port}");
    let other_port = format!("Host: 127.0.0.1:{}", port.wrapping_add(1));
    let rows: Vec<(&str, u16, String)> = vec![
        ("no Host", 400, request(line, &[])),
        ("two Host", 400, request(line, &[host, host])),
        ("localhost", 403, request(line, &[&localhost])),
        ("another port", 403, request(line, &[&other_port])),
        ("no port", 403, request(line, &["Host: 127.0.0.1"])),
        ("an Origin", 403, request(line, &[host, "Origin: null"])),
        (
            "origin in small letters",
            403,
            request(line, &[host, "origin: http://a.test"]),
        ),
        (
            "Sec-Fetch-Site",
            403,
            request(line, &[host, "Sec-Fetch-Site: none"]),
        ),
        (
            "sec-fetch-mode",
            403,
            request(line, &[host, "sec-fetch-mode: cors"]),
        ),
        ("POST", 405, request(&line.replace("GET", "POST"), &[host])),
        ("PUT", 405, request(&line.replace("GET", "PUT"), &[host])),
        (
            "a body",
            400,
            request(line, &[host, "Content-Length: 5"]) + "hello",
        ),
        (
            "two lengths",
            400,
            request(line, &[host, "Content-Length: 0", "Content-Length: 0"]),
        ),
        (
            "a chunked body",
            400,
            request(line, &[host, "Transfer-Encoding: chunked"]),
        ),
        (
            "HTTP/2.0",
            400,
            request(&line.replace("1.1", "2.0"), &[host]),
        ),
        ("a folded line", 400, request(line, &[host, " folded"])),
        (
            "a space before the colon",
            400,
            request(line, &[host, "Accept : */*"]),
        ),
        (
            "a bare line feed",
            400,
            request(line, &[host, "Accept: a\nOrigin: b"]),
        ),
        (
            "a bad percent code",
            400,
            request(&at("/page/%zz"), &[host]),
        ),
        (
            "a short percent code",
            400,
            request(&at("/page/a%2"), &[host]),
        ),
        (
            "a name that is not UTF-8",
            400,
            request(&at("/page/%ff"), &[host]),
        ),
        (
            "an unknown query",
            400,
            request(&at("/page/a?other=1"), &[host]),
        ),
        (
            "a key two times",
            400,
            request(&at("/page/a?wait=0&wait=0"), &[host]),
        ),
        (
            "a key with no value",
            400,
            request(&at("/page/a?wait"), &[host]),
        ),
        (
            "an empty pair",
            400,
            request(&at("/page/a?wait=0&"), &[host]),
        ),
        (
            "a wait that is no number",
            400,
            request(&at("/page/a?wait=-1"), &[host]),
        ),
        (
            "a query of the status",
            400,
            request(&at("/status?wait=1"), &[host]),
        ),
    ];
    for (fault, code, text) in rows {
        let got = send(port, &text);
        assert_eq!(got.status, code, "{fault}: {}", got.head);
        assert_eq!(got.body, "", "{fault}");
        assert!(got.head.contains("Content-Length: 0"), "{fault}");
        assert!(got.head.contains("Cache-Control: no-store"), "{fault}");
        assert!(got.head.contains("Connection: close"), "{fault}");
    }

    for path in [
        "/page/none",
        "/page/",
        "/page/a/b",
        "/other",
        "",
        "/status/x",
    ] {
        let got = send(port, &request(&at(path), &[host]));
        assert_eq!(got.status, 404, "{path}");
        assert_eq!(got.json()["error"], "no_such_page", "{path}");
    }

    // Without the random part each request gets the same empty answer.
    let wrong = format!("GET /{other}/page/a HTTP/1.1");
    let shorter = format!("GET /{}/page/a HTTP/1.1", &secret[1..]);
    let longer = format!("GET /{secret}0/page/a HTTP/1.1");
    let rows: Vec<String> = vec![
        request(&wrong, &[host]),
        request(&shorter, &[host]),
        request(&longer, &[host]),
        request("GET / HTTP/1.1", &[host]),
        request("GET /page/a HTTP/1.1", &[host]),
        request(&wrong.replace("GET", "POST"), &[]),
        request(&wrong, &["Origin: null", "Content-Length: 5"]),
        request(&wrong.replace("HTTP/1.1", "HTTP/9"), &[host]),
        request("nothing", &[]),
    ];
    for text in rows {
        let got = send(port, &text);
        assert_eq!((got.status, got.body.as_str()), (404, ""), "{text:?}");
    }
}

#[test]
fn the_name_of_a_page_is_percent_decoded() {
    let live = Folder::new();
    live.template("ops/to do", "x\n");
    let running = live.start_with(still(&live));
    live.holds("ops/to do.md", "x\n");
    looked(&running);

    let got = get(&live.world, "/page/ops%2Fto%20do");

    assert_eq!(got.status, 200, "{}", got.head);
    assert_eq!(got.json()["page"], "ops/to do");
}

#[test]
fn the_status_gives_the_folder_and_the_state_of_each_page() {
    let live = Folder::new();
    live.template("good", "x\n");
    live.template("bad", "@if nothing:\ny\n");
    // No page name, and still a file name on Windows.
    live.template("Not a page!", "z\n");
    let running = live.start_with(still(&live));
    live.holds("good.md", "x\n");
    live.holds("bad.md", "has an error");
    looked(&running);

    let got = get(&live.world, "/status");

    assert_eq!(got.status, 200, "{}", got.head);
    let status = got.json();
    assert_eq!(status["program"], env!("CARGO_PKG_VERSION"));
    assert!(status["revision"].as_u64().unwrap() > 0);
    let pages = status["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 2, "{status}");
    assert_eq!(pages[0]["page"], "bad");
    assert_eq!(pages[0]["template"], "_templates/bad.mds");
    assert_eq!(pages[0]["state"], "error");
    assert!(pages[0]["error"].as_str().is_some(), "{status}");
    assert_eq!(pages[1]["page"], "good");
    assert_eq!(pages[1]["state"], "now");
    assert_eq!(pages[1]["error"], Value::Null);
    assert_eq!(status["refused"][0]["name"], "Not a page!");
    assert!(status["watching_off"].is_string(), "{status}");
    assert_eq!(status["gone"], false);
    assert_eq!(status["kept"], serde_json::json!([]));
}

#[test]
fn a_page_that_was_never_written_has_no_text() {
    let alone = alone(
        Limits::default(),
        vec![PageView {
            name: "a".to_owned(),
            shown: None,
            error: Some("why".to_owned()),
            no_file: None,
            of_list: None,
            asks: None,
        }],
    );

    let got = get(&alone.world, "/page/a");

    assert_eq!(got.status, 200);
    assert_eq!(got.json()["shown"], Value::Null);
    assert_eq!(got.json()["error"], "why");
}

#[test]
fn a_request_before_the_first_list_waits_for_it() {
    let alone = alone_unlisted(Limits::default());
    let (port, secret) = address(&alone.world);
    let mut early = open(port, &right(port, &secret, "/page/a"));
    early
        .set_read_timeout(Some(Duration::from_millis(300)))
        .unwrap();
    // No answer yet: no page is known to be missing.
    let read = early.read(&mut [0; 16]);
    assert!(read.is_err(), "{read:?}");

    alone
        .published
        .switch(Snapshot::new(1, None, vec![view("a", "a\n")]));

    assert_eq!(finish(early).status, 200);
}

// ── The text of the file ────────────────────────────────────────────────────

#[test]
fn the_address_gives_the_text_of_the_file_for_each_state() {
    let live = Folder::new();
    let down = Server::replying(reply("500 Internal Server Error", &[], ""));
    let entry = |server: &Server| format!("g: {{url: '{}', cache: 1h}}", server.url("/g"));
    let gone = Arc::new(AtomicBool::new(false));
    let failing = Arc::clone(&gone);
    let kept = Server::scripted(move |_| {
        if failing.load(Ordering::SeqCst) {
            reply("500 Internal Server Error", &[], "")
        } else {
            let headers = [("content-type", "application/json")];
            reply("200 OK", &headers, r#"{"id":"1"}"#)
        }
    });
    live.template("old", &page(&[entry(&kept)], "id {{g.id}}"));
    live.template("now", "---\ndata:\n  d: ./d.json\n---\n{{d.n}}\n");
    live.put("_templates/d.json", r#"{"n": "one"}"#);
    live.template("silent", &page(&[entry(&down)], "id {{g.id}}"));
    live.template("closed", &page(&[entry(&Server::start())], "id {{g.id}}"));
    live.template(
        "asks",
        "---\nask:\n  service: [billing]\n  env: [prod]\n---\n{{ask.service}} {{ask.env}}\n",
    );
    live.template("broken", "@if nothing:\ny\n");
    allow(&live, "silent");
    allow(&live, "old");
    let running = live.start_with(still(&live));
    // The source answers, then fails, and the clock passes the end of its value.
    live.holds("old.md", "id 1");
    assert!(running.settle(LIMIT));
    gone.store(true, Ordering::SeqCst);
    live.clock.pass(2 * 3600);
    assert!(running.look_now(LIMIT));

    let rows = [
        ("now", "now", "one"),
        ("old", "old", "OLD:"),
        ("silent", "no_answer", "No answer now."),
        ("closed", "needs_yes", "waits for a yes"),
        ("asks", "needs_value", "mds read"),
        ("broken", "error", "has an error"),
    ];
    for (name, state, part) in rows {
        live.holds(&format!("{name}.md"), part);
        assert!(running.settle(LIMIT));
        let page = page_of(&live.world, name);
        assert_eq!(page["shown"]["state"], state, "{name}");
        assert_eq!(
            page["shown"]["text"],
            live.read(&format!("{name}.md")).unwrap(),
            "{name}"
        );
        let questions = if state == "needs_value" {
            serde_json::json!(["service", "env"])
        } else {
            serde_json::json!([])
        };
        let asked = page["shown"]["questions"].as_array().unwrap().iter();
        let asked: Vec<&serde_json::Value> = asked.map(|question| &question["name"]).collect();
        assert_eq!(serde_json::json!(asked), questions, "{name}");
    }

    // A stopped page is read by the reader that waits for it.
    let waits = waiter(&live.world, "now");
    until("the reader does not wait", || {
        (running.address_load().waiting == 1).then_some(())
    });
    running.stop();
    let got = finish(waits);
    assert_eq!(got.status, 200, "{}", got.head);
    let page = got.json();
    assert_eq!(page["shown"]["state"], "stopped");
    let file = live.read("now.md").unwrap();
    assert!(file.contains("NOT LIVE since"), "{file}");
    assert_eq!(page["shown"]["text"], file);
}

#[test]
fn a_page_that_decides_has_its_end_in_utc() {
    let live = Folder::new();
    let server = Server::start();
    let entry = format!("g: {{url: '{}', cache: 1h}}", server.url("/g"));
    live.template("d", &page(&[entry], "@if g.id == \"1\":\nopen\n@end\n"));
    allow(&live, "d");
    let running = live.start_with(still(&live));
    let file = live.holds("d.md", "Valid until");
    assert!(running.settle(LIMIT));

    let page = page_of(&live.world, "d");

    let end = page["shown"]["end"].as_str().unwrap();
    assert!(end.ends_with('Z') && end.len() == 20, "{end}");
    assert!(file.contains(&format!("Valid until {end}")), "{file}");
}

#[test]
fn an_older_revision_never_comes_back_at_the_address() {
    let live = Folder::new();
    let deciding = "---\ndata:\n  d: ./d.json\n---\n@if d.n != \"\":\n{{d.n}}\n@end\n";
    live.template("a", deciding);
    live.put("_templates/d.json", r#"{"n": "one"}"#);
    let running = live.start_with(still(&live));
    live.holds("a.md", "one");
    assert!(running.settle(LIMIT));

    let older = live.checks.hold_after("a");
    live.put("_templates/d.json", r#"{"n": "two"}"#);
    assert!(running.look_now(LIMIT));
    older.entered();
    // The clock reads the files again in a newer round, beside the older one.
    live.put("_templates/d.json", r#"{"n": "three"}"#);
    live.clock.pass(8 * 60);
    assert!(running.look_now(LIMIT));
    live.holds("a.md", "three");
    until("the newer page is not at the address", || {
        let got = get(&live.world, "/page/a");
        (got.status == 200 && got.body.contains("three")).then_some(())
    });
    let newer = page_of(&live.world, "a")["shown"]["revision"].clone();
    older.open();
    assert!(running.settle(LIMIT));

    let page = page_of(&live.world, "a");
    assert_eq!(page["shown"]["revision"], newer);
    assert_eq!(page["shown"]["text"], live.read("a.md").unwrap());
    assert!(page["shown"]["text"].as_str().unwrap().contains("three"));
}

#[test]
fn a_reader_that_waits_wakes_and_reads_the_text_of_the_file() {
    let (live, running) = one_page();
    let waits = waiter(&live.world, "a");
    until("the reader does not wait", || {
        (running.address_load().waiting == 1).then_some(())
    });
    assert!(has_no_answer(&waits));

    rewrite(&live, &running, "two");

    let got = finish(waits);
    assert_eq!(got.status, 200, "{}", got.head);
    let text = got.json()["shown"]["text"].as_str().unwrap().to_owned();
    assert!(text.contains("two"), "{text}");
    assert_eq!(text, live.read("a.md").unwrap());
}

#[test]
fn a_data_file_that_changes_gives_the_old_or_the_new_text_as_the_file_does() {
    let (live, running) = one_page();
    let compile = live.checks.hold("a");
    live.put("_templates/d.json", r#"{"n": "two"}"#);
    assert!(running.look_now(LIMIT));
    compile.entered();

    let old = text_of(&live.world, "a");
    assert!(old.contains("one"), "{old}");
    assert_eq!(old, live.read("a.md").unwrap());
    compile.open();
    assert!(running.settle(LIMIT));

    let new = text_of(&live.world, "a");
    assert!(new.contains("two"), "{new}");
    assert_eq!(new, live.read("a.md").unwrap());
}

// ── The wait ────────────────────────────────────────────────────────────────

#[test]
fn a_wait_for_another_version_answers_at_once_and_a_long_wait_is_cut() {
    let (live, running) = one_page_with(Limits {
        wait: Duration::from_millis(600),
        ..Limits::default()
    });

    let other = get(
        &live.world,
        &format!("/page/a?seen={OTHER_VERSION}&wait=60"),
    );
    assert_eq!(other.status, 200);
    assert_eq!(running.address_load().waiting, 0);

    let version = other.json()["shown"]["version"].clone();
    let began = Instant::now();
    let path = format!("/page/a?seen={}&wait=3600", version.as_str().unwrap());
    // With no cut, the client of this test gives up first.
    let same = get(&live.world, &path);

    assert_eq!(same.status, 200, "{}", same.head);
    assert_eq!(same.json()["shown"]["version"], version);
    assert!(began.elapsed() >= Duration::from_millis(600));
}

#[test]
fn a_wait_for_a_page_that_goes_ends_with_no_such_page() {
    let (live, running) = one_page();
    live.template("b", "b\n");
    looked(&running);
    live.holds("b.md", "b\n");
    let waits = waiter(&live.world, "b");
    until("the reader does not wait", || {
        (running.address_load().waiting == 1).then_some(())
    });

    fs::remove_file(live.path("_templates/b.mds")).unwrap();
    looked(&running);
    live.clock.pass(2);
    looked(&running);

    let got = finish(waits);
    assert_eq!(got.status, 404, "{}", got.head);
}

#[test]
fn reader_33_gets_503_and_the_32_before_it_wait_on() {
    let (live, running) = one_page();
    let waiting: Vec<TcpStream> = (0..MAX_WAITERS).map(|_| waiter(&live.world, "a")).collect();
    until("32 readers do not wait", || {
        (running.address_load().waiting == MAX_WAITERS).then_some(())
    });
    let (port, secret) = address(&live.world);
    let version = page_of(&live.world, "a")["shown"]["version"].clone();
    let path = format!("/page/a?seen={}&wait=60", version.as_str().unwrap());

    let refused = send(port, &right(port, &secret, &path));

    assert_eq!(refused.status, 503, "{}", refused.head);
    assert_eq!(running.address_load().waiting, MAX_WAITERS);
    assert!(waiting.iter().all(has_no_answer));
    // A request that does not wait needs no place.
    assert_eq!(get(&live.world, "/page/a").status, 200);
    let other = get(
        &live.world,
        &format!("/page/a?seen={OTHER_VERSION}&wait=60"),
    );
    assert_eq!(other.status, 200);

    rewrite(&live, &running, "two");
    for stream in waiting {
        let got = finish(stream);
        assert_eq!(got.status, 200);
        assert!(got.body.contains("two"), "{}", got.body);
    }
    until("the places stay taken", || {
        (running.address_load().waiting == 0).then_some(())
    });
}

#[test]
fn a_reader_that_goes_away_frees_its_place() {
    let (live, running) = one_page_with(Limits {
        waiters: 1,
        ..Limits::default()
    });
    let gone = waiter(&live.world, "a");
    until("the reader does not wait", || {
        (running.address_load().waiting == 1).then_some(())
    });

    let began = Instant::now();
    drop(gone);
    until("the place stays taken", || {
        (running.address_load().waiting == 0).then_some(())
    });

    // The wait itself is 60 seconds.
    assert!(began.elapsed() < Duration::from_secs(5));
    let waits = waiter(&live.world, "a");
    until("the next reader does not wait", || {
        (running.address_load().waiting == 1).then_some(())
    });
    rewrite(&live, &running, "two");
    assert_eq!(finish(waits).status, 200);
}

// ── Connections that misbehave ──────────────────────────────────────────────

#[test]
fn connection_65_is_closed_and_a_normal_request_then_gets_its_answer() {
    let (live, running) = one_page();
    let (port, secret) = address(&live.world);
    until("a connection of the start stays", || {
        (running.address_load().connections == 0).then_some(())
    });
    let idle: Vec<TcpStream> = (0..MAX_CONNECTIONS - 1).map(|_| connect(port)).collect();
    // Connection 64 is served.
    assert_eq!(send(port, &right(port, &secret, "/page/a")).status, 200);
    until("the served connection stays", || {
        (running.address_load().connections == MAX_CONNECTIONS - 1).then_some(())
    });
    let last = connect(port);
    until("64 connections are not open", || {
        (running.address_load().connections == MAX_CONNECTIONS).then_some(())
    });

    let began = Instant::now();
    let refused = finish(connect(port));

    assert_eq!(refused.status, 0, "{}", refused.head);
    // Well before the time of a header ends.
    assert!(began.elapsed() < HEADER_TIME / 2);
    drop((idle, last));
    until("the connections stay", || {
        (running.address_load().connections == 0).then_some(())
    });
    assert_eq!(get(&live.world, "/page/a").status, 200);
}

#[test]
fn a_header_that_comes_slowly_is_closed_at_its_time() {
    let (live, _running) = one_page_with(Limits {
        header_time: Duration::from_secs(1),
        ..Limits::default()
    });
    let (port, secret) = address(&live.world);
    let text = right(port, &secret, "/page/a");
    // The control: all bytes at once.
    assert_eq!(send(port, &text).status, 200);

    let mut slow = connect(port);
    slow.set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    // One byte each 100 ms never ends the header in the time of this loop, and each read
    // of the server is in time.
    let mut closed = false;
    for byte in text.as_bytes().iter().take(60) {
        if slow.write_all(&[*byte]).is_err() {
            closed = true;
            break;
        }
        match slow.read(&mut [0; 16]) {
            Ok(0) => closed = true,
            Ok(_) => panic!("an answer came for a header that did not end"),
            Err(error) => {
                closed = !matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut);
            }
        }
        if closed {
            break;
        }
    }

    assert!(closed, "the slow connection stays open");
    assert_eq!(send(port, &text).status, 200);
}

#[test]
fn a_request_over_8_kib_is_refused() {
    let (live, _running) = one_page();
    let (port, secret) = address(&live.world);
    let host = format!("Host: 127.0.0.1:{port}");
    let line = format!("GET /{secret}/page/a HTTP/1.1");
    let of = |length: usize| {
        let bare = request(&line, &[&host, "X-Fill: "]).len();
        let fill = format!("X-Fill: {}", "a".repeat(length - bare));
        let text = request(&line, &[&host, &fill]);
        assert_eq!(text.len(), length);
        text
    };

    assert_eq!(send(port, &of(MAX_REQUEST_BYTES)).status, 200);
    assert_eq!(send(port, &of(MAX_REQUEST_BYTES + 1)).status, 431);
    // Without the random part it is the empty 404, also with no end of the line.
    let endless = format!("GET /{}", "a".repeat(MAX_REQUEST_BYTES * 4));
    assert!(matches!(send(port, &endless).status, 404 | 0));
    let wrong = of(MAX_REQUEST_BYTES + 1).replace(&secret, &"0".repeat(secret.len()));
    assert_eq!(send(port, &wrong).status, 404);
    assert_eq!(get(&live.world, "/page/a").status, 200);
}

#[test]
fn a_reader_that_never_reads_is_closed_at_the_time_of_an_answer() {
    let alone = alone(
        Limits {
            connections: 1,
            answer_time: Duration::from_millis(500),
            ..Limits::default()
        },
        vec![view("big", &"x".repeat(32 * 1024 * 1024)), view("a", "a\n")],
    );
    let (port, secret) = address(&alone.world);
    let never = open(port, &right(port, &secret, "/page/big"));
    until("the answer does not start", || {
        (alone.server.load().connections == 1 && !has_no_answer(&never)).then_some(())
    });

    until("the reader that never reads keeps its place", || {
        (alone.server.load().connections == 0).then_some(())
    });

    assert_eq!(get(&alone.world, "/page/a").status, 200);
    drop(never);
}

#[test]
fn a_panic_ends_its_connection_alone() {
    let alone = alone(Limits::default(), vec![view("a", "a\n")]);
    alone.fails.store(true, Ordering::SeqCst);

    let got = get(&alone.world, "/status");

    assert_eq!(got.status, 0, "{}", got.head);
    // The catch of the host is around each connection.
    assert!(alone.checks.of("") > 0);
    assert_eq!(get(&alone.world, "/status").status, 200);
    assert_eq!(get(&alone.world, "/page/a").status, 200);
    until("a connection stays", || {
        (alone.server.load().connections == 0).then_some(())
    });
}

// ── The stop ────────────────────────────────────────────────────────────────

#[test]
fn a_stop_wakes_each_reader_and_ends_also_with_slow_clients() {
    let live = Folder::new();
    live.template("a", "a\n");
    live.template("big", &format!("{}\n", "x".repeat(4 * 1024 * 1024)));
    let running = live.start_with(still(&live));
    live.holds("a.md", "a\n");
    live.holds("big.md", "xxxx");
    looked(&running);
    let (port, secret) = address(&live.world);
    let waiting: Vec<TcpStream> = (0..3).map(|_| waiter(&live.world, "a")).collect();
    let never = open(port, &right(port, &secret, "/page/big"));
    let mut slow = connect(port);
    slow.write_all(b"GET /").unwrap();
    until("the clients are not all there", || {
        let load = running.address_load();
        (load.waiting == 3 && load.connections == 5 && !has_no_answer(&never)).then_some(())
    });

    let began = Instant::now();
    running.stop();

    // Far below the time of a wait, and of an answer.
    assert!(began.elapsed() < Duration::from_secs(8));
    assert_eq!(running.address_load().connections, 0);
    assert_eq!(running.address_load().waiting, 0);
    for stream in waiting {
        let got = finish(stream);
        assert_eq!(got.status, 200, "{}", got.head);
        assert_eq!(got.json()["shown"]["state"], "stopped");
    }
    assert_eq!(finish(slow).status, 0);
    let refused = TcpStream::connect(("127.0.0.1", port));
    assert!(refused.is_err(), "the port still takes a connection");
    running.stop();
    drop(never);
}

// ── The port and the random part ────────────────────────────────────────────

#[test]
fn a_restart_keeps_the_port_and_the_random_part() {
    let (live, running) = one_page();
    let first = address(&live.world);
    assert_eq!(first.1.len(), 64);
    assert!(first.1.bytes().all(|b| b.is_ascii_hexdigit()));
    drop(running);

    let _running = live.start_with(still(&live));

    assert_eq!(address(&live.world), first);
    assert_eq!(get(&live.world, "/page/a").status, 200);
}

#[cfg(unix)]
#[test]
fn the_address_file_is_for_its_owner_alone() {
    use std::os::unix::fs::PermissionsExt;
    let (live, _running) = one_page();
    let mode = fs::metadata(address_file(&live.world))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_taken_port_changes_the_port_and_the_random_part() {
    let (live, running) = one_page();
    let first = address(&live.world);
    drop(running);
    let taken = TcpListener::bind(("127.0.0.1", first.0)).unwrap();

    let _running = live.start_with(still(&live));

    let next = address(&live.world);
    assert_ne!(next.0, first.0);
    assert_ne!(next.1, first.1);
    assert_eq!(get(&live.world, "/page/a").status, 200);
    drop(taken);
}

/// Stop, let `damage` change the address file, start again, and give both addresses.
#[track_caller]
fn restarted_after(damage: impl FnOnce(&PathBuf)) {
    let (live, running) = one_page();
    let first = address(&live.world);
    drop(running);
    damage(&address_file(&live.world));

    let _running = live.start_with(still(&live));

    let next = address(&live.world);
    assert_ne!(next.1, first.1);
    assert_eq!(get(&live.world, "/page/a").status, 200);
}

#[test]
fn a_damaged_address_file_changes_both() {
    restarted_after(|file| fs::write(file, "{").unwrap());
    restarted_after(|file| {
        let text = fs::read_to_string(file).unwrap();
        fs::write(file, text.replace("\"version\":1", "\"version\":2")).unwrap();
    });
    restarted_after(|file| {
        let text = fs::read_to_string(file).unwrap();
        fs::write(file, text.replace('{', "{\"more\":1,")).unwrap();
    });
    // A random part that is too short to be one.
    restarted_after(|file| {
        let text = fs::read_to_string(file).unwrap();
        let secret = serde_json::from_str::<Value>(&text).unwrap()["secret"]
            .as_str()
            .unwrap()
            .to_owned();
        fs::write(file, text.replace(&secret, "abcd")).unwrap();
    });
    restarted_after(|file| fs::write(file, " ".repeat(5000)).unwrap());
}

#[cfg(unix)]
#[test]
fn an_address_file_that_others_can_read_changes_both() {
    use std::os::unix::fs::PermissionsExt;
    restarted_after(|file| {
        fs::set_permissions(file, fs::Permissions::from_mode(0o644)).unwrap();
    });
}

#[test]
fn the_port_of_the_address_is_refused_as_a_source() {
    let (live, running) = one_page();
    let (port, _) = address(&live.world);
    let other = Server::start();
    let entry = |port: u16| format!("g: {{url: 'http://127.0.0.1:{port}/g', cache: 1h}}");
    live.template("own", &page(&[entry(port)], "id {{g.id}}"));
    live.template("far", &page(&[entry(other.port)], "id {{g.id}}"));
    allow(&live, "own");
    allow(&live, "far");
    drop(running);

    let running = live.start_with(still(&live));

    live.holds("far.md", "id 1");
    live.holds("own.md", "No answer now.");
    assert!(running.settle(LIMIT));
    let error = page_of(&live.world, "own")["error"].clone();
    let error = error.as_str().unwrap();
    assert!(error.contains("the address of this program"), "{error}");
}

#[test]
fn a_folder_with_no_address_does_not_start_and_makes_no_page() {
    let (live, running) = one_page();
    let file = address_file(&live.world);
    drop(running);
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    fs::remove_file(live.path("a.md")).unwrap();
    fs::remove_file(live.path("LIVE.md")).unwrap();

    let failed = live.try_start(still(&live));

    let Err(why) = failed else {
        panic!("the folder started");
    };
    assert!(matches!(why, FolderError::Address(_)), "{why:?}");
    assert!(why.to_string().contains("address"), "{why}");
    assert!(!live.exists("a.md"));
    assert!(!live.exists("LIVE.md"));
    // The control: with the folder gone, the start works.
    fs::remove_dir(&file).unwrap();
    let _running = live.start_with(still(&live));
    live.holds("a.md", "one");
}

// ── The client ──────────────────────────────────────────────────────────────

/// The limits of a test whose program does not answer.
fn short() -> AskLimits {
    AskLimits {
        read: Duration::from_millis(500),
        ..AskLimits::default()
    }
}

#[test]
fn the_client_reads_a_page_waits_for_it_and_reads_the_status() {
    let (live, running) = one_page();
    let limits = AskLimits::default();
    live.template("ops/to do", "x\n");
    looked(&running);
    live.holds("ops/to do.md", "x\n");

    let page = client::page(&live.folder, "a", &limits).unwrap();

    assert_eq!(page.program, env!("CARGO_PKG_VERSION"));
    let shown = page.shown.unwrap();
    assert_eq!(shown.state, Kind::Now);
    assert_eq!(shown.text, live.read("a.md").unwrap());
    let other = client::page(&live.folder, "ops/to do", &limits).unwrap();
    assert_eq!(other.page, "ops/to do");

    let (folder, seen) = (Arc::clone(&live.folder), shown.version.clone());
    let waits = thread::spawn(move || {
        client::wait_page(&folder, "a", Some(&seen), MAX_WAIT, &AskLimits::default())
    });
    until("the reader does not wait", || {
        (running.address_load().waiting == 1).then_some(())
    });
    rewrite(&live, &running, "two");
    let changed = waits.join().unwrap().unwrap().shown.unwrap();
    assert_ne!(changed.version, shown.version);
    assert_eq!(changed.text, live.read("a.md").unwrap());

    let status = client::status(&live.folder, &limits).unwrap();
    assert_eq!(status.program, env!("CARGO_PKG_VERSION"));
    let names: Vec<&str> = status.pages.iter().map(|page| page.page.as_str()).collect();
    assert_eq!(names, ["a", "ops/to do"]);

    // An edit of a page is kept, and the status names the file that has it.
    fs::remove_file(live.path("a.md")).unwrap();
    live.put("a.md", "mine\n");
    looked(&running);
    live.holds("a.md", "two");
    let kept = client::status(&live.folder, &limits).unwrap().kept;
    assert_eq!(kept[0].page, "a");
    let file = kept[0].file.as_ref().expect("the path is text");
    assert_eq!(fs::read_to_string(file).unwrap(), "mine\n");
}

#[test]
fn a_wait_of_the_client_gets_its_own_time() {
    let (live, _running) = one_page();
    let version = client::page(&live.folder, "a", &AskLimits::default())
        .unwrap()
        .shown
        .unwrap()
        .version;

    // Longer than the time of the read, which alone would end the call.
    let wait = Duration::from_secs(1);
    let same = client::wait_page(&live.folder, "a", Some(&version), wait, &short()).unwrap();

    assert_eq!(same.shown.unwrap().version, version);
}

#[test]
fn a_missing_page_and_too_many_readers_are_their_own_errors() {
    let (live, _running) = one_page_with(Limits {
        waiters: 0,
        ..Limits::default()
    });
    let limits = AskLimits::default();

    let missing = client::page(&live.folder, "none", &limits).unwrap_err();
    assert!(matches!(missing, AskError::NoSuchPage), "{missing:?}");

    let version = client::page(&live.folder, "a", &limits)
        .unwrap()
        .shown
        .unwrap()
        .version;
    let full = client::wait_page(&live.folder, "a", Some(&version), MAX_WAIT, &limits);
    let full = full.unwrap_err();
    assert!(matches!(full, AskError::TooManyReaders), "{full:?}");
}

/// Whether no connection waits at `listener`.
fn got_nothing(listener: &TcpListener) -> bool {
    listener.set_nonblocking(true).unwrap();
    let got = listener.accept();
    listener.set_nonblocking(false).unwrap();
    matches!(got, Err(error) if error.kind() == ErrorKind::WouldBlock)
}

#[test]
fn with_no_program_the_client_sends_nothing() {
    let live = Folder::new();
    let never = client::page(&live.folder, "a", &short()).unwrap_err();
    assert!(matches!(never, AskError::NoProgram), "{never:?}");

    let (live, running) = one_page();
    let (port, _) = address(&live.world);
    drop(running);
    // Another program has the port of the old address file.
    let foreign = TcpListener::bind(("127.0.0.1", port)).unwrap();

    let gone = client::page(&live.folder, "a", &short()).unwrap_err();

    assert!(matches!(gone, AskError::NoProgram), "{gone:?}");
    let status = client::status(&live.folder, &short()).unwrap_err();
    assert!(matches!(status, AskError::NoProgram), "{status:?}");
    assert!(got_nothing(&foreign));
}

/// Give the address file the value `value` for `field`.
fn set_field(world: &World, field: &str, value: Value) {
    let file = address_file(world);
    let mut kept: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    kept[field] = value;
    fs::write(file, serde_json::to_vec(&kept).unwrap()).unwrap();
}

#[test]
fn a_file_of_another_run_is_not_asked() {
    let (live, running) = one_page();
    drop(running);
    let foreign = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = foreign.local_addr().unwrap().port();
    set_field(&live.world, "port", port.into());
    // A run that holds the folder and did not write its address yet.
    let _own = live.folder.claim(Starter::Window).unwrap();
    let owner = live
        .folder
        .owner_now()
        .unwrap()
        .expect("the folder is held");
    let (pid, started) = (u64::from(owner.pid), owner.started);

    for (other_pid, other_start) in [(pid + 1, started), (pid, started + 1)] {
        set_field(&live.world, "pid", other_pid.into());
        set_field(&live.world, "started", other_start.into());
        let early = client::page(&live.folder, "a", &short()).unwrap_err();
        assert!(matches!(early, AskError::NoAnswer { .. }), "{early:?}");
        assert!(got_nothing(&foreign));
    }

    // The control: with the file of this run the client connects.
    set_field(&live.world, "pid", pid.into());
    set_field(&live.world, "started", started.into());
    let _ = client::page(&live.folder, "a", &short());
    assert!(!got_nothing(&foreign));
}

/// A folder that is held, whose address file a test points where it likes.
struct Held {
    world: World,
    folder: Arc<LiveFolder>,
    _own: FolderLock,
}

fn held_folder() -> Held {
    let world = World::new();
    let folder = Arc::new(world.folder("notes"));
    let own = folder.claim(Starter::Window).unwrap();
    drop(Address::open(&folder, &own).unwrap());
    Held {
        world,
        folder,
        _own: own,
    }
}

impl Held {
    /// What the client gets for the page `a` from a program that answers `answer`.
    fn asked(&self, answer: &str) -> Result<PageAnswer, AskError> {
        let server = Server::replying(answer.to_owned());
        set_field(&self.world, "port", server.port.into());
        let limits = AskLimits {
            answer_bytes: 4096,
            ..short()
        };
        client::page(&self.folder, "a", &limits)
    }
}

#[test]
fn a_program_that_hangs_gives_no_answer_in_time() {
    let world = World::new();
    let folder = world.folder("notes");
    let own = folder.claim(Starter::Window).unwrap();
    // The address is open, and nothing takes its connections.
    let _hangs = Address::open(&folder, &own).unwrap();
    let began = Instant::now();

    let error = client::page(&folder, "a", &short()).unwrap_err();

    assert!(matches!(error, AskError::NoAnswer { .. }), "{error:?}");
    assert!(error.to_string().contains("does not answer"), "{error}");
    assert!(began.elapsed() < Duration::from_secs(5));
}

fn ok(body: &str) -> String {
    reply("200 OK", &[("content-type", "application/json")], body)
}

#[test]
fn an_answer_that_is_not_right_is_no_answer() {
    let held = held_folder();
    let shown = format!(
        r#"{{"state":"now","version":"{}","revision":1,"end":null,"text":"t","title":null,"questions":[]}}"#,
        "a".repeat(64)
    );
    let body = format!(r#"{{"program":"1.2.3","page":"a","shown":{shown},"error":null}}"#);
    // The control: the right answer.
    assert_eq!(held.asked(&ok(&body)).unwrap().shown.unwrap().text, "t");

    let elsewhere = Server::start();
    let location = elsewhere.url("/x");
    let change = |from: &str, to: &str| {
        let changed = body.replace(from, to);
        assert_ne!(changed, body, "{from}");
        ok(&changed)
    };
    let rows = [
        ("damaged", ok("{\"program\":")),
        ("a field is missing", change(",\"error\":null", "")),
        ("an end is missing", change("\"end\":null,", "")),
        ("another page", change("\"page\":\"a\"", "\"page\":\"b\"")),
        ("another state", change("\"now\"", "\"later\"")),
        ("a version that is none", change(&"a".repeat(64), "a b")),
        (
            "an end that is no time",
            change("\"end\":null", "\"end\":\"soon\""),
        ),
        (
            "questions of a page with none",
            change(
                "[]",
                r#"[{"name":"q","kind":"list","choices":[],"uses":[],"more_uses":0}]"#,
            ),
        ),
        (
            "a title of a page with none",
            change("\"title\":null", "\"title\":\"q\""),
        ),
        (
            "too large",
            change("\"t\"", &format!("\"{}\"", "t".repeat(5000))),
        ),
        (
            "stops in the middle",
            "HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n{\"program\"".to_owned(),
        ),
        ("more than its length", ok(&body) + " "),
        ("no length", "HTTP/1.1 200 OK\r\n\r\n{}".to_owned()),
        ("no head", "x".repeat(20_000)),
        (
            "a redirect",
            reply("302 Found", &[("location", &location)], ""),
        ),
        ("an empty 404", reply("404 Not Found", &[], "")),
        ("another code", reply("500 Internal Server Error", &[], "")),
    ];
    for (fault, answer) in rows {
        let got = held.asked(&answer);
        assert!(
            matches!(got, Err(AskError::NoAnswer { .. })),
            "{fault}: {got:?}"
        );
    }
    assert_eq!(elsewhere.count(), 0, "a redirect was followed");

    // The version of another program is given, also when the rest has another form.
    let newer = held.asked(&ok(r#"{"program":"9.0.0","new":1}"#));
    let Err(AskError::NoAnswer { program, .. }) = newer else {
        panic!("{newer:?}");
    };
    assert_eq!(program.as_deref(), Some("9.0.0"));
    let odd = held.asked(&ok(r#"{"program":"\u001b[2J","new":1}"#));
    assert!(
        matches!(odd, Err(AskError::NoAnswer { program: None, .. })),
        "{odd:?}"
    );
}

#[test]
fn an_address_that_changed_after_the_look_is_read_one_time_again() {
    let held = held_folder();
    let body = r#"{"program":"1.2.3","page":"a","shown":null,"error":null}"#;
    let next = Server::replying(ok(body));
    let file = address_file(&held.world);
    let next_port = next.port;
    // The first program moves to another port while it is asked.
    let first = Server::scripted(move |_| {
        let mut kept: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        kept["port"] = next_port.into();
        fs::write(&file, serde_json::to_vec(&kept).unwrap()).unwrap();
        reply("404 Not Found", &[], "")
    });
    set_field(&held.world, "port", first.port.into());

    let got = client::page(&held.folder, "a", &short()).unwrap();

    assert_eq!(got.page, "a");
    assert_eq!((first.count(), next.count()), (1, 1));

    // An address that stays is asked one time.
    let same = Server::replying(reply("404 Not Found", &[], ""));
    set_field(&held.world, "port", same.port.into());
    assert!(client::page(&held.folder, "a", &short()).is_err());
    assert_eq!(same.count(), 1);
}

#[test]
fn a_look_makes_no_start_fail() {
    let world = World::new();
    let folder = world.folder("notes");
    let over = AtomicBool::new(false);
    thread::scope(|scope| {
        let looks = scope.spawn(|| {
            let mut looks = 0_u32;
            // The other thread ends the loop.
            while !over.load(Ordering::SeqCst) {
                // Its result is not the point here: the starts are.
                let _ = folder.owner_now();
                looks += 1;
                // Leave the lock of the starts free for a moment.
                thread::sleep(Duration::from_micros(100));
            }
            looks
        });
        let failed = (0..300).find_map(|round| {
            folder
                .claim(Starter::Window)
                .err()
                .map(|why| (round, why.to_string()))
        });
        over.store(true, Ordering::SeqCst);
        assert!(looks.join().unwrap() > 0);
        assert_eq!(failed, None);
    });
}

#[test]
fn a_look_says_whether_a_program_runs() {
    let world = World::new();
    let folder = world.folder("notes");
    assert_eq!(folder.owner_now().unwrap(), None);
    let own = folder.claim(Starter::Autostart).unwrap();
    let owner = folder.owner_now().unwrap().expect("the folder is held");
    assert_eq!(owner.starter, Starter::Autostart);
    assert_eq!(owner.pid, std::process::id());
    drop(own);
    assert_eq!(folder.owner_now().unwrap(), None);
}

#[test]
fn the_largest_page_fits_into_the_answer() {
    // The most bytes of a page file that the writer looks at, each with the longest form
    // that JSON has for a byte.
    let largest = 64 * 1024 * 1024;
    let text = "\u{1}".repeat(largest);
    assert!(MAX_ANSWER_BYTES > 6 * largest as u64);
    // The size is the rule here, not the time: a busy machine gets more of it on both sides.
    let limits = Limits {
        answer_time: Duration::from_secs(60),
        ..Limits::default()
    };
    let alone = alone(limits, vec![view("a", &text)]);
    let folder = alone.world.folder("notes");
    let limits = AskLimits {
        read: Duration::from_secs(60),
        ..AskLimits::default()
    };

    let page = client::page(&folder, "a", &limits).unwrap();

    let got = page.shown.unwrap().text;
    assert!(got == text, "{} bytes of {}", got.len(), text.len());
}

#[test]
fn the_random_part_and_the_text_are_in_no_other_output() {
    let (live, running) = one_page();
    let (_, secret) = address(&live.world);
    let limits = AskLimits::default();
    live.template("a", "---\ndata:\n  d: ./d.json\n---\n{{d.n}} PAGETEXT\n");
    looked(&running);
    live.holds("a.md", "PAGETEXT");
    live.template("broken", "@if nothing:\ny\n");
    looked(&running);
    live.holds("broken.md", "has an error");
    assert!(running.settle(LIMIT));

    let page = client::page(&live.folder, "a", &limits).unwrap();
    let status = client::status(&live.folder, &limits).unwrap();
    let missing = client::page(&live.folder, "none", &limits).unwrap_err();
    let mut outputs = vec![
        format!("{running:?} {page:?} {status:?} {missing:?} {missing}"),
        format!("{:?} {:?}", running.published(), running.status()),
        get(&live.world, "/status").body,
        get(&live.world, "/page/a").body,
        get(&live.world, "/page/none").head,
    ];
    assert!(!outputs[0].contains("PAGETEXT"), "{}", outputs[0]);
    assert!(outputs[3].contains("PAGETEXT"));

    running.stop();
    let refused = client::page(&live.folder, "a", &short()).unwrap_err();
    outputs.push(format!("{refused:?} {refused}"));
    // The program holds the lock file of the folder until it is dropped, and Windows lets
    // no other open read a held lock file.
    drop(running);
    assert!(live.folder.owner_now().unwrap().is_none());
    let mut files = live.world.state_files();
    files.retain(|path| path.file_name().is_some_and(|name| name != "address.json"));
    for entry in fs::read_dir(live.folder.path()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            files.push(path);
        }
    }
    for file in files {
        outputs.push(String::from_utf8_lossy(&fs::read(file).unwrap()).into_owned());
    }
    for output in outputs {
        assert!(!output.contains(&secret), "{output}");
    }
}

// ── Answers in the query ────────────────────────────────────────────────────

/// `ask.<name>=<value>`: decoded strictly, each name one time, at most 8, only for a page.
#[test]
fn the_answers_of_a_query_are_decoded_strictly_and_at_most_8() {
    let (live, _running) = one_page();
    let get = |path: &str| get(&live.world, path);
    let many = |count: usize| -> String {
        let pairs: Vec<String> = (0..count).map(|n| format!("ask.q{n}=v")).collect();
        format!("/page/a?{}", pairs.join("&"))
    };
    // The controls. The page has no question, so it is as it is.
    for path in [
        "/page/a?ask.q=",
        "/page/a?ask.q=%20x%26y&ask.r=2&wait=0",
        "/page/a?ask.%71=1&seen=x",
        &many(8),
    ] {
        let got = get(path);
        assert_eq!(got.status, 200, "{path}: {}", got.head);
        assert_eq!(got.json()["page"], "a", "{path}");
    }
    for (fault, path) in [
        ("a name two times", "/page/a?ask.q=1&ask.q=2"),
        ("a name two times, one encoded", "/page/a?ask.q=1&ask.%71=2"),
        ("no name", "/page/a?ask.=1"),
        ("no value", "/page/a?ask.q"),
        ("a bad code in the value", "/page/a?ask.q=%zz"),
        ("a bad code in the name", "/page/a?ask.%z=1"),
        ("a short code", "/page/a?ask.q=%2"),
        ("a value that is not UTF-8", "/page/a?ask.q=%ff"),
        ("another key", "/page/a?asks.q=1"),
        ("9 answers", many(9).as_str()),
        ("an answer of the status", "/status?ask.q=1"),
    ] {
        let got = get(path);
        assert_eq!(got.status, 400, "{fault}: {}", got.head);
        assert_eq!(got.body, "", "{fault}");
    }
}

/// The keys of the answers on demand are no page names: no request of a page reaches one.
#[test]
fn a_page_name_with_the_mark_of_an_answer_finds_no_page() {
    let (live, _running) = one_page();
    let got = get(&live.world, "/page/%3F1");
    assert_eq!(got.status, 404, "{}", got.head);
    assert_eq!(got.json()["error"], "no_such_page");
}

/// The answers that the server does not take are refused before a connection.
#[test]
fn answers_that_the_server_does_not_take_are_sent_to_no_one() {
    let held = held_folder();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    set_field(&held.world, "port", port.into());
    let limits = AskLimits::default();
    let long = "é".repeat(200);
    let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let large: Vec<(&str, &str)> = names.iter().map(|name| (*name, long.as_str())).collect();
    let many: Vec<(&str, &str)> = names
        .iter()
        .chain(&["i"])
        .map(|name| (*name, "v"))
        .collect();
    let ask = |answers: &[(&str, &str)]| {
        client::ask_page(&held.folder, "a", answers, None, None, &limits).unwrap_err()
    };

    let error = ask(&large);
    assert!(matches!(error, AskError::AnswersTooLarge), "{error:?}");
    assert!(!format!("{error:?} {error}").contains("é"), "{error:?}");
    for bad in [&many[..], &[("", "v")], &[("a", "1"), ("a", "2")]] {
        let error = ask(bad);
        assert!(matches!(error, AskError::BadAnswers), "{error:?}");
    }
    // Too many answers are refused by their count, so their names are not compared.
    let names: Vec<String> = (0..100_000).map(|at| format!("n{at}")).collect();
    let flood: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "v")).collect();
    let begun = Instant::now();
    let error = ask(&flood);
    assert!(matches!(error, AskError::BadAnswers), "{error:?}");
    assert!(
        begun.elapsed() < Duration::from_secs(2),
        "{:?}",
        begun.elapsed()
    );
    assert!(got_nothing(&listener));
    // The control: a small request arrives.
    let small = thread::scope(|scope| {
        let asking = scope.spawn(|| ask(&[("a", "v")]));
        let (stream, _) = listener.accept().unwrap();
        drop(stream);
        asking.join().unwrap()
    });
    assert!(matches!(small, AskError::NoAnswer { .. }), "{small:?}");
}

/// A library and the program often come from two installs, so a newer program can send a
/// field that this reader does not know. A state that it does not know has no meaning to
/// it: that is the answer of another version.
#[test]
fn a_reader_ignores_a_field_that_it_does_not_know() {
    let held = held_folder();
    let shown = format!(
        r#"{{"state":"now","version":"{}","revision":1,"end":null,"text":"t","title":null,"questions":[],"more":"T"}}"#,
        "a".repeat(64)
    );
    let body =
        format!(r#"{{"program":"9.0.0","page":"a","shown":{shown},"error":null,"more":[1]}}"#);

    let got = held.asked(&ok(&body)).map(|answer| answer.shown);

    assert_eq!(got.unwrap().unwrap().text, "t");
    let unknown = body.replace("\"now\"", "\"later\"");
    let Err(AskError::NoAnswer { program, .. }) = held.asked(&ok(&unknown)) else {
        panic!("an unknown state was read");
    };
    assert_eq!(program.as_deref(), Some("9.0.0"));
}
