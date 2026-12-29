//! The yes of a folder and the policy that it gives. "Sends nothing" is proved by the
//! count of connections of a server on `127.0.0.1`, and a control request arrives at it
//! in the same test. Each folder is in a temporary folder with a given base.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mds::{
    compile_step_virtual_fs, list_sends_virtual_fs, AllowItem, CompileOptions, CompileResult,
    EntrySends, FetchContext, MdsError, NetworkPolicy, Origin, Response, RunKey, Secret,
    SecretValue, VirtualFs,
};
use mds_fetch::{Driven, Driver, Fetcher};
use mds_runtime::policy::{folder_policy, PolicyRefused};
use mds_runtime::state::{LiveFolder, Relation, Starter, StateError, StateFolder};
use mds_runtime::trust::{give, remove, Check, Grant, PersonAtTerminal, Refused, TrustError};

// ── A server that counts ────────────────────────────────────────────────────

struct Server {
    port: u16,
    connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// Answers each request with `{"id":"1"}`.
    fn start() -> Self {
        Self::replying(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 10\r\n\
             connection: close\r\n\r\n{\"id\":\"1\"}"
                .to_owned(),
        )
    }

    /// Answers each request with a redirect to `location`.
    fn redirecting(location: &str) -> Self {
        Self::replying(format!(
            "HTTP/1.1 302 Found\r\nlocation: {location}\r\ncontent-length: 0\r\n\
             connection: close\r\n\r\n"
        ))
    }

    fn replying(reply: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (count, flag) = (Arc::clone(&connections), Arc::clone(&stop));
        let thread = thread::spawn(move || {
            let end = Instant::now() + Duration::from_secs(120);
            while Instant::now() < end && !flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        count.fetch_add(1, Ordering::SeqCst);
                        answer(stream, &reply);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("accept failed: {e}"),
                }
            }
        });
        Self {
            port,
            connections,
            stop,
            thread: Some(thread),
        }
    }

    fn count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn answer(mut stream: TcpStream, reply: &str) {
    stream.set_nonblocking(false).unwrap();
    let limit = Duration::from_secs(5);
    stream.set_read_timeout(Some(limit)).unwrap();
    let mut head = Vec::new();
    let mut chunk = [0; 4096];
    while head.len() < 64 * 1024 && !head.windows(4).any(|end| end == b"\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => head.extend_from_slice(&chunk[..read]),
        }
    }
    let _ = stream.write_all(reply.as_bytes());
}

// ── Folders, pages and compiles ─────────────────────────────────────────────

/// Windows tells two folders apart by their creation time alone, and two folders of one
/// clock tick have the same. So a test waits before and after it makes a folder.
fn settle() {
    if cfg!(windows) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

struct World {
    temp: tempfile::TempDir,
}

impl World {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("base")).unwrap();
        settle();
        Self { temp }
    }

    fn state(&self) -> StateFolder {
        let base: OsString = self.temp.path().join("base").into();
        StateFolder::open(|name| {
            matches!(name, "HOME" | "XDG_STATE_HOME" | "LOCALAPPDATA").then(|| base.clone())
        })
        .unwrap()
    }

    fn path(&self, name: &str) -> PathBuf {
        let path = self.temp.path().join(name);
        settle();
        fs::create_dir_all(&path).unwrap();
        settle();
        path
    }

    fn folder(&self, name: &str) -> LiveFolder {
        self.state().live(&self.path(name)).unwrap()
    }
}

