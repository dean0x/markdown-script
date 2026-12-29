//! The values of a live folder: what stays on disk, what stays in memory, and how long
//! a value is good.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mds::{
    AllowItem, BadAnswer, CacheRule, DeclaredCache, RequestId, Response, Secret, SecretValue,
};
use mds_fetch::{Fetcher, Lookup};
use mds_runtime::refresh::{due, Change, Clock as _, Fault, Form, Timing, ValueError};
use mds_runtime::state::LiveFolder;
use mds_runtime::store::{lifetime, Answer, CacheRefused, Keep, Store};
use mds_runtime::trust;

mod support;
use support::live::{page, Hands, Live};
use support::{reply, Gate, Server, World};

const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);

fn id(number: u32) -> RequestId {
    RequestId::parse_hex(&format!("{number:064x}")).unwrap()
}

/// A time with whole milliseconds, the grain of a disk entry.
fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds)
}

fn answer(body: &str) -> Answer {
    Answer {
        response: Response::http(
            200,
            vec![("content-type".to_owned(), b"text/plain".to_vec())],
            body.as_bytes().to_vec(),
        ),
        fetched: at(10),
        checked: at(20),
        order: 1,
        turned: 0,
        etag: Some(b"\"tag-of-one\"".to_vec()),
    }
}

fn body(answer: &Answer) -> &[u8] {
    match &answer.response {
        Response::Http { body, .. } => body,
        other => panic!("expected an answer, got {other:?}"),
    }
}

/// A store with the value `number` of one user, kept as `keep` says.
fn put(store: &mut Store, number: u32, lifetime: Option<Duration>, keep: Keep, text: &str) {
    store.add_use("page.mds", id(number), lifetime).unwrap();
    store.put(id(number), answer(text), keep).unwrap();
}

/// Each file below the state folder that holds `needle`, in its name or in its bytes.
fn holding(world: &World, needle: &[u8]) -> Vec<PathBuf> {
    let has = |bytes: &[u8]| bytes.windows(needle.len()).any(|part| part == needle);
    world
        .state_files()
        .into_iter()
        .filter(|path| has(path.as_os_str().as_encoded_bytes()) || has(&fs::read(path).unwrap()))
        .collect()
}

/// The file of the value `number`.
fn entry_file(world: &World, number: u32) -> PathBuf {
    let name = id(number).as_hex();
    world
        .state_files()
        .into_iter()
        .find(|path| path.file_name().is_some_and(|file| file == name.as_str()))
        .unwrap_or_else(|| panic!("no file of value {number}"))
}

fn reopen(folder: &LiveFolder) -> Store {
    Store::open(folder).unwrap()
}

/// A restart gives each value of the disk with its answer, its times and its end. A value
/// past its end stays, and the store says that it is past.
#[test]
fn a_restart_gives_the_values_of_the_disk_with_their_old_times() {
    let world = World::new();
    let folder = world.folder("notes");
    let mut store = reopen(&folder);
    put(&mut store, 1, Some(HOUR), Keep::Disk, "kept");
    put(&mut store, 2, None, Keep::Disk, "for ever");
    drop(store);

    let store = reopen(&folder);
    let kept = store.answer(id(1)).unwrap();
    assert_eq!(body(kept), b"kept");
    assert_eq!((kept.fetched, kept.checked), (at(10), at(20)));
    assert_eq!(kept.etag.as_deref(), Some(b"\"tag-of-one\"".as_slice()));
    assert_eq!(store.end(id(1)), Some(at(20) + HOUR));
    assert!(!store.past_end(id(1), at(20) + HOUR - Duration::from_millis(1)));
    assert!(store.past_end(id(1), at(20) + HOUR));
    // The clock went back: the age of the value is not known.
    assert!(store.past_end(id(1), at(19)));
    assert_eq!(store.end(id(2)), None);
    assert!(!store.past_end(id(2), at(20) + HOUR * 10_000));
    assert_eq!(store.len(), 2);
    assert!(!store.used(id(1)), "no page named it yet");
}

/// An entry that is damaged, of another name, of another format, too large or open to
/// other users is no entry, and the others stay. Control: the good one loads.
#[test]
fn an_entry_that_can_not_be_trusted_is_no_entry() {
    let world = World::new();
    let folder = world.folder("notes");
    let mut store = reopen(&folder);
    for number in 1..=8 {
        put(&mut store, number, Some(HOUR), Keep::Disk, "a value");
    }
    drop(store);

    let good = fs::read(entry_file(&world, 1)).unwrap();
    let write = |number: u32, bytes: &[u8]| fs::write(entry_file(&world, number), bytes).unwrap();
    write(2, b"not an entry");
    // The body is shorter than the header says, then longer.
    let second = fs::read(entry_file(&world, 3)).unwrap();
    write(3, &second[..second.len() - 1]);
    let third = fs::read(entry_file(&world, 4)).unwrap();
    write(4, &[third.as_slice(), b"x"].concat());
    // The bytes of one entry under the name of another.
    write(5, &good);
    let fourth = String::from_utf8(fs::read(entry_file(&world, 6)).unwrap()).unwrap();
    write(
        6,
        fourth
            .replacen("\"version\":1", "\"version\":2", 1)
            .as_bytes(),
    );
    let large = entry_file(&world, 7);
    let file = fs::OpenOptions::new().write(true).open(large).unwrap();
    file.set_len(12 * 1024 * 1024).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let open = fs::Permissions::from_mode(0o644);
        fs::set_permissions(entry_file(&world, 8), open).unwrap();
    }
    // Names that are not names of an entry.
    let first = entry_file(&world, 1);
    let values = first.parent().unwrap();
    fs::write(values.join("notes.txt"), &good).unwrap();
    fs::write(values.join("z".repeat(64)), &good).unwrap();
    fs::create_dir(values.join(id(9).as_hex())).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(entry_file(&world, 1), values.join(id(10).as_hex())).unwrap();

    let store = reopen(&folder);
    assert_eq!(body(store.answer(id(1)).unwrap()), b"a value");
    let unix_only = u32::from(!cfg!(unix));
    for number in 2..=10 {
        let loads = number == 8 && unix_only == 1;
        assert_eq!(store.answer(id(number)).is_some(), loads, "value {number}");
    }
    assert_eq!(store.len(), 1 + unix_only as usize);
}

