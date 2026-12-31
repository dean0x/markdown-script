//! `mds mcp <folder>`: an agent reads the live pages of one folder through two tools of
//! the Model Context Protocol. It asks the program that keeps the folder.

mod common;
mod live_support;
#[allow(dead_code)]
mod net_listener;

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::ChildGuard;
use live_support::{
    answers_from, outputs, remote, server, started, stopped, until, Home, KEYED, LIMIT,
};
use net_listener::{answer, Server};
use serde_json::{json, Value};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const MODERN: &str = "2026-07-28";

/// A running `mds mcp`. Its drop kills it with SIGKILL, and each wait for a line has a
/// limit.
struct Client {
    child: ChildGuard,
    input: Option<ChildStdin>,
    lines: Receiver<String>,
    /// The answers that came and that no caller took yet.
    early: Vec<Value>,
    next: u64,
}

impl Client {
    fn start(home: &Home, folder: &str) -> Self {
        let mut command = home.mds(&["mcp", folder]);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let input = child.stdin.take();
        let output = child.stdout.take().unwrap();
        let (send, lines) = channel();
        thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                if send.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child: ChildGuard(child),
            input,
            lines,
            early: Vec::new(),
            next: 0,
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        let input = self.input.as_mut().unwrap();
        input.write_all(bytes).unwrap();
        input.write_all(b"\n").unwrap();
        input.flush().unwrap();
    }

    fn send(&mut self, message: Value) {
        self.write(message.to_string().as_bytes());
    }

    /// The next line of standard output, which must be one message of the protocol.
    #[track_caller]
    fn line(&mut self) -> Value {
        let line = self.lines.recv_timeout(LIMIT).expect("no line");
        assert!(line.len() <= 1024 * 1024, "a line of {} bytes", line.len());
        let message: Value = serde_json::from_str(&line).expect("a line that is no JSON");
        assert_eq!(message["jsonrpc"], "2.0", "{message}");
        message
    }

    /// The answer of the request `id`.
    #[track_caller]
    fn answer_of(&mut self, id: u64) -> Value {
        if let Some(at) = self.early.iter().position(|early| early["id"] == id) {
            return self.early.remove(at);
        }
        // Only the requests that this test sent have an answer, so the loop ends.
        loop {
            let message = self.line();
            if message["id"] == id {
                return message;
            }
            self.early.push(message);
        }
    }

    /// Send a request as a client of 2025-11-25 does, with no `_meta`.
    fn legacy(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let id = self.next;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    /// Send a request of the revision 2026-07-28.
    fn modern(&mut self, method: &str, mut params: Value) -> u64 {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": MODERN,
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        self.legacy(method, params)
    }

    fn begin(&mut self, tool: &str, arguments: Value) -> u64 {
        self.modern("tools/call", json!({"name": tool, "arguments": arguments}))
    }

    /// The result of one call of `tool`.
    #[track_caller]
    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let id = self.begin(tool, arguments);
        let message = self.answer_of(id);
        assert_eq!(message["result"]["resultType"], "complete", "{message}");
        message["result"].clone()
    }

    #[track_caller]
    fn read(&mut self, page: &str) -> Value {
        self.call("read_page", json!({ "page": page }))
    }

    /// Close the input, and wait at most 2 seconds for the end of the program. The result
    /// is its exit code and the lines that came after the last one that was taken.
    #[track_caller]
    fn close(mut self) -> (Option<i32>, Vec<String>, String) {
        drop(self.input.take());
        let end = Instant::now() + Duration::from_secs(2);
        let status = loop {
            if let Some(status) = self.child.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < end,
                "it runs 2 s after the end of its input"
            );
            thread::sleep(Duration::from_millis(10));
        };
        let mut errors = String::new();
        let mut piped = self.child.0.stderr.take().unwrap();
        piped.read_to_string(&mut errors).unwrap();
        (status.code(), self.lines.iter().collect(), errors)
    }
}

/// The text content of a tool result.
#[track_caller]
fn text(result: &Value) -> &str {
    assert_eq!(
        result["content"][0]["type"], "text",
        "the first content of a result is text"
    );
    result["content"][0]["text"].as_str().unwrap()
}