/// The files of one page: `main.mds` and what it reads.
type Files = [(&'static str, String)];

fn page(source: &str) -> [(&'static str, String); 3] {
    [
        ("main.mds", source.to_owned()),
        ("cfg.json", r#"{"id":"cfg-value"}"#.to_owned()),
        (
            "lib.mds",
            "---\ntype: mds\ndata:\n  k: ./cfg.json\n---\n@define f():\nx\n@end\n".to_owned(),
        ),
    ]
}

/// A page with one entry `u` for `url` and the lines `more` of the frontmatter.
fn one(url: &str, more: &str) -> [(&'static str, String); 3] {
    page(&format!(
        "---\ndata:\n  u: {{url: '{url}'}}\n{more}---\n{{{{u.id}}}}\n"
    ))
}

fn virtual_fs(files: &Files) -> VirtualFs {
    VirtualFs::new(
        files
            .iter()
            .map(|(name, text)| ((*name).to_owned(), text.clone()))
            .collect(),
    )
}

fn list(files: &Files) -> Vec<EntrySends> {
    list_sends_virtual_fs(virtual_fs(files), "main.mds", None).unwrap()
}

fn context(policy: &NetworkPolicy) -> FetchContext {
    FetchContext::new(policy.clone(), RunKey::from_bytes([7; 32]))
}

fn driver(policy: &NetworkPolicy) -> Driver {
    let fetcher = Fetcher::new(Arc::new(policy.clone()), &[]).unwrap();
    Driver::new(context(policy), fetcher)
}

fn options(answers: &[(&str, &str)]) -> CompileOptions {
    CompileOptions::default().with_answers(
        answers
            .iter()
            .map(|&(name, text)| (name.to_owned(), text.to_owned()))
            .collect(),
    )
}

fn compile(
    policy: &NetworkPolicy,
    files: &Files,
    answers: &[(&str, &str)],
) -> Result<CompileResult, MdsError> {
    driver(policy).drive(|ctx, state| {
        compile_step_virtual_fs(
            virtual_fs(files),
            "main.mds",
            None,
            options(answers),
            ctx,
            state,
        )
    })
}

/// A compile that sends nothing: it takes each response from `given`.
fn from_given(
    policy: &NetworkPolicy,
    files: &Files,
    given: &HashMap<mds::RequestId, Response>,
    answers: &[(&str, &str)],
) -> Result<Driven, MdsError> {
    driver(policy).drive_from(given, |ctx, state| {
        compile_step_virtual_fs(
            virtual_fs(files),
            "main.mds",
            None,
            options(answers),
            ctx,
            state,
        )
    })
}

/// A port that no server of a test has: the own port where it does not matter.
const OWN: u16 = 1;

fn policy_of(folder: &LiveFolder) -> NetworkPolicy {
    folder_policy(&Grant::stored(folder), OWN).unwrap()
}

fn yes(folder: &LiveFolder, records: &[EntrySends]) {
    give(folder, PersonAtTerminal::stated_by_the_caller(), records).unwrap();
}

fn check(folder: &LiveFolder, records: &[EntrySends]) -> Check {
    Grant::stored(folder).check(records, OWN)
}

fn needs(result: Check) -> Vec<EntrySends> {
    match result {
        Check::Needs(records) => records,
        other => panic!("expected records that need a yes, got {other:?}"),
    }
}

fn origin(item: &str) -> Origin {
    AllowItem::parse(item).unwrap().origin()
}

fn denied(result: Result<CompileResult, MdsError>) -> String {
    let error = result.map(|done| done.warnings).unwrap_err().serialize();
    assert_eq!(error.code, "mds::network_denied", "{error:?}");
    error.message
}

// ── No yes, the yes, and what is new ────────────────────────────────────────

/// A folder with no yes sends nothing. Control: after the yes the request arrives.
#[test]
fn no_yes_gives_a_policy_that_sends_nothing() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let files = one(&server.url("/a"), "");
    let records = list(&files);
    assert_eq!(needs(check(&folder, &records)), records);
    denied(compile(&policy_of(&folder), &files, &[]));
    assert_eq!(server.count(), 0);
    yes(&folder, &records);
    assert_eq!(check(&folder, &records), Check::Allowed);
    compile(&policy_of(&folder), &files, &[]).unwrap();
    assert_eq!(server.count(), 1);
}

/// After the yes, a template adds a local file to an allowed URL. The source gets
/// no request and the page waits for a yes. Control: the allowed request arrives.
#[test]
fn a_file_value_added_after_the_yes_sends_nothing() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let before = one(&server.url("/a"), "");
    yes(&folder, &list(&before));
    let after = one(&server.url("/a/{{cfg.id}}"), "  cfg: ./cfg.json\n");
    assert_eq!(needs(check(&folder, &list(&after))), list(&after));
    denied(compile(&policy_of(&folder), &after, &[]));
    assert_eq!(server.count(), 0);
    compile(&policy_of(&folder), &before, &[]).unwrap();
    assert_eq!(server.count(), 1);
    // The yes holds exactly what the person saw: the new part was not in the list.
    yes(&folder, &list(&before));
    assert_eq!(needs(check(&folder, &list(&after))), list(&after));
    yes(&folder, &list(&after));
    compile(&policy_of(&folder), &after, &[]).unwrap();
    assert_eq!(server.count(), 2);
}

/// A file value that reaches a URL through a second name, an import or a header
/// sends nothing. Control: the allowed request arrives, and each way does after its yes.
#[test]
fn a_file_value_through_another_way_sends_nothing() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let url = server.url("/a");
    let allowed = one(&url, "");
    yes(&folder, &list(&allowed));
    let second = page(&format!(
        "---\ndata:\n  second: ./cfg.json\n  u: {{url: '{url}/{{{{second.id}}}}'}}\n---\n{{{{u.id}}}}\n"
    ));
    let mut imported = page("@import \"./lib.mds\" as lib\n{{lib.f()}}\n");
    imported[2].1 = format!(
        "---\ntype: mds\ndata:\n  k: ./cfg.json\n  u: {{url: '{url}/{{{{k.id}}}}'}}\n---\n@define f():\n{{{{u.id}}}}\n@end\n"
    );
    let header = page(&format!(
        "---\ndata:\n  cfg: ./cfg.json\n  u: {{url: '{url}', headers: {{x-id: '{{{{cfg.id}}}}'}}}}\n---\n{{{{u.id}}}}\n"
    ));
    let ways = [second, imported, header];
    for (number, files) in ways.iter().enumerate() {
        let records = list(files);
        assert_eq!(needs(check(&folder, &records)), records, "way {number}");
        let message = denied(compile(&policy_of(&folder), files, &[]));
        assert!(message.contains("closed-list"), "way {number}: {message}");
        assert_eq!(server.count(), 0, "way {number}");
    }
    compile(&policy_of(&folder), &allowed, &[]).unwrap();
    assert_eq!(server.count(), 1);
    for (number, files) in ways.iter().enumerate() {
        yes(&folder, &list(files));
        compile(&policy_of(&folder), files, &[]).unwrap();
        assert_eq!(server.count(), number + 2, "control: way {number}");
    }
}

/// A redirect to an origin that the yes does not name stops before it is sent.
/// Control: the allowed request arrives, and with a record of the new origin both do.
#[test]
fn a_redirect_to_a_new_origin_sends_nothing_there() {
    let world = World::new();
    let target = Server::start();
    let source = Server::redirecting(&target.url("/b"));
    let folder = world.folder("notes");
    let files = one(&source.url("/a"), "");
    let records = list(&files);
    yes(&folder, &records);
    denied(compile(&policy_of(&folder), &files, &[]));
    assert_eq!((source.count(), target.count()), (1, 0));

    let mut both = records.clone();
    both.extend(list(&one(&target.url("/b"), "")));
    yes(&folder, &both);
    compile(&policy_of(&folder), &files, &[]).unwrap();
    assert_eq!((source.count(), target.count()), (2, 1));

    // The entry gets a new address: the older origins of the entry are not kept.
    let moved = list(&one("https://moved.example/a", ""));
    yes(&folder, &moved);
    assert_eq!(check(&folder, &moved), Check::Allowed);
    assert_eq!(needs(check(&folder, &records)), records);
}

/// A new folder at the same path does not get the old yes, also through a folder
/// that was opened before.
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows gives a new folder the creation time of the folder that had its name"
)]
fn a_new_folder_at_the_same_path_does_not_get_the_old_yes() {
    let (world, server) = (World::new(), Server::start());
    let path = world.path("notes");
    let old = world.state().live(&path).unwrap();
    let files = one(&server.url("/a"), "");
    let records = list(&files);
    yes(&old, &records);
    compile(&policy_of(&old), &files, &[]).unwrap();
    assert_eq!(server.count(), 1);

    // The old folder stays, so the new one can not take its identity again.
    fs::rename(&path, world.temp.path().join("old")).unwrap();
    thread::sleep(Duration::from_millis(20));
    fs::create_dir(&path).unwrap();
    for folder in [&old, &world.state().live(&path).unwrap()] {
        assert_eq!(needs(check(folder, &records)), records);
        denied(compile(&policy_of(folder), &files, &[]));
    }
    assert_eq!(server.count(), 1);
    let error = give(&old, PersonAtTerminal::stated_by_the_caller(), &records).unwrap_err();
    assert!(matches!(error, TrustError::Changed), "{error:?}");
}