/// A value in memory only leaves no name and no byte of it in a file. Control: a value on
/// disk leaves both.
#[test]
fn a_value_in_memory_only_is_in_no_file() {
    let world = World::new();
    let folder = world.folder("notes");
    let mut store = reopen(&folder);
    put(&mut store, 0xfeed, Some(HOUR), Keep::Disk, "open-body");
    put(&mut store, 0xbeef, Some(HOUR), Keep::Memory, "hidden-body");
    assert_eq!(body(store.answer(id(0xbeef)).unwrap()), b"hidden-body");

    assert!(holding(&world, b"hidden-body").is_empty());
    assert!(holding(&world, id(0xbeef).as_hex().as_bytes()).is_empty());
    assert_eq!(holding(&world, b"open-body").len(), 1);
    assert_eq!(
        holding(&world, id(0xfeed).as_hex().as_bytes()),
        holding(&world, b"open-body")
    );

    // A value that must now stay in memory loses its file.
    store
        .put(id(0xfeed), answer("open-body"), Keep::Memory)
        .unwrap();
    assert!(holding(&world, b"open-body").is_empty());
    assert!(holding(&world, id(0xfeed).as_hex().as_bytes()).is_empty());
    drop(store);
    assert_eq!(reopen(&folder).len(), 0);
}

/// Each file of a value, and the folder of the values, are for the owner alone.
#[cfg(unix)]
#[test]
fn the_files_of_the_values_are_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let world = World::new();
    let folder = world.folder("notes");
    let mut store = reopen(&folder);
    put(&mut store, 1, Some(HOUR), Keep::Disk, "private");
    let file = entry_file(&world, 1);
    let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(file.parent().unwrap()), 0o700);
}

/// The lifetime of a `cache:` value: the written duration, 10 minutes with no key, no end
/// with `forever`, and a refusal of `off` and of less than 5 seconds.
#[test]
fn a_cache_key_gives_the_lifetime_of_a_value() {
    let ttl = |seconds| Some(CacheRule::Ttl(Duration::from_secs(seconds)));
    let ten = Some(10 * MINUTE);
    let cases = [
        (None, true, Ok(ten)),
        (ttl(3600), false, Ok(Some(HOUR))),
        // One entry wrote an hour and one wrote nothing: the shorter one counts.
        (ttl(3600), true, Ok(ten)),
        (ttl(60), true, Ok(Some(MINUTE))),
        (Some(CacheRule::Forever), false, Ok(None)),
        (Some(CacheRule::Forever), true, Ok(ten)),
        (ttl(5), false, Ok(Some(Duration::from_secs(5)))),
        (ttl(4), false, Err(CacheRefused::TooShort)),
        (ttl(0), true, Err(CacheRefused::TooShort)),
        (Some(CacheRule::Off), false, Err(CacheRefused::Off)),
        (Some(CacheRule::Off), true, Err(CacheRefused::Off)),
    ];
    for (rule, unset, expected) in cases {
        let declared = DeclaredCache::new(rule, unset);
        assert_eq!(lifetime(declared), expected, "{declared:?}");
    }
}

/// The end of a value follows the shortest lifetime of the pages that use it now. With no
/// page left, the last one stays.
#[test]
fn the_shortest_lifetime_of_the_users_counts() {
    let world = World::new();
    let mut store = reopen(&world.folder("notes"));
    put(&mut store, 1, Some(HOUR), Keep::Disk, "a");
    store.add_use("short.mds", id(1), Some(MINUTE)).unwrap();
    store.add_use("ever.mds", id(1), None).unwrap();
    assert_eq!(store.end(id(1)), Some(at(20) + MINUTE));
    store.drop_user("short.mds");
    assert_eq!(store.end(id(1)), Some(at(20) + HOUR));
    // The set of a page replaces what the page used before.
    store.set_uses("page.mds", &[]).unwrap();
    assert_eq!(store.end(id(1)), None);
    assert!(store.used(id(1)));
    store
        .set_uses("page.mds", &[(id(1), Some(2 * MINUTE))])
        .unwrap();
    assert_eq!(store.end(id(1)), Some(at(20) + 2 * MINUTE));
    store.drop_user("ever.mds");
    store.drop_user("page.mds");
    assert!(!store.used(id(1)));
    assert_eq!(store.end(id(1)), Some(at(20) + 2 * MINUTE));
}

// ── A new value ─────────────────────────────────────────────────────────────