/// The state of the page, which the second text content holds as JSON. A client can give
/// its model only the structured content of a result, so a result has none: else the model
/// does not get the text of the page.
#[track_caller]
fn shape(result: &Value) -> Value {
    let structured = result.get("structuredContent").is_some();
    assert!(!structured, "a result has structured content");
    let state = result["content"][1]["text"].as_str().unwrap();
    serde_json::from_str(state).unwrap()
}

#[track_caller]
fn version(result: &Value) -> String {
    shape(result)["version"].as_str().unwrap().to_owned()
}

fn is_error(result: &Value) -> bool {
    result["isError"].as_bool().unwrap()
}

/// A server whose `id` the test sets.
fn source() -> (Server, Arc<Mutex<&'static str>>) {
    let id = Arc::new(Mutex::new("seven"));
    let said = Arc::clone(&id);
    let server = Server::plain(move |_| {
        let body = format!(r#"{{"id":"{}"}}"#, said.lock().unwrap());
        let headers = "Content-Type: application/json\r\n";
        Some(answer("200 OK", headers, &body))
    });
    (server, id)
}

/// A template that reads the port `port`, and asks again after 5 seconds.
fn changing(port: u16) -> String {
    format!(
        "---\ndata:\n  g: {{url: 'http://127.0.0.1:{port}/g', cache: 5s}}\n---\n\
         id {{{{g.id}}}}\n"
    )
}

/// The list of the two tools, as both kinds of client get it.
#[track_caller]
fn two_tools(result: &Value) {
    let tools = result["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["read_page", "wait_page"], "{result}");
    for tool in tools {
        assert_eq!(tool["annotations"], json!({"readOnlyHint": true}), "{tool}");
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{tool}");
        assert_eq!(tool.get("outputSchema"), None, "{tool}");
        assert!(!tool["description"].as_str().unwrap().is_empty(), "{tool}");
    }
    let wait = &tools[1]["inputSchema"];
    assert_eq!(wait["required"], json!(["page", "seen"]), "{wait}");
    assert_eq!(tools[0]["inputSchema"]["required"], json!(["page"]));
}

#[test]
fn a_client_of_2026_07_28_reads_and_waits_for_a_change() {
    let home = Home::new();
    let (server, id) = source();
    home.template("ops/deploy", &changing(server.port));
    let decides = changing(server.port)
        .replace("cache: 5s", "cache: 1h")
        .replace("id {{g.id}}", "@if g.id == \"seven\":\nyes\n@end");
    home.template("chooses", &decides);
    home.allow_all();
    let start = started(&home);
    let mut agent = Client::start(&home, "notes");
    let info = json!({"name": "mds", "version": VERSION});

    let asked = agent.modern("server/discover", json!({}));
    let found = agent.answer_of(asked)["result"].clone();
    assert_eq!(found["resultType"], "complete", "{found}");
    assert_eq!(found["supportedVersions"], json!([MODERN]), "{found}");
    assert_eq!(found["capabilities"], json!({"tools": {}}), "{found}");
    assert_eq!(found["_meta"]["io.modelcontextprotocol/serverInfo"], info);
    assert!(found["ttlMs"].as_u64().is_some(), "{found}");
    assert_eq!(found["cacheScope"], "private", "{found}");
    assert!(!found["instructions"].as_str().unwrap().is_empty());

    let asked = agent.modern("tools/list", json!({}));
    let list = agent.answer_of(asked)["result"].clone();
    assert_eq!(list["resultType"], "complete", "{list}");
    assert_eq!(list["cacheScope"], "private", "{list}");
    assert!(list["ttlMs"].as_u64().is_some(), "{list}");
    two_tools(&list);

    let first = agent.read("ops/deploy.md");
    assert!(!is_error(&first), "{first}");
    assert_eq!(text(&first), home.page("ops/deploy"), "{first}");
    assert!(text(&first).contains("id seven"), "{first}");
    assert_eq!(shape(&first)["state"], "now", "{first}");
    assert_eq!(shape(&first).get("end"), None, "{first}");
    // A page that decides is good until a time, and the result says it.
    let decides = agent.read("chooses.md");
    let state = shape(&decides);
    let end = state["end"].as_str().unwrap();
    assert!(end.ends_with('Z'), "{decides}");
    let seen = version(&first);

    // With no change the wait says so, with the same version.
    let waited = Instant::now();
    let same = agent.call(
        "wait_page",
        json!({"page": "ops/deploy.md", "seen": seen, "seconds": 1}),
    );
    assert!(waited.elapsed() >= Duration::from_secs(1), "{same}");
    assert!(!is_error(&same), "{same}");
    assert!(text(&same).starts_with("Nothing changed."), "{same}");
    assert_eq!(shape(&same)["changed"], false, "{same}");
    assert_eq!(version(&same), seen, "{same}");

    // A real change ends the wait, long before its 50 seconds.
    *id.lock().unwrap() = "eight";
    let waited = Instant::now();
    let new = agent.call("wait_page", json!({"page": "ops/deploy.md", "seen": seen}));
    assert!(waited.elapsed() < Duration::from_secs(30), "{new}");
    assert!(text(&new).contains("id eight"), "{new}");
    assert_ne!(version(&new), seen, "{new}");

    let (code, after, errors) = agent.close();
    assert_eq!((code, after), (Some(0), Vec::new()));
    assert_eq!(errors.lines().count(), 1, "{errors}");
    stopped(&home, start);
}

#[test]
fn a_client_of_2025_11_25_starts_with_initialize() {
    let home = Home::new();
    let server = server();
    home.template("deploy", &remote(server.port));
    home.allow_all();
    let start = started(&home);
    let mut agent = Client::start(&home, "notes");

    let asked = agent.legacy("ping", json!({}));
    assert_eq!(agent.answer_of(asked)["result"], json!({}));
    for (asked_for, got) in [
        ("2025-11-25", "2025-11-25"),
        ("2025-06-18", "2025-06-18"),
        ("2024-11-05", "2025-11-25"),
        (MODERN, "2025-11-25"),
    ] {
        let asked = agent.legacy(
            "initialize",
            json!({"protocolVersion": asked_for, "capabilities": {},
                   "clientInfo": {"name": "test", "version": "1"}}),
        );
        let result = agent.answer_of(asked)["result"].clone();
        assert_eq!(result["protocolVersion"], got, "{result}");
        assert_eq!(result["capabilities"], json!({"tools": {}}), "{result}");
        let info = json!({"name": "mds", "version": VERSION});
        assert_eq!(result["serverInfo"], info, "{result}");
        assert_eq!(result.get("resultType"), None, "{result}");
    }
    agent.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let asked = agent.legacy("tools/list", json!({}));
    let list = agent.answer_of(asked)["result"].clone();
    two_tools(&list);
    for modern_only in ["resultType", "ttlMs", "cacheScope", "_meta"] {
        assert_eq!(list.get(modern_only), None, "{list}");
    }
    let asked = agent.legacy(
        "tools/call",
        json!({"name": "read_page", "arguments": {"page": "deploy.md"}}),
    );
    let read = agent.answer_of(asked)["result"].clone();
    assert_eq!(read.get("resultType"), None, "{read}");
    assert!(text(&read).contains("id seven"), "{read}");
    let seen = version(&read);
    let asked = agent.legacy(
        "tools/call",
        json!({"name": "wait_page",
               "arguments": {"page": "deploy.md", "seen": seen, "seconds": 1}}),
    );
    let same = agent.answer_of(asked)["result"].clone();
    assert_eq!(shape(&same)["changed"], false, "{same}");

    let asked = agent.legacy("server/discover", json!({}));
    assert_eq!(agent.answer_of(asked)["error"]["code"], -32601);
    assert_eq!(agent.close().0, Some(0));
    stopped(&home, start);
}

#[test]
fn with_no_program_it_says_that_a_person_must_start_one() {
    let home = Home::new();
    home.template("hello", "Hello.\n");
    let before = home.files();
    let mut agent = Client::start(&home, "notes");

    let none = agent.read("hello.md");
    assert!(is_error(&none), "{none}");
    assert_eq!(shape(&none)["code"], "mds::no_answer", "{none}");
    assert_eq!(shape(&none)["state"], "none", "{none}");
    assert!(
        text(&none).contains("A person must run `mds start notes`")
            && text(&none).contains("A program must not do this for them."),
        "{none}"
    );
    // It makes no page, starts nothing and gives no yes.
    assert_eq!(home.files(), before);

    // A later call works after a start.
    let start = started(&home);
    until("no page", || home.page("hello").contains("Hello."));
    let page = agent.read("hello.md");
    assert!(!is_error(&page), "{page}");
    assert!(text(&page).contains("Hello."), "{page}");

    stopped(&home, start);
    let after = agent.read("hello.md");
    assert!(is_error(&after), "{after}");
    assert!(text(&after).contains("no program keeps notes"), "{after}");
    assert!(
        !after.to_string().contains("Hello."),
        "a text of a stopped page"
    );
    assert_eq!(agent.close().0, Some(0));
}

#[test]
fn a_page_with_no_usable_text_says_what_a_person_must_do() {
    let home = Home::new();
    let server = server();
    home.template("keyed", KEYED);
    home.template(
        "asked",
        "---\nask:\n  who: text\n  env: [prod, test]\n---\n# Deploy\n{{ask.who}} in {{ask.env}}.\n",
    );
    home.allow_all();
    let start = started(&home);
    let mut agent = Client::start(&home, "notes");

    // No yes: a template that comes after the start waits for one.
    home.template("remote", &remote(server.port));
    start.wait("needs your yes");
    let no_yes = agent.read("remote.md");
    assert!(is_error(&no_yes), "{no_yes}");
    assert_eq!(shape(&no_yes)["code"], "mds::needs_yes", "{no_yes}");
    assert_eq!(shape(&no_yes)["state"], "none", "{no_yes}");
    assert!(
        text(&no_yes).contains("A person must run `mds allow notes` in a terminal.")
            && text(&no_yes).contains("A program must not do this for them."),
        "{no_yes}"
    );
    // A wait for a change of such a page is no error while nothing changes.
    let seen = version(&no_yes);
    let same = agent.call(
        "wait_page",
        json!({"page": "remote.md", "seen": seen, "seconds": 1}),
    );
    assert!(!is_error(&same), "{same}");
    assert_eq!(shape(&same)["changed"], false, "{same}");
    assert_eq!(shape(&same)["code"], "mds::needs_yes", "{same}");
    assert_eq!(version(&same), seen, "{same}");

    // Questions, with their choices and their lines; the answers give the page.
    let question = agent.read("asked.md");
    assert!(is_error(&question), "{question}");
    assert_eq!(shape(&question)["code"], "mds::needs_value", "{question}");
    let expected = "asked.md: \"Deploy\" needs a value for a question.\n  \
                    ask `who`: free text\n    line 7: {{ask.who}} in {{ask.env}}.\n  \
                    ask `env`: prod | test\n    line 7: {{ask.who}} in {{ask.env}}.\n\
                    To answer, call read_page for asked.md with `answers`, which holds a value \
                    for each of: who, env.";
    assert_eq!(text(&question), expected);
    let answered = agent.call(
        "read_page",
        json!({"page": "asked.md", "answers": {"who": "Ann", "env": "test"}}),
    );
    assert!(text(&answered).contains("Ann in test."), "{answered}");
    let waited = agent.call(
        "wait_page",
        json!({"page": "asked.md", "answers": {"who": "Ann", "env": "test"},
               "seen": version(&answered), "seconds": 1}),
    );
    assert_eq!(shape(&waited)["changed"], false, "{waited}");
    let wrong = agent.call(
        "read_page",
        json!({"page": "asked.md", "answers": {"who": "Ann", "env": "moon"}}),
    );
    assert!(is_error(&wrong), "{wrong}");
    assert!(text(&wrong).contains("the answer is wrong"), "{wrong}");
    assert!(!text(&wrong).contains("moon"), "{wrong}");

    // A wait with answers that are not good says so at once, also when the caller saw the
    // state of the questions: a wrong value, a question that is not there, one of two.
    let asked = version(&question);
    for answers in [
        json!({"who": "Ann", "env": "moon"}),
        json!({"who": "Ann", "env": "test", "zone": "moon"}),
        json!({"who": "Ann"}),
    ] {
        let waited = agent.call(
            "wait_page",
            json!({"page": "asked.md", "answers": answers, "seen": asked, "seconds": 2}),
        );
        assert!(is_error(&waited), "{answers}: {waited}");
        assert_eq!(shape(&waited)["code"], "mds::needs_value", "{waited}");
        assert!(!text(&waited).contains("moon"), "{waited}");
    }
    // The control: with no answers, the wait for the state of the questions holds.
    let held = agent.call(
        "wait_page",
        json!({"page": "asked.md", "seen": asked, "seconds": 1}),
    );
    assert!(!is_error(&held), "{held}");
    assert_eq!(shape(&held)["changed"], false, "{held}");

    // No secret: the yes covers the page, and the person did not set the secret.
    let secret = agent.read("keyed.md");
    assert!(is_error(&secret), "the read of the page is no error");
    assert_eq!(shape(&secret)["code"], "mds::needs_yes", "the code");
    assert!(
        text(&secret).contains("A program must not set it for a person.")
            && text(&secret).contains("mds secret set KEY --for https://a.test"),
        "the text does not say what a person must do"
    );
    assert_eq!(agent.close().0, Some(0));
    stopped(&home, start);
}

/// The words of an error of a template are those that the program says. Of a page that a
/// secret opens the program says the code and the line only, which its own tests show.
#[test]
fn a_template_error_says_what_the_program_says() {
    let home = Home::new();
    home.template("plain", "---\nx: 1\n---\n{{marker_of_the_text}}\n");
    let start = started(&home);
    let mut agent = Client::start(&home, "notes");
    let plain = agent.read("plain.md");
    assert!(is_error(&plain), "{plain}");
    assert_eq!(shape(&plain)["code"], "mds::live_template", "{plain}");
    assert!(text(&plain).contains("marker_of_the_text"), "{plain}");
    assert_eq!(agent.close().0, Some(0));
    stopped(&home, start);
}

/// A folder beside the live folder is live on its own.
#[test]
fn a_path_that_is_no_page_of_the_folder_gets_one_text() {
    let home = Home::new();
    home.template("hello", "Hello.\n");
    let other = home.temp.path().join("other");
    for folder in [&other, &home.notes().join("inner")] {
        std::fs::create_dir_all(folder.join("_templates")).unwrap();
        std::fs::write(folder.join("_templates/secret.mds"), "Elsewhere.\n").unwrap();
    }
    let start = started(&home);
    let beside = live_support::Run::start(home.mds(&["start", "other"]));
    beside.wait("Ctrl-C stops it");
    until("no page", || home.page("hello").contains("Hello."));
    #[cfg(unix)]
    std::os::unix::fs::symlink(&other, home.notes().join("link")).unwrap();

    let mut agent = Client::start(&home, "notes");
    let absolute: PathBuf = home.notes().join("hello.md");
    let none = agent.read("no-such-page.md");
    assert!(is_error(&none), "{none}");
    assert_eq!(shape(&none)["code"], "mds::no_such_page", "{none}");
    let cases = [
        absolute.to_str().unwrap(),
        "/etc/hosts.md",
        "../other/secret.md",
        "inner/../hello.md",
        "./hello.md",
        "link/secret.md",
        "inner/secret.md",
        "_templates/hello.mds",
        "_templates/hello.md",
        "hello",
        "hello.mds",
        "",
        "..",
        ".md",
    ];
    for page in cases {
        let refused = agent.read(page);
        assert_eq!(refused["content"], none["content"], "{page:?}");
        assert!(is_error(&refused), "{page:?}");
        let waited = agent.call("wait_page", json!({"page": page, "seen": "1"}));
        assert_eq!(waited["content"], none["content"], "{page:?}");
    }
    let long = format!("{}.md", "a/".repeat(2000));
    assert_eq!(agent.read(&long)["content"], none["content"]);
    // Control: a page of the folder is given.
    assert!(!is_error(&agent.read("hello.md")));
    assert_eq!(agent.close().0, Some(0));
    assert_eq!(outputs(home.mds(&["stop", "other"])).0, Some(0));
    assert_eq!(beside.finish().0, Some(0));
    stopped(&home, start);
}

#[test]
fn a_wait_blocks_no_call_and_the_9th_call_must_try_again() {
    let home = Home::new();
    home.template("hello", "Hello.\n");
    let start = started(&home);
    until("no page", || home.page("hello").contains("Hello."));
    let mut agent = Client::start(&home, "notes");
    let seen = version(&agent.read("hello.md"));
    let wait = json!({"page": "hello.md", "seen": seen, "seconds": 50});

    let waits: Vec<u64> = (0..8)
        .map(|_| agent.begin("wait_page", wait.clone()))
        .collect();
    let busy = agent.read("hello.md");
    assert!(is_error(&busy), "{busy}");
    assert!(text(&busy).contains("Try again"), "{busy}");
    // Another request is answered while they wait.
    let asked = agent.modern("tools/list", json!({}));
    two_tools(&agent.answer_of(asked)["result"]);

    // A cancelled call gets no answer, and its place is free soon.
    agent.send(
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
                      "params": {"requestId": waits[0]}}),
    );
    until_accepted(&mut agent);
    let (code, after, _) = agent.close();
    assert_eq!(code, Some(0));
    // The calls that waited at the end of the input get no answer either.
    assert_eq!(after, Vec::<String>::new());
    stopped(&home, start);
}