/// Folder B names an address that folder A has answers of. B gets no value from
/// them with no yes, and gets it after a yes.
#[test]
fn a_folder_gets_no_stored_value_without_its_own_yes() {
    let world = World::new();
    let (a, b) = (world.folder("a"), world.folder("b"));
    let files = one("https://a.example/a", "");
    let records = list(&files);
    yes(&a, &records);
    let mut given = HashMap::new();
    let Ok(Driven::Missing(requests)) = from_given(&policy_of(&a), &files, &given, &[]) else {
        panic!("the request has no answer yet");
    };
    for request in requests {
        let response = Response::http(200, Vec::new(), br#"{"id":"kept"}"#.to_vec());
        given.insert(request.id(), response);
    }
    let value = |folder: &LiveFolder| from_given(&policy_of(folder), &files, &given, &[]);
    assert!(matches!(value(&a), Ok(Driven::Done(_))));
    let error = value(&b).map(|_| ()).unwrap_err().serialize();
    assert_eq!(error.code, "mds::network_denied", "{error:?}");
    yes(&b, &records);
    assert!(matches!(value(&b), Ok(Driven::Done(_))));
}

/// A folder inside, around or linked to a live folder is refused.
#[test]
fn a_folder_that_meets_a_live_folder_is_refused() {
    let world = World::new();
    let (outer, live, inner) = (
        world.folder("p"),
        world.folder("p/q"),
        world.folder("p/q/r"),
    );
    let _held = live.claim(Starter::Window).unwrap();
    // Only the unix block below adds to the list.
    #[cfg_attr(windows, allow(unused_mut))]
    let mut others = vec![(outer, Relation::Around), (inner, Relation::Inside)];
    #[cfg(unix)]
    {
        let link = world.temp.path().join("link");
        std::os::unix::fs::symlink(world.temp.path().join("p/q/r"), &link).unwrap();
        others.push((world.state().live(&link).unwrap(), Relation::Inside));
    }
    for (folder, expected) in others {
        let error = folder.claim(Starter::Window).unwrap_err();
        assert!(
            matches!(error, StateError::Held { relation, .. } if relation == expected),
            "{error:?}"
        );
    }
    world.folder("beside").claim(Starter::Window).unwrap();
}

// ── Free text ───────────────────────────────────────────────────────────────

/// A page whose URL takes the answer of the question `q`.
fn asking(url: &str, rule: &str) -> [(&'static str, String); 3] {
    page(&format!(
        "---\ndata:\n  u: {{url: '{url}/{{{{ask.q}}}}'}}\nask:\n  q: {rule}\n---\n{{{{u.id}}}}\n"
    ))
}

/// A free answer in a URL is refused with no yes and at 201 characters. With a
/// yes that names it, 200 characters pass.
#[test]
fn a_free_answer_needs_a_yes_and_at_most_200_characters() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let files = asking(&server.url("/a"), "text");
    let (short, long) = ("a".repeat(200), "a".repeat(201));
    denied(compile(&policy_of(&folder), &files, &[("q", &short)]));
    assert_eq!(server.count(), 0);
    yes(&folder, &list(&files));
    assert!(compile(&policy_of(&folder), &files, &[("q", &long)]).is_err());
    assert_eq!(server.count(), 0);
    compile(&policy_of(&folder), &files, &[("q", &short)]).unwrap();
    assert_eq!(server.count(), 1);
}

/// A yes for a choice list is no yes for free text.
#[test]
fn a_yes_for_a_choice_list_is_none_for_free_text() {
    let world = World::new();
    let folder = world.folder("notes");
    let listed = list(&asking("https://a.example", "[a, b]"));
    let free = list(&asking("https://a.example", "text"));
    yes(&folder, &listed);
    assert_eq!(check(&folder, &listed), Check::Allowed);
    assert_eq!(needs(check(&folder, &free)), free);
}

/// The page of two entries: `a` with the headers `a_more`, and `b`, whose URL takes a
/// value of `a` and a free answer.
fn two(a_more: &str) -> [(&'static str, String); 3] {
    page(&format!(
        "---\ndata:\n  a:\n    url: 'https://a.example/a'\n{a_more}  b: 'https://b.example/{{{{a.id}}}}/{{{{ask.q}}}}'\nask:\n  q: text\n---\n{{{{b.id}}}}\n"
    ))
}

const SECRET: &str = "    headers: {authorization: {secret: KEY, prefix: ''}}\n";

fn with_key(policy: NetworkPolicy) -> NetworkPolicy {
    let value = SecretValue::new("key-value".to_owned()).unwrap();
    let secret = Secret::new("KEY", value, origin("a.example")).unwrap();
    policy.with_secret(secret).unwrap()
}

fn free_with_secret(result: Check) {
    let expected = Refused::FreeAnswer {
        question: "q".to_owned(),
        origin: origin("b.example"),
        secret: true,
    };
    assert_eq!(result, Check::Refused(expected));
}

/// A free answer with a secret, in the same request or through another entry,
/// can not get a yes.
#[test]
fn a_free_answer_with_a_secret_gets_no_yes() {
    let world = World::new();
    let folder = world.folder("notes");
    let same = list(&page(
        "---\ndata:\n  b:\n    url: 'https://b.example/{{ask.q}}'\n    headers: {authorization: {secret: KEY, prefix: ''}}\nask:\n  q: text\n---\n{{b.id}}\n",
    ));
    let through = list(&two(SECRET));
    for records in [same, through] {
        free_with_secret(check(&folder, &records));
        let error = give(&folder, PersonAtTerminal::stated_by_the_caller(), &records);
        assert!(
            matches!(
                error,
                Err(TrustError::Refused(Refused::FreeAnswer {
                    secret: true,
                    ..
                }))
            ),
            "{error:?}"
        );
        assert_eq!(needs_nothing_stored(&folder), 0);
    }
    // Control: the same two entries with no secret get a yes.
    yes(&folder, &list(&two("")));
    assert_eq!(check(&folder, &list(&two(""))), Check::Allowed);
}

/// The number of records that the stored yes covers of the list with no secret.
fn needs_nothing_stored(folder: &LiveFolder) -> usize {
    let records = list(&two(""));
    let waiting = match check(folder, &records) {
        Check::Allowed => 0,
        other => needs(other).len(),
    };
    records.len() - waiting
}

/// A record with a free answer that a later yes joins to a secret is never in a
/// policy. Control: before the secret, the policy permits it.
#[test]
fn a_record_that_gets_a_secret_leaves_the_policy() {
    let world = World::new();
    let folder = world.folder("notes");
    let plain = two("");
    yes(&folder, &list(&plain));
    let answer = |policy: &NetworkPolicy, files: &Files| {
        let mut given = HashMap::new();
        let first = from_given(policy, files, &given, &[("q", "v")]);
        let Ok(Driven::Missing(requests)) = first else {
            return first;
        };
        for request in requests {
            let response = Response::http(200, Vec::new(), br#"{"id":"1"}"#.to_vec());
            given.insert(request.id(), response);
        }
        from_given(policy, files, &given, &[("q", "v")])
    };
    let second = answer(&policy_of(&folder), &plain);
    assert!(matches!(second, Ok(Driven::Missing(_))));

    let secret = two(SECRET);
    let a_alone: Vec<_> = list(&secret)
        .into_iter()
        .filter(|record| record.entry == "a")
        .collect();
    yes(&folder, &a_alone);
    free_with_secret(check(&folder, &list(&secret)));
    let error = answer(&with_key(policy_of(&folder)), &secret)
        .map(|_| ())
        .unwrap_err()
        .serialize();
    assert_eq!(error.code, "mds::network_denied", "{error:?}");
    assert!(error.message.contains("entry \"b\""), "{error:?}");
}

// ── A run with --allow-net ──────────────────────────────────────────────────

fn run(items: &[String], start: &[EntrySends]) -> Grant {
    let items: Vec<_> = items
        .iter()
        .map(|item| AllowItem::parse(item).unwrap())
        .collect();
    Grant::for_run(&items, start).unwrap()
}

/// The list covers the records of the start list whose origin is in it. The stored yes
/// is not used, and nothing is stored.
#[test]
fn an_origin_list_covers_the_start_list_and_stores_nothing() {
    let (world, listed, other) = (World::new(), Server::start(), Server::start());
    let folder = world.folder("notes");
    let first = one(&listed.url("/a"), "");
    let second = one(&other.url("/b"), "");
    let start: Vec<_> = [list(&first), list(&second)].concat();
    let grant = run(&[listed.url("")], &start);
    assert_eq!(grant.check(&list(&first), OWN), Check::Allowed);
    assert_eq!(needs(grant.check(&list(&second), OWN)), list(&second));
    let policy = folder_policy(&grant, OWN).unwrap();
    compile(&policy, &first, &[]).unwrap();
    denied(compile(&policy, &second, &[]));
    assert_eq!((listed.count(), other.count()), (1, 0));
    assert_eq!(needs(check(&folder, &list(&first))), list(&first));

    yes(&folder, &list(&second));
    let grant = run(&[listed.url("")], &start);
    assert_eq!(needs(grant.check(&list(&second), OWN)), list(&second));
    denied(compile(&folder_policy(&grant, OWN).unwrap(), &second, &[]));
    assert_eq!(other.count(), 0);

    // What the start list did not have is new, also below a listed origin.
    let later = one(&listed.url("/a/{{cfg.id}}"), "  cfg: ./cfg.json\n");
    assert_eq!(needs(grant.check(&list(&later), OWN)), list(&later));
}

/// A free answer is refused in such a run, as its own case: the question, the origin and
/// the way out. Control: an answer from a choice list passes in the same kind of run.
#[test]
fn an_origin_list_refuses_a_free_answer_and_says_the_way_out() {
    let server = Server::start();
    let free = asking(&server.url("/secret-path"), "text");
    let listed = asking(&server.url("/secret-path"), "[billing, search]");
    let item = server.url("");

    let grant = run(std::slice::from_ref(&item), &list(&free));
    let Check::Refused(refused) = grant.check(&list(&free), OWN) else {
        panic!("a refusal");
    };
    assert_eq!(
        refused,
        Refused::FreeAnswer {
            question: "q".to_owned(),
            origin: origin(&item),
            secret: false,
        }
    );
    assert_eq!(
        refused.to_string(),
        format!(
            "The address {item} takes free text from the question `q`. \
             `--allow-net` does not permit free text. Give the question a choice list, \
             or give the yes on a computer with a person."
        )
    );
    let policy = folder_policy(&grant, OWN).unwrap();
    denied(compile(&policy, &free, &[("q", "billing")]));
    assert_eq!(server.count(), 0);

    let grant = run(&[item], &list(&listed));
    assert_eq!(grant.check(&list(&listed), OWN), Check::Allowed);
    let policy = folder_policy(&grant, OWN).unwrap();
    compile(&policy, &listed, &[("q", "billing")]).unwrap();
    assert_eq!(server.count(), 1);
}

// ── The own address, methods and limits ─────────────────────────────────────

/// The own address is refused in each form that reaches this computer, at each build of
/// the policy. Control: with another own port, the same yes opens the address.
#[test]
fn the_own_address_is_never_a_source() {
    let world = World::new();
    let folder = world.folder("notes");
    let own = 4321;
    for host in [
        "127.0.0.1",
        "127.0.0.2",
        "[::1]",
        "0.0.0.0",
        "[::]",
        "[::ffff:7f00:1]",
    ] {
        let url = format!("http://{host}:{own}/a");
        let records = list(&one(&url, ""));
        yes(&folder, &records);
        let grant = Grant::stored(&folder);
        let address: SocketAddr = format!("{host}:{own}").parse().unwrap();
        let refused = Refused::OwnAddress {
            origin: records[0].origin.clone(),
        };
        assert_eq!(
            grant.check(&records, own),
            Check::Refused(refused),
            "{host}"
        );
        let closed = folder_policy(&grant, own).unwrap();
        assert!(closed.check_address(address).is_err(), "{host}");
        assert!(
            closed.check_allow_list(&records[0].origin).is_err(),
            "{host}"
        );
        assert_eq!(grant.check(&records, own + 1), Check::Allowed, "{host}");
        let open = folder_policy(&grant, own + 1).unwrap();
        assert!(open.check_address(address).is_ok(), "control: {host}");
    }
}

/// A name such as `localhost` can not open the own address, also with a yes.
#[test]
fn a_name_does_not_open_the_own_address() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let named = one(&format!("http://localhost:{}/a", server.port), "");
    yes(&folder, &list(&named));
    let grant = Grant::stored(&folder);
    let policy = folder_policy(&grant, server.port).unwrap();
    for address in [
        format!("127.0.0.1:{}", server.port),
        format!("[::1]:{}", server.port),
    ] {
        assert!(policy.check_address(address.parse().unwrap()).is_err());
    }
    assert!(compile(&policy, &named, &[]).is_err());
    assert_eq!(server.count(), 0);
    // Control: the address written as an IP, when it is not the own one.
    let written = one(&server.url("/a"), "");
    yes(&folder, &list(&written));
    compile(&policy_of(&folder), &written, &[]).unwrap();
    assert_eq!(server.count(), 1);
}

/// Only GET and HEAD can get a yes.
#[test]
fn an_effect_method_gets_no_yes() {
    let world = World::new();
    let folder = world.folder("notes");
    for method in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
        let records = list(&page(&format!(
            "---\ndata:\n  u: {{url: 'https://a.example/a', method: {method}}}\n---\n{{{{u.id}}}}\n"
        )));
        let Check::Refused(Refused::Method { method: seen, .. }) = check(&folder, &records) else {
            panic!("{method}: a refusal");
        };
        assert_eq!(seen.as_str(), method);
        let error = give(&folder, PersonAtTerminal::stated_by_the_caller(), &records);
        assert!(
            matches!(error, Err(TrustError::Refused(Refused::Method { .. }))),
            "{method}: {error:?}"
        );
    }
    for (method, more) in [("GET", ""), ("HEAD", ", envelope: true")] {
        let records = list(&page(&format!(
            "---\ndata:\n  u: {{url: 'https://a.example/a', method: {method}{more}}}\n---\n{{{{u.status}}}}\n"
        )));
        yes(&folder, &records);
        assert_eq!(check(&folder, &records), Check::Allowed, "{method}");
    }
}

/// The policy has no method grant and has strict origins: with a yes too, a request with
/// a secret takes no value of another origin. Control: of the same origin it does.
#[test]
fn the_policy_has_strict_origins_and_no_method_grant() {
    let world = World::new();
    let folder = world.folder("notes");
    let from = |first: &str| {
        page(&format!(
            "---\ndata:\n  c: 'https://{first}/c'\n  d:\n    url: 'https://a.example/{{{{c.id}}}}'\n{SECRET}---\n{{{{d.id}}}}\n"
        ))
    };
    let second = |files: &Files| {
        yes(&folder, &list(files));
        let policy = with_key(policy_of(&folder));
        assert!(policy.check_method(mds::Method::Get).is_ok());
        assert!(policy.check_method(mds::Method::Post).is_err());
        let mut given = HashMap::new();
        match from_given(&policy, files, &given, &[]) {
            Ok(Driven::Missing(requests)) => {
                for request in requests {
                    let response = Response::http(200, Vec::new(), br#"{"id":"1"}"#.to_vec());
                    given.insert(request.id(), response);
                }
                from_given(&policy, files, &given, &[])
            }
            other => other,
        }
    };
    let error = second(&from("b.example"))
        .map(|_| ())
        .unwrap_err()
        .serialize();
    assert!(error.message.contains("reference-origin"), "{error:?}");
    assert!(matches!(second(&from("a.example")), Ok(Driven::Missing(_))));
}

/// `count` records of at most 64 origins.
fn many(count: usize) -> Vec<EntrySends> {
    spread(count, 64)
}

/// `count` records of at most `origins` origins.
fn spread(count: usize, origins: usize) -> Vec<EntrySends> {
    (0..count)
        .map(|number| {
            let origin = origin(&format!("h{}.example", number % origins));
            EntrySends::new("main.mds", format!("e{number}"), origin, mds::Method::Get)
        })
        .collect()
}

/// A yes holds at most the 64 origins that one policy can hold: one origin more is
/// refused, and the yes of before still gives a policy.
#[test]
fn a_yes_with_too_many_origins_is_refused_and_the_folder_goes_on() {
    let world = World::new();
    let folder = world.folder("notes");
    let all = spread(65, 65);
    yes(&folder, &all[..64]);
    let person = PersonAtTerminal::stated_by_the_caller();
    let error = give(&folder, person, &all[64..]).unwrap_err();
    assert!(matches!(error, TrustError::TooMany { .. }), "{error:?}");
    assert_eq!(check(&folder, &all[..64]), Check::Allowed);
    folder_policy(&Grant::stored(&folder), OWN).unwrap();

    // A file that another program wrote: the limit of the core is a typed error.
    let file = subfolder(&world).join("yes.json");
    let text = fs::read_to_string(&file).unwrap();
    let start = text.find("\"records\":[").unwrap() + "\"records\":[".len();
    let first = &text[start..start + text[start..].find('}').unwrap() + 1];
    let more = first.replace("//h0.", "//h64.");
    assert_ne!(first, more);
    fs::write(&file, text.replacen(first, &format!("{first},{more}"), 1)).unwrap();
    let error = folder_policy(&Grant::stored(&folder), OWN).unwrap_err();
    assert!(
        matches!(error, PolicyRefused(mds::PolicyError::TooManyItems)),
        "{error:?}"
    );
}

/// A yes holds at most 1,024 records.
#[test]
fn a_yes_over_a_limit_is_refused() {
    let world = World::new();
    let folder = world.folder("notes");
    let person = PersonAtTerminal::stated_by_the_caller;
    let error = give(&folder, person(), &many(1025)).unwrap_err();
    assert!(matches!(error, TrustError::TooMany { .. }), "{error:?}");
    // The limit is checked before the work, also for one record that comes many times.
    let same = vec![many(1).remove(0); 1025];
    let error = give(&folder, person(), &same).unwrap_err();
    assert!(matches!(error, TrustError::TooMany { .. }), "{error:?}");
    yes(&folder, &many(1024));

    // A file with more records than a yes can hold is no yes.
    let file = subfolder(&world).join("yes.json");
    let good = fs::read_to_string(&file).unwrap();
    let start = good.find("\"records\":[").unwrap() + "\"records\":[".len();
    let first = &good[start..start + good[start..].find('}').unwrap() + 1];
    fs::write(&file, good.replacen(first, &format!("{first},{first}"), 1)).unwrap();
    assert_eq!(needs(check(&folder, &many(1))), many(1));
    fs::write(&file, &good).unwrap();
    assert_eq!(check(&folder, &many(1)), Check::Allowed, "control: 1,024");

    let mut one_more = many(1025);
    one_more.drain(..1024);
    let error = give(&folder, person(), &one_more).unwrap_err();
    assert!(matches!(error, TrustError::TooMany { .. }), "{error:?}");
    let items = vec![AllowItem::parse("a.example").unwrap(); 65];
    let error = Grant::for_run(&items, &[]).unwrap_err();
    assert!(matches!(error, TrustError::TooMany { .. }), "{error:?}");
    Grant::for_run(&items[..64], &[]).unwrap();
}

// ── Change under a lock, and a damaged yes ──────────────────────────────────

/// Two changes at the same time both stay.
#[test]
fn two_yes_at_one_time_both_stay() {
    let world = World::new();
    let folder = world.folder("notes");
    let records = many(2);
    for round in 0..30 {
        remove(&folder).unwrap();
        assert_eq!(needs(check(&folder, &records)), records);
        let start = Barrier::new(2);
        thread::scope(|scope| {
            for record in records.chunks(1) {
                let (start, folder) = (&start, &folder);
                scope.spawn(move || {
                    start.wait();
                    yes(folder, record);
                });
            }
        });
        assert_eq!(check(&folder, &records), Check::Allowed, "round {round}");
    }
}

/// The one subfolder of a world with one live folder.
fn subfolder(world: &World) -> PathBuf {
    let base = world.temp.path().join("base");
    let root = mds_runtime::state::user_base(|_| Some(base.clone().into())).unwrap();
    let found: Vec<_> = fs::read_dir(root.join("mds").join("live"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    found[0].clone()
}

/// A change waits for the lock of the yes, for a fixed time only.
#[cfg(unix)]
#[test]
fn a_change_waits_for_the_lock_of_the_yes() {
    use std::os::fd::AsRawFd as _;

    let world = World::new();
    let folder = world.folder("notes");
    let lock = fs::File::create(subfolder(&world).join("yes.lock")).unwrap();
    // SAFETY: the descriptor is open for as long as `lock` lives.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let person = PersonAtTerminal::stated_by_the_caller();
    let given = give(&folder, person, &many(1));
    let removed = remove(&folder);
    for result in [given, removed] {
        assert!(
            matches!(result, Err(TrustError::State(StateError::Busy))),
            "{result:?}"
        );
    }
    drop(lock);
    yes(&folder, &many(1));
}

/// Each yes file that can not be trusted or read is no yes. Control: the good file.
#[test]
fn a_damaged_yes_file_is_no_yes() {
    let world = World::new();
    let folder = world.folder("notes");
    let records = list(&asking("https://a.example", "text"));
    yes(&folder, &records);
    let file = subfolder(&world).join("yes.json");
    let good = fs::read_to_string(&file).unwrap();
    let none = |case: &str| {
        assert_eq!(needs(check(&folder, &records)), records, "{case}");
        denied(compile(
            &policy_of(&folder),
            &asking("https://a.example", "text"),
            &[("q", "v")],
        ));
    };
    let damaged = [
        String::new(),
        good[..good.len() / 2].to_owned(),
        good.replace("\"version\":1", "\"version\":2"),
        good.replacen("\"identity\":\"", "\"identity\":\"x", 1),
        good.replacen('{', "{\"more\":1,", 1),
        good.replace("\"module\":", "\"more\":1,\"module\":"),
        good.replace("\"name\":", "\"more\":1,\"name\":"),
        good.replace("\"method\":\"GET\"", "\"method\":\"POST\""),
        good.replace("https://a.example:443", "https://a.example:443/p"),
        format!("{good}{}", " ".repeat(1024 * 1024)),
    ];
    for text in &damaged {
        assert_ne!(*text, good);
        fs::write(&file, text).unwrap();
        none(&text[..text.len().min(300)]);
    }
    fs::remove_file(&file).unwrap();
    none("no file");
    fs::create_dir(&file).unwrap();
    none("a folder in its place");
    fs::remove_dir(&file).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let copy = world.temp.path().join("yes-copy");
        fs::write(&copy, &good).unwrap();
        std::os::unix::fs::symlink(&copy, &file).unwrap();
        none("a link");
        fs::remove_file(&file).unwrap();
        fs::write(&file, &good).unwrap();
        for mode in [0o644, 0o000] {
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            none("a mode that is not private or not readable");
        }
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fs::write(&file, &good).unwrap();
    assert_eq!(check(&folder, &records), Check::Allowed, "control");
    remove(&folder).unwrap();
    assert_eq!(needs(check(&folder, &records)), records);
}