/// A JSON answer whose `id` is `value`, with the headers `more`.
fn json(value: &str, more: &[(&str, &str)]) -> String {
    let mut headers = vec![("content-type", "application/json")];
    headers.extend_from_slice(more);
    reply("200 OK", &headers, &format!(r#"{{"id":"{value}"}}"#))
}

/// A page that shows the `id` of the value of `url`, which is good for a minute.
fn one(url: &str) -> String {
    page(&[format!("u: {{url: '{url}', cache: 1m}}")], "{{u.id}}")
}

/// [`one`] with another name of its entry, so one yes can hold both pages.
fn two(url: &str) -> String {
    page(&[format!("v: {{url: '{url}', cache: 1m}}")], "{{v.id}}")
}

/// A server whose answer the test sets.
fn switched(first: String) -> (Server, Arc<Mutex<String>>) {
    let answer = Arc::new(Mutex::new(first));
    let now = Arc::clone(&answer);
    let server = Server::scripted(move |_| now.lock().unwrap().clone());
    (server, answer)
}

/// A server that answers `first` once, then waits at `gate` and answers `later`.
fn held_back(gate: &Gate, first: String, later: String) -> Server {
    let (gate, count) = (gate.clone(), AtomicUsize::new(0));
    Server::scripted(move |_| {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            return first.clone();
        }
        gate.pass();
        later.clone()
    })
}

/// A live folder whose page `p.mds` is permitted and compiled once.
fn compiled(world: &World, clock: &Arc<Hands>, page: &str) -> (Live, RequestId) {
    let mut live = Live::open(world, "folder", clock);
    live.allow(page);
    live.compile("p.mds", page).unwrap();
    let id = live.requests(page)[0].id();
    (live, id)
}

#[test]
fn a_direct_call_sends_one_conditional_request_and_a_304_moves_the_check_time_only() {
    let (world, clock) = (World::new(), Hands::new());
    let server = Server::scripted(|head| {
        if head.contains("if-none-match") {
            reply("304 Not Modified", &[("etag", "\"v2\"")], "")
        } else {
            json("1", &[("etag", "\"v1\"")])
        }
    });
    let text = one(&server.url("/a"));
    let (live, id) = compiled(&world, &clock, &text);
    let first = live.first("p.mds", &text).unwrap();
    assert_eq!(server.count(), 1);

    clock.pass(100);
    let outcome = live.values.refresh(live.mark, id).unwrap();
    assert_eq!(server.count(), 2);
    assert!(server.heads()[1].contains("if-none-match: \"v1\""));
    assert_eq!(outcome.change, Change::Unchanged);
    let value = outcome.value.unwrap();
    assert_eq!(value.checked, first.checked + Duration::from_secs(100));
    assert_eq!(value.fetched, first.fetched);
    assert_eq!(value.response, first.response);
    assert_eq!(value.end, Some(value.checked + MINUTE));

    clock.pass(100);
    live.values.refresh(live.mark, id).unwrap();
    assert!(server.heads()[2].contains("if-none-match: \"v2\""));
}

#[test]
fn two_calls_for_one_value_at_one_time_send_one_request() {
    let (world, clock, gate) = (World::new(), Hands::new(), Gate::default());
    let server = held_back(&gate, json("1", &[]), json("2", &[]));
    let (live, id) = compiled(&world, &clock, &one(&server.url("/a")));

    let before = clock.wall();
    let first = live.values.start_refresh(live.mark, id).unwrap();
    server.wait_for(2);
    let second = live.values.start_refresh(live.mark, id).unwrap();
    clock.pass(7);
    gate.open();
    let outcome = first.wait().unwrap();
    assert_eq!(outcome.change, Change::Changed);
    assert_eq!(second.wait().unwrap(), outcome);
    // The check time is the moment before the send.
    assert_eq!(outcome.value.as_ref().unwrap().checked, before);
    assert_eq!(server.count(), 2);
}

#[test]
fn a_bad_answer_never_replaces_a_good_one() {
    let (world, clock) = (World::new(), Hands::new());
    let (server, answer) = switched(json("1", &[]));
    let text = one(&server.url("/a"));
    let (live, id) = compiled(&world, &clock, &text);
    let good = live.first("p.mds", &text).unwrap();

    let cut = reply(
        "200 OK",
        &[("content-type", "application/json")],
        "{\"id\":",
    );
    let bad = [
        (cut, Some(BadAnswer::Body)),
        (reply("500 Oops", &[], ""), Some(BadAnswer::Status(500))),
        (
            reply("404 Not Found", &[], ""),
            Some(BadAnswer::Status(404)),
        ),
        (String::new(), None),
    ];
    for (sent, fault) in bad {
        *answer.lock().unwrap() = sent;
        clock.pass(3600);
        let outcome = live.values.refresh(live.mark, id).unwrap();
        let Change::Faulted(Fault::Answer(found)) = outcome.change else {
            panic!("expected a fault, got {:?}", outcome.change);
        };
        match fault {
            Some(fault) => assert_eq!(found, fault),
            None => assert!(matches!(found, BadAnswer::Transport(_)), "{found:?}"),
        }
        let value = outcome.value.unwrap();
        assert_eq!(value.response, good.response);
        assert_eq!((value.fetched, value.checked), (good.fetched, good.checked));
        assert_eq!((value.end, value.past_end), (good.end, true));
        assert_eq!(value.fault, Some(Fault::Answer(found)));
    }

    *answer.lock().unwrap() = json("2", &[]);
    clock.pass(3600);
    let outcome = live.values.refresh(live.mark, id).unwrap();
    assert_eq!(outcome.change, Change::Changed);
    assert_eq!(outcome.value.unwrap().fault, None);
    assert_eq!(live.compile("p.mds", &text).unwrap(), "2");
}

#[test]
fn with_the_envelope_an_error_status_is_a_value_and_a_429_or_503_still_stops_the_origin() {
    let (world, clock) = (World::new(), Hands::new());
    let server = Server::scripted(|head| {
        if head.starts_with("get /a") {
            let headers = [("content-type", "application/json"), ("retry-after", "100")];
            reply("503 Busy", &headers, "{}")
        } else {
            json("1", &[])
        }
    });
    let entry = format!(
        "u: {{url: '{}', envelope: true, cache: 1m}}",
        server.url("/a")
    );
    let enveloped = page(&[entry], "{{u.status}}");
    let other = two(&server.url("/b"));
    let mut live = Live::open(&world, "folder", &clock);
    live.allow(&enveloped);
    live.allow(&other);

    assert_eq!(live.compile("a.mds", &enveloped).unwrap(), "503");
    let refused = live.first("b.mds", &other).unwrap_err();
    assert!(
        matches!(refused, ValueError::Wait { free_in, .. } if free_in == Duration::from_secs(100)),
        "{refused:?}"
    );
    assert_eq!(server.count(), 1);
    clock.pass(100);
    assert_eq!(live.compile("b.mds", &other).unwrap(), "1");
}

#[test]
fn a_redirect_that_turns_back_never_shows_the_old_target() {
    let (world, clock) = (World::new(), Hands::new());
    // The target of `/a`, and the value of `/h1`.
    let state = Arc::new(Mutex::new(("/h1", "old")));
    let now = Arc::clone(&state);
    let server = Server::scripted(move |head| {
        let (target, value) = *now.lock().unwrap();
        if head.starts_with("get /a") {
            reply("302 Found", &[("location", target)], "")
        } else if head.starts_with("get /h1") {
            json(value, &[])
        } else {
            json("new", &[])
        }
    });
    let text = one(&server.url("/a"));
    let (live, id) = compiled(&world, &clock, &text);
    assert_eq!(live.compile("p.mds", &text).unwrap(), "old");

    *state.lock().unwrap() = ("/h2", "old");
    clock.pass(100);
    live.values.refresh(live.mark, id).unwrap();
    assert_eq!(live.compile("p.mds", &text).unwrap(), "new");

    *state.lock().unwrap() = ("/h1", "newer");
    clock.pass(100);
    live.values.refresh(live.mark, id).unwrap();
    assert_eq!(live.compile("p.mds", &text).unwrap(), "newer");
}

#[test]
fn a_new_yes_or_policy_takes_each_name_until_a_compile_names_it_again() {
    let (world, clock) = (World::new(), Hands::new());
    let server = Server::replying(json("1", &[]));
    let text = one(&server.url("/a"));
    let (mut live, id) = compiled(&world, &clock, &text);
    let old = live.mark;

    live.permit();
    clock.pass(100);
    assert_eq!(live.values.refresh(old, id), Err(ValueError::Stale));
    assert_eq!(
        live.values.refresh(live.mark, id),
        Err(ValueError::NotNamed)
    );
    assert_eq!(live.values.due().now, Vec::new());
    assert_eq!(server.count(), 1);
    assert_eq!(live.compile("p.mds", &text).unwrap(), "1");
    assert_eq!(live.values.due().now, vec![id]);
    live.values.refresh(live.mark, id).unwrap();
    assert_eq!(server.count(), 2);

    // Another program changes the yes of the folder.
    trust::remove(&live.folder).unwrap();
    assert_eq!(live.values.refresh(live.mark, id), Err(ValueError::Stale));
    assert_eq!(server.count(), 2);
}

#[test]
fn a_send_that_runs_while_the_yes_goes_enters_no_answer() {
    for removed in [true, false] {
        let (world, clock, gate) = (World::new(), Hands::new(), Gate::default());
        let server = held_back(&gate, json("1", &[]), json("2", &[]));
        let (mut live, id) = compiled(&world, &clock, &one(&server.url("/a")));
        clock.pass(100);
        let pending = live.values.start_refresh(live.mark, id).unwrap();
        server.wait_for(2);
        if removed {
            trust::remove(&live.folder).unwrap();
        } else {
            live.permit();
        }
        gate.open();
        assert_eq!(pending.wait(), Err(ValueError::Stale), "removed: {removed}");

        let folder = Arc::clone(&live.folder);
        drop(live);
        let store = reopen(&folder);
        assert_eq!(body(store.answer(id).unwrap()), br#"{"id":"1"}"#);
    }
}

#[test]
fn a_value_of_a_secret_request_is_in_no_file() {
    let (world, clock) = (World::new(), Hands::new());
    let (server, root) = Server::secure(|head| {
        if head.starts_with("get /from") {
            json("marker-of-the-derived-answer", &[])
        } else if head.starts_with("get /echo") {
            let echo = [("x-echo", "hush-value-4711")];
            json("marker-of-the-echo-answer", &echo)
        } else if head.starts_with("get /closed") {
            json("marker-of-the-closed-answer", &[])
        } else {
            json("marker-of-the-open-answer", &[])
        }
    });
    let entry = format!(
        "u: {{url: '{}', headers: {{authorization: {{secret: KEY, prefix: ''}}}}}}",
        server.url("/closed").replace("http:", "https:")
    );
    let from = server.url("/from").replace("http:", "https:");
    let derived = format!("d: {{url: '{from}?x={{{{u.id}}}}'}}");
    let closed = page(&[entry, derived], "{{u.id}} {{d.id}}");
    let url = server.url("/echo").replace("http:", "https:");
    let echo = page(&[format!("w: {{url: '{url}'}}")], "{{w.id}}");
    let open = two(&server.url("/open").replace("http:", "https:"));
    let port = server.port;
    let mut live = Live::sending(&world, "folder", &clock, move |policy| {
        Fetcher::new(policy, std::slice::from_ref(&root))
    })
    .with_policy(move |policy| {
        let item = AllowItem::parse(&format!("https://127.0.0.1:{port}")).unwrap();
        let value = SecretValue::new("hush-value-4711".to_owned()).unwrap();
        let secret = Secret::new("KEY", value, item.origin()).unwrap();
        policy.with_secret(secret).unwrap()
    });
    live.allow(&closed);
    live.allow(&open);
    live.allow(&echo);
    assert_eq!(
        live.compile("closed.mds", &closed).unwrap(),
        "marker-of-the-closed-answer marker-of-the-derived-answer"
    );
    live.compile("open.mds", &open).unwrap();
    live.compile("echo.mds", &echo).unwrap();
    assert!(server.heads()[0].contains("authorization: hush-value-4711"));

    let id = live.requests(&closed)[0].id().as_hex();
    for needle in [
        "hush-value-4711",
        id.as_str(),
        "marker-of-the-closed-answer",
        "marker-of-the-derived-answer",
        "marker-of-the-echo-answer",
    ] {
        assert_eq!(holding(&world, needle.as_bytes()), Vec::<PathBuf>::new());
    }
    assert_eq!(holding(&world, b"marker-of-the-open-answer").len(), 1);
}

#[test]
fn an_answer_that_says_no_store_is_in_no_file() {
    let (world, clock) = (World::new(), Hands::new());
    let server = Server::scripted(|head| {
        if head.contains("if-none-match") {
            reply("304 Not Modified", &[], "")
        } else {
            let more = [("cache-control", "private, No-Store"), ("etag", "\"v1\"")];
            json("marker-of-no-store", &more)
        }
    });
    let (live, id) = compiled(&world, &clock, &one(&server.url("/a")));
    assert_eq!(
        holding(&world, b"marker-of-no-store"),
        Vec::<PathBuf>::new()
    );
    live.values.refresh(live.mark, id).unwrap();
    assert_eq!(
        holding(&world, b"marker-of-no-store"),
        Vec::<PathBuf>::new()
    );
}

#[test]
fn a_restart_with_no_network_gives_the_values_of_the_disk() {
    let (world, clock) = (World::new(), Hands::new());
    let server = Server::replying(json("1", &[]));
    let text = one(&server.url("/a"));
    let (live, id) = compiled(&world, &clock, &text);
    let first = live.first("p.mds", &text).unwrap();
    drop(live);
    drop(server);
    clock.pass(3600);

    let mut live = Live::open(&world, "folder", &clock);
    live.permit();
    assert_eq!(live.compile("p.mds", &text).unwrap(), "1");
    let value = live.first("p.mds", &text).unwrap();
    assert_eq!(
        (value.fetched, value.checked, value.past_end),
        (first.fetched, first.checked, true)
    );
    assert_eq!(live.values.due().now, vec![id]);
}

#[test]
fn a_value_is_due_at_80_percent_of_its_lifetime() {
    let timing = |checked, lifetime, used, not_before| Timing {
        id: id(1),
        checked,
        lifetime,
        used,
        not_before,
    };
    let hundred = Some(Duration::from_secs(100));
    let at_100 = |now| due([timing(Some(at(0)), hundred, true, None)], at(now));
    assert_eq!((at_100(79).now, at_100(79).next), (vec![], Some(at(80))));
    assert_eq!((at_100(80).now, at_100(80).next), (vec![id(1)], None));

    let now = at(100);
    let none = [
        timing(Some(at(0)), hundred, false, None),
        timing(Some(at(0)), None, true, None),
    ];
    for value in none {
        let found = due([value], now);
        assert_eq!((found.now, found.next), (vec![], None));
    }
    // No answer, and an answer that was checked in the future.
    for checked in [None, Some(at(101))] {
        assert_eq!(
            due([timing(checked, None, true, None)], now).now,
            vec![id(1)]
        );
    }
    let held = due([timing(None, hundred, true, Some(at(105)))], now);
    assert_eq!((held.now, held.next), (vec![], Some(at(105))));
}

#[test]
fn a_clock_set_back_or_a_day_on_makes_a_value_due() {
    let (world, clock) = (World::new(), Hands::new());
    let server = Server::replying(json("1", &[]));
    let text = one(&server.url("/a"));
    let (live, id) = compiled(&world, &clock, &text);
    let checked = live.first("p.mds", &text).unwrap().checked;
    let found = live.values.due();
    assert_eq!(
        (found.now, found.next),
        (vec![], Some(checked + Duration::from_secs(48)))
    );

    clock.set_wall(checked - HOUR);
    assert_eq!(live.values.due().now, vec![id]);
    clock.set_wall(checked + 24 * HOUR);
    assert_eq!(live.values.due().now, vec![id]);
    live.values.drop_user("p.mds");
    assert_eq!(live.values.due().now, Vec::new());
}

/// A lookup with a fault of the program.
struct Panics;

impl Lookup for Panics {
    fn lookup(&self, _: &str, _: u16, _: Duration) -> std::io::Result<Vec<std::net::SocketAddr>> {
        panic!("a fault of this program");
    }
}

#[test]
fn a_panic_in_a_send_keeps_the_value_and_frees_its_waiters() {
    let (world, clock) = (World::new(), Hands::new());
    let text = one("https://names.example/a");
    let id = {
        let mut live = Live::open(&world, "folder", &clock);
        live.allow(&text);
        live.requests(&text)[0].id()
    };
    reopen(&world.folder("folder"))
        .put(id, answer(r#"{"id":"kept"}"#), Keep::Disk)
        .unwrap();

    let mut live = Live::sending(&world, "folder", &clock, |policy| {
        Ok(Fetcher::new(policy, &[])?.with_lookup(Panics))
    });
    live.permit();
    assert_eq!(live.compile("p.mds", &text).unwrap(), "kept");
    for _ in 0..2 {
        clock.pass(3600);
        let outcome = live.values.refresh(live.mark, id).unwrap();
        assert_eq!(outcome.change, Change::Faulted(Fault::Panic));
        assert_eq!(body(&reopen_answer(&outcome)), br#"{"id":"kept"}"#);
    }
}

fn reopen_answer(outcome: &mds_runtime::refresh::Outcome) -> Answer {
    Answer {
        response: outcome.value.as_ref().unwrap().response.clone(),
        ..answer("")
    }
}

#[test]
fn a_hanging_source_stops_only_its_own_origin() {
    let (world, clock, gate) = (World::new(), Hands::new(), Gate::default());
    let hanging = held_back(&gate, json("1", &[]), json("1", &[]));
    let quick = Server::replying(json("1", &[]));
    let (first, second) = (one(&hanging.url("/a")), two(&quick.url("/a")));
    let (mut live, a) = compiled(&world, &clock, &first);
    live.allow(&second);
    live.compile("p.mds", &first).unwrap();
    live.compile("q.mds", &second).unwrap();
    let b = live.requests(&second)[0].id();

    let started = Instant::now();
    let held = live.values.start_refresh(live.mark, a).unwrap();
    hanging.wait_for(2);
    live.values.refresh(live.mark, b).unwrap();
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(quick.count(), 2);
    gate.open();
    assert_eq!(held.wait().unwrap().change, Change::Unchanged);
}

#[test]
fn a_drop_ends_within_the_send_deadline() {
    let (world, clock, gate) = (World::new(), Hands::new(), Gate::default());
    let server = held_back(&gate, json("1", &[]), json("2", &[]));
    let text = one(&server.url("/a"));
    let mut live = Live::sending(&world, "folder", &clock, |policy| {
        Ok(Fetcher::new(policy, &[])?.with_deadline(Duration::from_secs(1)))
    });
    live.allow(&text);
    live.compile("p.mds", &text).unwrap();
    let id = live.requests(&text)[0].id();
    let pending = live.values.start_refresh(live.mark, id).unwrap();
    server.wait_for(2);

    let started = Instant::now();
    drop(live);
    assert!(started.elapsed() < Duration::from_secs(5));
    let change = pending.wait().unwrap().change;
    assert!(matches!(change, Change::Faulted(_)), "{change:?}");
    gate.open();
}

// ── A yes that can not be read now ──────────────────────────────────────────

/// Only a user with no right to the file sees this fault, so Unix has the test.
#[cfg(unix)]
#[test]
fn a_yes_that_can_not_be_read_sends_nothing_and_forgets_nothing() {
    let (world, clock) = (World::new(), Hands::new());
    let server = Server::replying(json("1", &[]));
    let (live, id) = compiled(&world, &clock, &one(&server.url("/a")));
    clock.pass(500);
    world.lock_yes(true);

    assert_eq!(live.values.refresh(live.mark, id), Err(ValueError::Unread));

    assert_eq!(server.count(), 1);
    assert_eq!(live.values.named_count(), 1);
    let kept = live
        .values
        .peek(live.mark, id, Form::Body)
        .unwrap()
        .unwrap();
    assert_eq!(kept.fault, Some(Fault::Unread));
    // It is tried again by itself, after a wait.
    let due = live.values.due();
    assert_eq!(due.now, Vec::new());
    assert_eq!(due.next, Some(clock.wall() + Duration::from_secs(5)));

    world.lock_yes(false);
    clock.pass(5);
    assert_eq!(live.values.due().now, vec![id]);
    live.values.refresh(live.mark, id).unwrap();
    assert_eq!(server.count(), 2);
    let fresh = live
        .values
        .peek(live.mark, id, Form::Body)
        .unwrap()
        .unwrap();
    assert_eq!(fresh.fault, None);
}

#[cfg(unix)]
#[test]
fn a_yes_that_can_not_be_read_when_the_answer_comes_keeps_no_answer() {
    let (world, clock, gate) = (World::new(), Hands::new(), Gate::default());
    let server = held_back(&gate, json("1", &[]), json("2", &[]));
    let text = one(&server.url("/a"));
    let (live, id) = compiled(&world, &clock, &text);
    clock.pass(500);
    let pending = live.values.start_refresh(live.mark, id).unwrap();
    server.wait_for(2);
    world.lock_yes(true);
    gate.open();

    assert_eq!(pending.wait(), Err(ValueError::Unread));

    world.lock_yes(false);
    assert_eq!(live.compile("p.mds", &text).unwrap(), "1");
    assert_eq!(server.count(), 2);
}

#[test]
fn a_yes_removed_after_a_stored_answer_was_given_sends_nothing() {
    let (world, clock) = (World::new(), Hands::new());
    let server = Server::replying(json("1", &[]));
    let text = one(&server.url("/a"));
    let (live, id) = compiled(&world, &clock, &text);

    trust::remove(&live.folder).unwrap();
    // A stored answer needs no read of the yes.
    let reads = live.folder.yes_reads();
    assert_eq!(live.compile("p.mds", &text).unwrap(), "1");
    assert_eq!(live.folder.yes_reads(), reads);
    clock.pass(500);
    assert_eq!(live.values.refresh(live.mark, id), Err(ValueError::Stale));

    assert_eq!(server.count(), 1);
}

#[test]
fn the_value_whose_turn_came_first_is_due_first() {
    let timing = |number, checked: Option<u64>, lifetime, not_before: Option<u64>| Timing {
        id: id(number),
        checked: checked.map(at),
        lifetime: Some(Duration::from_secs(lifetime)),
        used: true,
        not_before: not_before.map(at),
    };
    // A turn comes at 80% of the lifetime. A wait that is over does not move it.
    let values = [
        timing(6, Some(50), 100, None),
        timing(5, Some(0), 100, None),
        timing(4, Some(20), 50, None),
        timing(3, None, 100, None),
        timing(2, Some(0), 100, None),
        timing(1, Some(10), 100, Some(150)),
    ];

    let found = due(values, at(200));

    let order: Vec<_> = [3, 4, 2, 5, 1, 6].into_iter().map(id).collect();
    assert_eq!(found.now, order);
}

/// The look for due values computes the turns of the redirects only when they can
/// change: never with no redirect that turned, and one time for one that did.
#[test]
fn the_turns_of_the_redirects_are_computed_only_when_a_target_changes() {
    let (world, clock) = (World::new(), Hands::new());
    let target = Arc::new(Mutex::new("/h1"));
    let now = Arc::clone(&target);
    let server = Server::scripted(move |head| {
        if head.starts_with("get /a ") {
            reply("302 Found", &[("location", *now.lock().unwrap())], "")
        } else {
            json("1", &[("cache-control", "no-store")])
        }
    });
    let entry = |name: String, path: &str| format!("{name}: {{url: '{}'}}", server.url(path));
    // 500 values: 99 pages with five, and one with a redirect, its target and three.
    let mut pages: Vec<String> = (0..99)
        .map(|part| {
            let entries: Vec<String> = (part * 5..(part + 1) * 5)
                .map(|n| entry(format!("u{n}"), &format!("/{n}")))
                .collect();
            page(&entries, "text")
        })
        .collect();
    let mut last: Vec<String> = (0..3)
        .map(|n| entry(format!("t{n}"), &format!("/t{n}")))
        .collect();
    last.push(entry("a".to_owned(), "/a"));
    pages.push(page(&last, "text"));
    let mut live = Live::open(&world, "folder", &clock);
    live.run_for(&server.url(""), &pages);
    for (part, many) in pages.iter().enumerate() {
        live.compile(&format!("{part}.mds"), many).unwrap();
    }
    assert_eq!(live.values.named_count(), 500);

    for _ in 0..3 {
        clock.pass(1);
        let _ = live.values.due();
    }
    assert_eq!(live.values.turns_computed(), 0, "no redirect turned");

    *target.lock().unwrap() = "/h2";
    let redirect = live
        .requests(&pages[99])
        .into_iter()
        .find(|request| request.url().to_text().ends_with("/a"))
        .unwrap();
    live.values.refresh(live.mark, redirect.id()).unwrap();
    for _ in 0..3 {
        clock.pass(1);
        let _ = live.values.due();
        live.values
            .peek(live.mark, redirect.id(), Form::Body)
            .unwrap();
    }
    assert_eq!(live.values.turns_computed(), 1, "one redirect turned");
}

/// The target of the redirect can be a value that another page shows already. Its answer
/// from before the turn goes at the turn, and comes back when the redirect goes.
#[test]
fn a_redirect_that_turns_to_a_value_of_another_page_makes_its_answer_old() {
    let (world, clock) = (World::new(), Hands::new());
    let target = Arc::new(Mutex::new("/h1"));
    let now = Arc::clone(&target);
    let server = Server::scripted(move |head| {
        if head.starts_with("get /a ") {
            reply("302 Found", &[("location", *now.lock().unwrap())], "")
        } else {
            json("1", &[])
        }
    });
    let pages = [one(&server.url("/a")), two(&server.url("/h2"))];
    let mut live = Live::open(&world, "folder", &clock);
    live.run_for(&server.url(""), &pages);
    live.compile("a.mds", &pages[0]).unwrap();
    live.compile("h.mds", &pages[1]).unwrap();
    let [a, h2] = pages.each_ref().map(|page| live.requests(page)[0].id());
    let shown = || {
        live.values
            .peek(live.mark, h2, Form::Body)
            .unwrap()
            .is_some()
    };
    assert!(shown());

    *target.lock().unwrap() = "/h2";
    clock.pass(100);
    live.values.refresh(live.mark, a).unwrap();
    assert!(!shown(), "an answer from before the turn");

    live.values.drop_user("a.mds");
    assert!(shown(), "no redirect leads to it now");
}

/// A value is written with no sync, so a crash can leave a file empty, cut or with zeros
/// in it. No such file is a value. Control: the whole file is one.
#[test]
fn a_cut_value_file_or_one_with_zeros_in_it_is_no_value() {
    let world = World::new();
    let folder = world.folder("notes");
    let mut store = reopen(&folder);
    put(
        &mut store,
        1,
        Some(HOUR),
        Keep::Disk,
        "a value of some bytes",
    );
    drop(store);
    let path = entry_file(&world, 1);
    let good = fs::read(&path).unwrap();
    let loads = |bytes: &[u8]| {
        fs::write(&path, bytes).unwrap();
        reopen(&folder).answer(id(1)).is_some()
    };

    for length in 0..good.len() {
        assert!(!loads(&good[..length]), "the first {length} bytes");
    }
    // A run of one zero, and of a whole block, from each place.
    for (start, run) in (0..good.len()).flat_map(|start| [(start, 1), (start, 64)]) {
        let mut damaged = good.clone();
        let end = good.len().min(start + run);
        damaged[start..end].fill(0);
        assert!(!loads(&damaged), "zeros from {start} to {end}");
    }
    assert!(loads(&good));
}

/// A damaged value file is no value at the next start, and the next compile gets the
/// value again.
#[test]
fn a_damaged_value_is_asked_for_again_after_a_restart() {
    let (world, clock) = (World::new(), Hands::new());
    let server = Server::replying(json("1", &[]));
    let text = one(&server.url("/a"));
    let (live, id) = compiled(&world, &clock, &text);
    drop(live);
    let name = id.as_hex();
    let path = world
        .state_files()
        .into_iter()
        .find(|path| path.file_name().is_some_and(|file| file == name.as_str()))
        .unwrap();
    let mut damaged = fs::read(&path).unwrap();
    let body = damaged.len() - 2;
    damaged[body..].fill(0);
    fs::write(&path, damaged).unwrap();

    let live = Live::open(&world, "folder", &clock);
    assert_eq!(live.compile("p.mds", &text).unwrap(), "1");
    assert_eq!(server.count(), 2);
}

/// A page that shows the status of the value of `url`, which it reads with the envelope.
fn enveloped(url: &str) -> String {
    let entry = format!("u: {{url: '{url}', envelope: true, cache: 1m}}");
    page(&[entry], "{{u.status}}")
}

/// A server that answers with the status that the test sets.
fn with_status(first: &'static str) -> (Server, Arc<Mutex<&'static str>>) {
    let status = Arc::new(Mutex::new(first));
    let now = Arc::clone(&status);
    let server = Server::scripted(move |_| {
        let headers = [("content-type", "application/json")];
        reply(*now.lock().unwrap(), &headers, r#"{"id":"1"}"#)
    });
    (server, status)
}

/// Why the values give a page without the envelope no answer. It is no compile error.
const NOT_FOUND: &str = "the server answered with HTTP status 404";

#[track_caller]
fn no_answer_of_404(why: &str) {
    assert!(why.starts_with("no value from "), "{why}");
    assert!(why.ends_with(NOT_FOUND), "{why}");
}

/// One page reads an address with the envelope and another without. The status goes
/// 200, 404, 200, and a restart is in between: neither page changes the other, in
/// each order of the two.
#[test]
fn two_pages_read_one_address_with_and_without_the_envelope() {
    for envelope_first in [true, false] {
        let (world, clock) = (World::new(), Hands::new());
        let (server, status) = with_status("200 OK");
        let url = server.url("/a");
        let (wrapped, bare) = (enveloped(&url), two(&url));
        let mut live = Live::open(&world, "folder", &clock);
        live.allow(&wrapped);
        live.allow(&bare);
        let both = |live: &Live| {
            let order = if envelope_first {
                [true, false]
            } else {
                [false, true]
            };
            let mut shown = order.map(|envelope| {
                let (name, text) = if envelope {
                    ("a.mds", &wrapped)
                } else {
                    ("b.mds", &bare)
                };
                (envelope, live.compile(name, text))
            });
            shown.sort_by_key(|(envelope, _)| !envelope);
            shown.map(|(_, text)| text)
        };
        let id = live.requests(&bare)[0].id();
        let fresh = |live: &Live| {
            clock.pass(60);
            live.values.refresh(live.mark, id).unwrap();
        };
        let shows = |texts: [Result<String, String>; 2], status: &str| {
            let [wrapped, bare] = texts;
            assert_eq!(wrapped.as_deref(), Ok(status), "{envelope_first}");
            if status == "200" {
                assert_eq!(bare.as_deref(), Ok("1"), "{envelope_first}");
            } else {
                no_answer_of_404(&bare.unwrap_err());
            }
        };

        shows(both(&live), "200");
        *status.lock().unwrap() = "404 Not Found";
        fresh(&live);
        shows(both(&live), "404");

        drop(live);
        let live = Live::open(&world, "folder", &clock);
        shows(both(&live), "404");
        assert_eq!(server.count(), 2, "one send for both forms");

        *status.lock().unwrap() = "200 OK";
        fresh(&live);
        shows(both(&live), "200");
    }
}

/// The first page to read an address takes no envelope, and its source answers 404. A
/// page with the envelope that comes then gets the status at once, with no wait for the
/// next try of the other page.
#[test]
fn a_page_with_the_envelope_gets_a_status_that_another_page_was_refused() {
    let (world, clock) = (World::new(), Hands::new());
    let (server, _status) = with_status("404 Not Found");
    let url = server.url("/a");
    let (wrapped, bare) = (enveloped(&url), two(&url));
    let mut live = Live::open(&world, "folder", &clock);
    live.allow(&wrapped);
    live.allow(&bare);

    assert!(live
        .compile("b.mds", &bare)
        .unwrap_err()
        .ends_with(NOT_FOUND));
    assert_eq!(live.compile("a.mds", &wrapped).unwrap(), "404");
    assert!(live
        .compile("b.mds", &bare)
        .unwrap_err()
        .ends_with(NOT_FOUND));
    assert_eq!(server.count(), 2);
}

/// A page with the envelope joins the send of a page without it: the answer is judged
/// for both.
#[test]
fn a_page_that_joins_a_send_is_judged_with_it() {
    let (world, clock) = (World::new(), Hands::new());
    let gate = Gate::default();
    let held = gate.clone();
    let server = Server::scripted(move |_| {
        held.pass();
        reply(
            "404 Not Found",
            &[("content-type", "application/json")],
            "{}",
        )
    });
    let url = server.url("/a");
    let (wrapped, bare) = (enveloped(&url), two(&url));
    let mut live = Live::open(&world, "folder", &clock);
    live.allow(&wrapped);
    live.allow(&bare);
    let ask = |user: &str, text: &str| {
        let request = live.requests(text).remove(0);
        live.values
            .ask(live.mark, user, &request)
            .unwrap()
            .err()
            .unwrap()
    };
    let (first, second) = (ask("b.mds", &bare), ask("a.mds", &wrapped));
    // The page without the envelope also waits for the same send in `give`.
    let opener = gate.clone();
    let opens = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        opener.open();
    });
    let why = live.first("b.mds", &bare).unwrap_err().to_string();
    no_answer_of_404(&why);
    opens.join().unwrap();
    first.wait().unwrap();
    second.wait().unwrap();
    assert_eq!(live.compile("a.mds", &wrapped).unwrap(), "404");
    assert_eq!(server.count(), 1);
}

/// A page that shows the status of a server stays current while that server is down: the
/// status is its value, and the value does not wait as after a fault.
#[test]
fn a_page_with_the_envelope_stays_current_while_its_server_is_down() {
    for busy in ["429 Too Many Requests", "503 Busy"] {
        let (world, clock) = (World::new(), Hands::new());
        let (server, _status) = with_status(busy);
        let text = enveloped(&server.url("/a"));
        let (live, id) = compiled(&world, &clock, &text);

        for second in (0..1800).step_by(4) {
            for due in live.values.due().now {
                live.values.refresh(live.mark, due).unwrap();
            }
            let kept = live.values.peek(live.mark, id, Form::Envelope);
            let kept = kept.unwrap().unwrap();
            assert!(!kept.past_end, "{busy}: the value ended at {second} s");
            clock.pass(4);
        }

        // One request for each 48 of the 60 seconds, and not more.
        assert!(server.count() <= 40, "{}", server.count());
    }
}

/// With `cache: forever` a page with the envelope keeps the status for good. A page
/// without it has no value, so the status is asked for again.
#[test]
fn a_status_that_a_page_can_not_read_is_asked_for_again_also_with_no_end() {
    let forever = |url: &str, more: &str| {
        let entry = format!("u: {{url: '{url}', {more}cache: forever}}");
        page(&[entry], "text")
    };
    for (bare_reads, due_after) in [(false, 0), (true, 1)] {
        let (world, clock) = (World::new(), Hands::new());
        let (server, _status) = with_status("404 Not Found");
        let url = server.url("/a");
        let wrapped = forever(&url, "envelope: true, ");
        let bare = forever(&url, "").replace("  u:", "  v:");
        let mut live = Live::open(&world, "folder", &clock);
        live.allow(&wrapped);
        live.allow(&bare);
        live.compile("a.mds", &wrapped).unwrap();
        if bare_reads {
            live.compile("b.mds", &bare).unwrap_err();
        }
        clock.pass(3600);
        assert_eq!(live.values.due().now.len(), due_after, "{bare_reads}");
    }
}

/// The stored status stays the answer of the source. When the folder can not ask for a
/// new one, the page without the envelope says that, and not that the source is at fault.
#[cfg(unix)]
#[test]
fn a_refused_status_keeps_the_reason_why_the_folder_did_not_ask() {
    let (world, clock) = (World::new(), Hands::new());
    let (server, _status) = with_status("404 Not Found");
    let url = server.url("/a");
    let (wrapped, bare) = (enveloped(&url), two(&url));
    let mut live = Live::open(&world, "folder", &clock);
    live.allow(&wrapped);
    live.allow(&bare);
    live.compile("a.mds", &wrapped).unwrap();
    live.compile("b.mds", &bare).unwrap_err();
    let id = live.requests(&bare)[0].id();
    let why = |live: &Live| match live.values.peek(live.mark, id, Form::Body) {
        Err(ValueError::Fault { fault, .. }) => fault,
        other => panic!("expected a fault, got {other:?}"),
    };
    assert_eq!(why(&live), Fault::Answer(BadAnswer::Status(404)));

    world.lock_yes(true);
    clock.pass(60);
    assert_eq!(live.values.refresh(live.mark, id), Err(ValueError::Unread));
    assert_eq!(why(&live), Fault::Unread);
    world.lock_yes(false);
}