/// Call until a place is free, at most for [`LIMIT`].
#[track_caller]
fn until_accepted(agent: &mut Client) {
    let end = Instant::now() + LIMIT;
    while is_error(&agent.read("hello.md")) {
        assert!(Instant::now() < end, "no place is free");
        thread::sleep(Duration::from_millis(50));
    }
    assert!(agent.early.is_empty(), "{:?}", agent.early);
}

#[test]
fn a_wrong_message_gets_the_error_code_of_the_protocol() {
    let home = Home::new();
    home.template("hello", "Hello.\n");
    let mut agent = Client::start(&home, "notes");
    let meta = json!({"io.modelcontextprotocol/protocolVersion": MODERN,
                      "io.modelcontextprotocol/clientCapabilities": {}});
    let long = "x".repeat(600);
    let call = |name: &str, arguments: Value| {
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
               "params": {"name": name, "arguments": arguments, "_meta": meta}})
    };
    let request = |method: &str, params: Value| json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let cases = [
        (json!([request("tools/list", json!({}))]), -32600),
        (json!("text"), -32600),
        (json!({"id": 1, "method": "tools/list"}), -32600),
        (
            json!({"jsonrpc": "2.0", "id": null, "method": "tools/list"}),
            -32600,
        ),
        (
            json!({"jsonrpc": "2.0", "id": 1.5, "method": "tools/list"}),
            -32600,
        ),
        (
            json!({"jsonrpc": "2.0", "id": long, "method": "tools/list"}),
            -32600,
        ),
        (json!({"jsonrpc": "2.0", "id": 1, "method": 7}), -32600),
        (request("tools/list", json!([1])), -32602),
        // A request of no revision: no `_meta` and no `initialize` before.
        (request("tools/list", json!({})), -32602),
        (
            request(
                "tools/list",
                json!({"_meta": {
            "io.modelcontextprotocol/protocolVersion": MODERN}}),
            ),
            -32602,
        ),
        (request("initialize", json!({})), -32602),
        (request("ping", json!({"_meta": meta})), -32601),
        (request(&long, json!({"_meta": meta})), -32601),
        (request("resources/list", json!({"_meta": meta})), -32601),
        (
            request("tools/list", json!({"cursor": "a", "_meta": meta})),
            -32602,
        ),
        (call(&long, json!({})), -32602),
        (call("read_page", json!("hello.md")), -32602),
    ];
    for (message, code) in cases {
        agent.send(message.clone());
        let got = agent.line();
        assert_eq!(got["error"]["code"], code, "{message}: {got}");
        assert!(!got.to_string().contains(&"x".repeat(81)), "{got}");
    }

    // A model can repair wrong arguments, so they give a result of the tool that says why.
    let page = "hello.md";
    let cases = [
        ("read_page", json!({}), "read_page needs `page`."),
        (
            "read_page",
            json!({"page": 1}),
            "Wrong argument of read_page: page",
        ),
        (
            "read_page",
            json!({"page": page, long.as_str(): 1}),
            "Wrong argument of read_page: xxx",
        ),
        (
            "read_page",
            json!({"page": page, "seen": "1"}),
            "Wrong argument of read_page: seen",
        ),
        (
            "read_page",
            json!({"page": page, "answers": {"a": 1}}),
            "Each value of `answers` must be a text.",
        ),
        (
            "read_page",
            json!({"page": page, "answers": []}),
            "Wrong argument of read_page: answers",
        ),
        (
            "wait_page",
            json!({"page": page}),
            "wait_page needs `seen`.",
        ),
        (
            "wait_page",
            json!({"page": page, "seen": 1}),
            "Wrong argument of wait_page: seen",
        ),
        (
            "wait_page",
            json!({"page": page, "seen": "1", "seconds": 0}),
            "`seconds` must be a whole number from 1.",
        ),
        (
            "wait_page",
            json!({"page": page, "seen": "1", "seconds": "2"}),
            "Wrong argument of wait_page: seconds",
        ),
    ];
    for (tool, arguments, why) in cases {
        let got = agent.call(tool, arguments.clone());
        assert!(is_error(&got), "{arguments}: {got}");
        assert!(text(&got).starts_with(why), "{arguments}: {got}");
        assert_eq!(shape(&got), json!({"state": "none"}), "{got}");
        assert!(!got.to_string().contains(&"x".repeat(81)), "{got}");
    }

    agent.write(b"{not json");
    let got = agent.line();
    assert_eq!(
        (&got["error"]["code"], &got["id"]),
        (&json!(-32700), &Value::Null)
    );

    let asked = agent.modern("tools/list", json!({}));
    agent.answer_of(asked);
    agent.send(
        json!({"jsonrpc": "2.0", "id": 9, "method": "tools/list", "params": {
        "_meta": {"io.modelcontextprotocol/protocolVersion": long,
                  "io.modelcontextprotocol/clientCapabilities": {}}}}),
    );
    let got = agent.line();
    assert_eq!(got["error"]["code"], -32022, "{got}");
    assert_eq!(got["error"]["data"]["supported"], json!([MODERN]), "{got}");
    let requested = got["error"]["data"]["requested"].as_str().unwrap();
    assert!(
        requested.len() <= 80 && requested.starts_with("xxx"),
        "{got}"
    );

    // A notification gets no answer, and a blank line none: the next line answers the
    // next request.
    agent.send(json!({"jsonrpc": "2.0", "method": "notifications/nothing"}));
    agent.send(
        json!({"jsonrpc": "2.0", "method": "notifications/cancelled",
                      "params": {"requestId": 99}}),
    );
    agent.write(b"");

    // A line of more than 1 MiB is dropped to its end, and the next line works.
    agent.write(&vec![b' '; 1024 * 1024 + 1]);
    let got = agent.line();
    assert_eq!(got["error"]["code"], -32600, "{got}");
    assert!(got["error"]["message"].as_str().unwrap().contains("1 MiB"));
    let asked = agent.modern("tools/list", json!({}));
    two_tools(&agent.answer_of(asked)["result"]);
    assert_eq!(agent.close().0, Some(0));
}

#[test]
fn a_page_too_long_for_one_line_names_its_file() {
    let home = Home::new();
    home.template("big", &format!("{}\n", "word ".repeat(300 * 1024)));
    let start = started(&home);
    until("no page", || home.page("big").len() > 1024 * 1024);
    let mut agent = Client::start(&home, "notes");
    let big = agent.read("big.md");
    assert!(is_error(&big), "{big}");
    let file = Path::new("notes").join("big.md");
    assert!(
        text(&big).contains("too long for one answer")
            && text(&big).contains(&file.display().to_string()),
        "{big}"
    );
    assert_eq!(shape(&big)["state"], "now", "{big}");
    version(&big);
    assert_eq!(agent.close().0, Some(0));
    stopped(&home, start);
}

#[test]
fn a_folder_that_is_not_there_is_an_error() {
    let home = Home::new();
    let (code, out, errors) = outputs(home.mds(&["mcp", "missing"]));
    assert_eq!((code, out.as_str()), (Some(2), ""), "{errors}");
    assert!(errors.contains("no folder at missing"), "{errors}");
}

/// A text whose end is over is a state of its own: a wait that saw it holds, asks the
/// program a few times only, and gives the next good text, also when it is the same text.
#[test]
fn a_wait_that_saw_the_end_of_a_text_gets_the_same_text_with_a_new_end() {
    let home = Home::new();
    home.template("plain", "A\n");
    let start = started(&home);
    let version_of_text = "a".repeat(64);
    let page = |end: Value| {
        json!({
            "program": env!("CARGO_PKG_VERSION"),
            "page": "plain",
            "shown": {"state": "now", "version": version_of_text, "revision": 1,
                      "end": end, "text": "good-value", "title": null, "questions": []},
            "error": null,
        })
        .to_string()
    };
    let body = Arc::new(Mutex::new(page(json!("2000-01-01T00:00:00Z"))));
    let given = Arc::clone(&body);
    let fake = Server::plain(move |_| {
        Some(answer(
            "200 OK",
            "Content-Type: application/json\r\n",
            &given.lock().unwrap(),
        ))
    });
    let (file, real) = answers_from(&home, fake.port);
    let mut agent = Client::start(&home, "notes");

    let over = agent.read("plain.md");
    assert_eq!(shape(&over)["code"], "mds::no_answer", "{over}");
    let ended = version(&over);
    assert_ne!(ended, version_of_text, "{over}");
    // A wait that saw the good text hears of the end at once.
    let heard = agent.call(
        "wait_page",
        json!({"page": "plain.md", "seen": version_of_text, "seconds": 20}),
    );
    assert!(is_error(&heard), "{heard}");
    assert_eq!(version(&heard), ended, "{heard}");
    let asked = fake.connections();
    let held = agent.call(
        "wait_page",
        json!({"page": "plain.md", "seen": ended, "seconds": 1}),
    );
    assert!(!is_error(&held), "{held}");
    assert_eq!(shape(&held)["changed"], false, "{held}");
    assert!(
        fake.connections() - asked <= 30,
        "{}",
        fake.connections() - asked
    );

    *body.lock().unwrap() = page(Value::Null);
    let again = agent.call(
        "wait_page",
        json!({"page": "plain.md", "seen": ended, "seconds": 20}),
    );
    assert!(text(&again).contains("good-value"), "{again}");
    assert_eq!(version(&again), version_of_text, "{again}");
    std::fs::write(file, real).unwrap();
    assert_eq!(agent.close().0, Some(0));
    stopped(&home, start);
}

/// A program that does not answer holds a wait, and the end of the server, for a short
/// time only.
#[test]
fn a_program_that_does_not_answer_holds_a_wait_for_a_short_time() {
    let home = Home::new();
    home.template("plain", "A\n");
    let start = started(&home);
    // It takes each connection and never answers.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (file, real) = answers_from(&home, silent.local_addr().unwrap().port());
    let mut agent = Client::start(&home, "notes");
    let short = Duration::from_secs(4);

    let began = Instant::now();
    let waited = agent.call(
        "wait_page",
        json!({"page": "plain.md", "seen": "a", "seconds": 1}),
    );
    assert!(began.elapsed() < short, "{:?}", began.elapsed());
    assert_eq!(shape(&waited)["code"], "mds::program_silent", "{waited}");

    // The end of the input during a wait.
    agent.begin(
        "wait_page",
        json!({"page": "plain.md", "seen": "a", "seconds": 30}),
    );
    thread::sleep(Duration::from_millis(300));
    let began = Instant::now();
    assert_eq!(agent.close().0, Some(0));
    assert!(began.elapsed() < short, "{:?}", began.elapsed());
    std::fs::write(file, real).unwrap();
    stopped(&home, start);
}

/// A source that answered and then fails leaves its last value, which an agent gets as old.
#[test]
fn a_source_that_fails_gives_the_last_value_as_old() {
    let home = Home::new();
    let gone = Arc::new(Mutex::new(false));
    let failing = Arc::clone(&gone);
    let server = Server::plain(move |_| {
        let headers = "Content-Type: application/json\r\n";
        Some(if *failing.lock().unwrap() {
            answer("500 Internal Server Error", "", "")
        } else {
            answer("200 OK", headers, r#"{"id":"seven"}"#)
        })
    });
    home.template("kept", &changing(server.port));
    home.allow_all();
    let start = started(&home);
    until("no page", || home.page("kept").contains("id seven"));
    let mut agent = Client::start(&home, "notes");
    assert_eq!(shape(&agent.read("kept.md"))["state"], "now");

    *gone.lock().unwrap() = true;
    until("no old value", || home.page("kept").contains("OLD:"));

    let old = agent.read("kept.md");
    assert!(!is_error(&old), "{old}");
    assert_eq!(shape(&old)["state"], "old", "{old}");
    assert!(text(&old).contains("id seven"), "{old}");
    assert_eq!(agent.close().0, Some(0));
    stopped(&home, start);
}
