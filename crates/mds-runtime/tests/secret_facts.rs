//! The secrets of a user, and what an answer that a secret opened leaves behind. Each
//! state folder is in a temporary folder with a given base. Each value here is invented.
//! No assertion prints a value or a whole file.

use std::ffi::OsString;
use std::fs;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use mds::{list_sends_virtual_fs, AllowItem, EntrySends, NetworkPolicy, Origin, SecretValue};
use mds_fetch::{Fetcher, SetupError};
use mds_runtime::address::{Address, Limits, Sources};
use mds_runtime::changes::Watching;
use mds_runtime::client::AskLimits;
use mds_runtime::folder::{Running, Setup, Status};
use mds_runtime::history::{changes_of, Change};
use mds_runtime::policy::folder_policy;
use mds_runtime::publisher::{Host, Permits, Publisher};
use mds_runtime::read::{ask_reading, read_from, ReadError, ReadLimits, Reading};
use mds_runtime::refresh::{Clock as _, SystemClock, ValueError, Values};
use mds_runtime::secrets::{https_origin, SecretError, SecretStore, MAX_SECRETS};
use mds_runtime::snapshot::Files;
use mds_runtime::state::Starter;
use mds_runtime::trust::{give, Check, Grant, PersonAtTerminal};
use rustls::pki_types::CertificateDer;

mod support;
use support::live::{Hands, Live};
use support::running::Folder;
use support::site::{pass, settle, specs, Checks, Site, LIMIT};
use support::{reply, Gate, Server, World};

const VALUE: &str = "invented-value-one-7Qx";
const OTHER: &str = "invented-value-two-4Kp";

fn origin(text: &str) -> Origin {
    https_origin(text).expect("an https origin")
}

fn value(text: &str) -> SecretValue {
    SecretValue::new(text.to_owned()).expect("a value")
}

fn store(world: &World) -> SecretStore {
    SecretStore::of(&world.state())
}

fn root(world: &World) -> PathBuf {
    let base: OsString = world.temp.path().join("base").into();
    let base = mds_runtime::state::user_base(|_| Some(base.clone())).unwrap();
    base.join("mds")
}

/// The folder of the secrets in the state folder.
fn folder(world: &World) -> PathBuf {
    root(world).join("secrets")
}

fn file(world: &World) -> PathBuf {
    folder(world).join("secrets.json")
}

fn set(store: &SecretStore, name: &str, text: &str) {
    let to = origin("https://api.example");
    store.set_secret(name, &to, value(text), None).expect("set");
}

fn names(store: &SecretStore) -> Vec<(String, String)> {
    let listed = store.list().expect("list");
    listed
        .into_iter()
        .map(|one| (one.name, one.origin.to_string()))
        .collect()
}

fn pair(name: &str, to: &str) -> (String, String) {
    (name.to_owned(), to.to_owned())
}

/// The files of the state folder that hold `needle`.
fn holding(world: &World, needle: &str) -> Vec<PathBuf> {
    world
        .state_files()
        .into_iter()
        .filter(|path| {
            let bytes = fs::read(path).unwrap_or_default();
            bytes
                .windows(needle.len())
                .any(|part| part == needle.as_bytes())
        })
        .collect()
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// A secret is listed by its name and its origin, in the order of the names, and its file
/// is for its owner alone.
#[test]
fn a_secret_is_set_listed_and_removed() {
    let world = World::new();
    let secrets = store(&world);
    assert_eq!(names(&secrets), []);
    assert!(matches!(
        secrets.remove_secret("KEY"),
        Err(SecretError::Unknown)
    ));
    assert!(
        !folder(&world).exists(),
        "a read or a remove made the folder"
    );
    let other = origin("https://other.example:8443");
    secrets
        .set_secret("ZED", &other, value(OTHER), None)
        .unwrap();
    set(&secrets, "KEY", VALUE);
    assert_eq!(
        names(&secrets),
        [
            pair("KEY", "https://api.example"),
            pair("ZED", "https://other.example:8443"),
        ]
    );
    assert_eq!(holding(&world, VALUE), [file(&world)]);
    #[cfg(unix)]
    assert_eq!((mode(&folder(&world)), mode(&file(&world))), (0o700, 0o600));

    secrets.remove_secret("KEY").unwrap();
    assert_eq!(names(&secrets), [pair("ZED", "https://other.example:8443")]);
    assert!(holding(&world, VALUE).is_empty(), "the value stays");
    assert!(matches!(
        secrets.remove_secret("KEY"),
        Err(SecretError::Unknown)
    ));
}

/// Changes at the same time wait for each other: none is lost.
#[test]
fn changes_at_the_same_time_lose_no_secret() {
    const AT_ONCE: usize = 12;
    let world = World::new();
    let wanted: Vec<String> = (0..AT_ONCE).map(|one| format!("KEY_{one:02}")).collect();
    // The state folder is there before the changes start.
    set(&store(&world), "FIRST", VALUE);
    let start = Barrier::new(AT_ONCE);
    let failed: Vec<&str> = std::thread::scope(|scope| {
        let changes: Vec<_> = wanted
            .iter()
            .map(|name| {
                let (secrets, start) = (store(&world), &start);
                scope.spawn(move || {
                    start.wait();
                    secrets
                        .set_secret(name, &origin("https://api.example"), value(VALUE), None)
                        .err()
                        .map(|_| name.as_str())
                })
            })
            .collect();
        changes
            .into_iter()
            .filter_map(|change| change.join().unwrap())
            .collect()
    });
    assert_eq!(failed, [] as [&str; 0], "changes that failed");
    let listed: Vec<String> = names(&store(&world))
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| name != "FIRST")
        .collect();
    assert_eq!(listed, wanted);
}

/// A name that is there is replaced only when the caller says which origin the person
/// saw, and only when that is still so.
#[test]
fn a_replace_needs_the_origin_that_was_seen() {
    let world = World::new();
    let secrets = store(&world);
    let (first, second) = (origin("https://api.example"), origin("https://two.example"));
    set(&secrets, "KEY", VALUE);

    let refused = secrets.set_secret("KEY", &second, value(OTHER), None);
    assert!(matches!(&refused, Err(SecretError::There(now)) if *now == first));
    let refused = secrets.set_secret("KEY", &second, value(OTHER), Some(&second));
    assert!(matches!(refused, Err(SecretError::Changed)));
    let refused = secrets.set_secret("GONE", &second, value(OTHER), Some(&first));
    assert!(matches!(refused, Err(SecretError::Changed)));
    assert_eq!(names(&secrets), [pair("KEY", "https://api.example")]);
    assert!(holding(&world, OTHER).is_empty(), "a refused value stays");

    secrets
        .set_secret("KEY", &second, value(OTHER), Some(&first))
        .unwrap();
    assert_eq!(names(&secrets), [pair("KEY", "https://two.example")]);
    assert!(holding(&world, VALUE).is_empty(), "the old value stays");
}

/// A file that a write left behind holds no value after the next change.
#[test]
fn a_change_takes_away_what_an_ended_write_left() {
    let world = World::new();
    let secrets = store(&world);
    set(&secrets, "KEY", VALUE);
    let random = if cfg!(windows) {
        "a1b2c3"
    } else {
        "0123456789abcdef"
    };
    let name = format!(".mds-tmp-{random}.tmp");
    let left = folder(&world).join(&name);
    // A temporary file of another writer, in the state folder itself.
    let theirs = root(&world).join(&name);
    fs::write(&theirs, "another").unwrap();
    for change in ["replace", "remove"] {
        fs::write(&left, VALUE).unwrap();
        match change {
            "replace" => {
                let to = origin("https://api.example");
                secrets
                    .set_secret("KEY", &to, value(OTHER), Some(&to))
                    .unwrap();
            }
            _ => {
                fs::write(&left, OTHER).unwrap();
                secrets.remove_secret("KEY").unwrap();
                assert!(holding(&world, OTHER).is_empty(), "{change}");
            }
        }
        assert!(!left.exists(), "{change}");
        assert!(holding(&world, VALUE).is_empty(), "{change}");
        assert!(
            theirs.exists(),
            "{change}: the file of another writer is gone"
        );
    }
}

/// A write that fails leaves no other copy of a value.
#[cfg(unix)]
#[test]
fn a_write_that_fails_leaves_the_file_and_no_copy() {
    let world = World::new();
    let secrets = store(&world);
    set(&secrets, "KEY", VALUE);
    let before = fs::read(file(&world)).unwrap();
    set_mode(&folder(&world), 0o500);
    let to = origin("https://api.example");
    let failed = secrets.set_secret("NEW", &to, value(OTHER), None);
    let removed = secrets.remove_secret("KEY");
    set_mode(&folder(&world), 0o700);
    assert!(failed.is_err() && removed.is_err());
    assert!(
        fs::read(file(&world)).unwrap() == before,
        "the file changed"
    );
    assert!(holding(&world, OTHER).is_empty(), "a copy of the new value");
    assert_eq!(holding(&world, VALUE), [file(&world)]);
}

/// A file that can not be trusted or read is not used and not changed. The message names
/// the file and holds nothing of it.
#[test]
fn a_file_that_can_not_be_used_changes_nothing() {
    let world = World::new();
    let secrets = store(&world);
    set(&secrets, "KEY", VALUE);
    let good = fs::read_to_string(file(&world)).unwrap();
    let bad = [
        ("not json", format!("{{\"{VALUE}")),
        ("version", good.replace("\"version\":1", "\"version\":2")),
        (
            "field",
            good.replace("\"version\":1", "\"version\":1,\"x\":1"),
        ),
        ("value type", good.replace(&format!("\"{VALUE}\""), "7")),
        ("value", good.replace(VALUE, "two words")),
        ("origin", good.replace("https://", "http://")),
        ("name", good.replace("\"KEY\"", "\"a b\"")),
    ];
    for (case, text) in bad {
        fs::write(file(&world), &text).unwrap();
        refused(&world, &secrets, &text, case);
    }
    // More secrets than one user can set, a file that is too large, and a name two times.
    let entry = |name: String| {
        format!("{{\"name\":\"{name}\",\"origin\":\"https://api.example\",\"value\":\"{VALUE}\"}}")
    };
    let of = |names: Vec<String>| {
        let secrets: Vec<String> = names.into_iter().map(entry).collect();
        format!("{{\"version\":1,\"secrets\":[{}]}}", secrets.join(","))
    };
    let many = of((0..=MAX_SECRETS).map(|at| format!("K{at}")).collect());
    let twice = of(vec!["KEY".to_owned(), "KEY".to_owned()]);
    let large = format!("{good}{}", " ".repeat(8 * 1024 * 1024));
    for (case, text) in [("many", many), ("twice", twice), ("large", large)] {
        fs::write(file(&world), &text).unwrap();
        refused(&world, &secrets, &text, case);
    }
    // The control of the form: as many secrets as one user can set are used.
    let full = of((0..MAX_SECRETS).map(|at| format!("K{at}")).collect());
    fs::write(file(&world), &full).unwrap();
    assert_eq!(names(&secrets).len(), MAX_SECRETS);
    // A link in the place of the file, to a file that is good.
    #[cfg(unix)]
    {
        let other = folder(&world).join("other.json");
        fs::write(&other, &good).unwrap();
        set_mode(&other, 0o600);
        fs::remove_file(file(&world)).unwrap();
        std::os::unix::fs::symlink(&other, file(&world)).unwrap();
        refused(&world, &secrets, &good, "link");
        fs::remove_file(file(&world)).unwrap();
        fs::write(file(&world), &good).unwrap();
        set_mode(&file(&world), 0o600);
    }
    fs::write(file(&world), &good).unwrap();
    assert_eq!(names(&secrets), [pair("KEY", "https://api.example")]);
}

/// A file with another mode than that of its owner alone is not used.
#[cfg(unix)]
#[test]
fn a_file_that_others_can_read_is_not_used() {
    let world = World::new();
    let secrets = store(&world);
    set(&secrets, "KEY", VALUE);
    let good = fs::read_to_string(file(&world)).unwrap();
    for other in [0o640, 0o604, 0o666] {
        set_mode(&file(&world), other);
        refused(&world, &secrets, &good, "mode");
        assert_eq!(mode(&file(&world)), other);
    }
    // The folder of the secrets has the check of each folder of the state folder.
    set_mode(&file(&world), 0o600);
    set_mode(&folder(&world), 0o750);
    assert!(secrets.list().is_err(), "an open folder is used");
    set_mode(&folder(&world), 0o700);
    assert_eq!(names(&secrets), [pair("KEY", "https://api.example")]);
}

#[track_caller]
fn refused(world: &World, secrets: &SecretStore, text: &str, case: &str) {
    let to = origin("https://api.example");
    let errors = [
        secrets.list().map(drop),
        secrets.set_secret("NEW", &to, value(OTHER), None),
        secrets.remove_secret("KEY"),
    ];
    for error in errors {
        let Err(error @ SecretError::Unusable(_)) = error else {
            panic!("{case}: the file was used");
        };
        let message = format!("{error} {error:?}");
        assert!(message.contains("secrets.json"), "{case}: {message}");
        for part in [VALUE, OTHER, "two words", "a b"] {
            assert!(
                !message.contains(part),
                "{case}: the message shows the file"
            );
        }
    }
    let now = fs::read_to_string(file(world)).unwrap();
    assert!(now == text, "{case}: the file changed");
}

/// At most [`MAX_SECRETS`] secrets, names that are identifiers, and values that a header
/// can hold.
#[test]
fn a_set_has_limits() {
    let world = World::new();
    let secrets = store(&world);
    let to = origin("https://api.example");
    for name in ["", "a b", "1x", "a-b", &"n".repeat(129)] {
        let refused = secrets.set_secret(name, &to, value(VALUE), None);
        assert!(matches!(refused, Err(SecretError::Name)), "{name:?}");
    }
    let long = "v".repeat(8 * 1024);
    secrets.set_secret("LONG", &to, value(&long), None).unwrap();
    let refused = secrets.set_secret("LONGER", &to, value(&format!("{long}v")), None);
    assert!(matches!(refused, Err(SecretError::TooLong)));

    for number in 1..MAX_SECRETS {
        set(&secrets, &format!("k{number}"), VALUE);
    }
    let refused = secrets.set_secret("more", &to, value(VALUE), None);
    assert!(matches!(refused, Err(SecretError::Full)));
    assert_eq!(names(&secrets).len(), MAX_SECRETS);
    secrets
        .set_secret("k1", &to, value(OTHER), Some(&to))
        .unwrap();
}

/// Only an `https` origin, with no path, query, user or password.
#[test]
fn an_origin_of_a_secret_is_an_https_origin() {
    for (text, shown) in [
        ("https://api.example", "https://api.example"),
        ("https://api.example:443", "https://api.example"),
        ("https://api.example:8443", "https://api.example:8443"),
        ("https://127.0.0.1:9000", "https://127.0.0.1:9000"),
        ("https://[::1]:9000", "https://[::1]:9000"),
    ] {
        assert_eq!(origin(text).to_string(), shown, "{text}");
    }
    for text in [
        "",
        "api.example",
        "http://api.example:80",
        "ftp://api.example",
        "https://",
        "https://api.example/",
        "https://api.example/path",
        "https://api.example?x=1",
        "https://api.example#x",
        "https://user@api.example",
        "https://user:word@api.example",
        "https://API.example",
        " https://api.example",
    ] {
        assert!(https_origin(text).is_none(), "{text:?}");
    }
}

// ── Each send ───────────────────────────────────────────────────────────────

/// The value of an answer that a secret opened.
const MARKER: &str = "invented-marker-9Zd";

/// A server with TLS that gives the marker, or what `script` says, and its sender.
struct Api {
    server: Server,
    root: CertificateDer<'static>,
}

impl Api {
    fn new() -> Self {
        Self::scripted(|_| answer(&format!("{{\"id\":\"{MARKER}\"}}")))
    }

    fn scripted(script: impl Fn(&str) -> String + Send + 'static) -> Self {
        let (server, root) = Server::secure(script);
        Self { server, root }
    }

    fn origin(&self) -> String {
        format!("https://127.0.0.1:{}", self.server.port)
    }

    /// How many requests carried the value `text`.
    fn carried(&self, text: &str) -> usize {
        let header = format!("authorization: bearer {}", text.to_lowercase());
        let heads = self.server.heads();
        heads.iter().filter(|head| head.contains(&header)).count()
    }

    fn template(&self, path: &str) -> String {
        sending(&format!("{}{path}", self.origin()))
    }

    fn sender(&self) -> impl Fn(Arc<NetworkPolicy>) -> Result<Fetcher, SetupError> + Clone {
        let root = self.root.clone();
        move |policy| Fetcher::new(policy, std::slice::from_ref(&root))
    }
}

fn answer(body: &str) -> String {
    reply("200 OK", &[("content-type", "application/json")], body)
}

/// A page that sends the secret `KEY` to `url` and shows the `id` of the answer.
fn sending(url: &str) -> String {
    format!(
        "---\ndata:\n  u:\n    url: '{url}'\n    headers: {{authorization: {{secret: KEY, prefix: \
         'Bearer '}}}}\n---\n{{{{u.id}}}}\n"
    )
}

/// The publisher of `site`, whose sender trusts `api`. It has no look of its own.
fn publisher(site: &Site, api: &Api, grant: Grant) -> Publisher {
    publisher_with(site, api.sender(), grant)
}

fn publisher_with(
    site: &Site,
    sender: impl Fn(Arc<NetworkPolicy>) -> Result<Fetcher, SetupError> + Send + Sync + 'static,
    grant: Grant,
) -> Publisher {
    let values = Values::open(Arc::clone(&site.folder), site.clock.clone(), sender).unwrap();
    let host = Host {
        clock: site.clock.clone(),
        writer: site.writer.clone(),
        guard: site.checks.clone(),
        permits: Permits::new(),
        own_port: 1,
    };
    let publisher = Publisher::launch(Arc::clone(&site.folder), values, grant, host).unwrap();
    publisher.set_pages(specs(&["page"]));
    publisher
}

/// A site with the page `page` that sends the secret to `api`, with a yes.
fn allowed(world: &World, api: &Api) -> Site {
    let site = Site::new(world, "notes");
    site.template("page", &api.template("/a"));
    site.allow(&["page"]);
    site
}

fn set_for(world: &World, to: &str, text: &str) {
    let secrets = store(world);
    let to = origin(to);
    let there = secrets.list().unwrap().into_iter().next();
    let replaces = there.map(|one| one.origin);
    secrets
        .set_secret("KEY", &to, value(text), replaces.as_ref())
        .unwrap();
}

fn shows(site: &Site) -> String {
    site.writer.file("page").unwrap_or_default()
}

/// The text of the page holds the marker. The text is not printed.
fn shows_the_answer(site: &Site) -> bool {
    shows(site).contains(MARKER)
}

#[track_caller]
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The bound origin gets the value, and the page shows what it opened.
#[test]
fn a_live_page_sends_its_secret_to_its_origin() {
    let (world, api) = (World::new(), Api::new());
    let site = allowed(&world, &api);
    set_for(&world, &api.origin(), VALUE);
    let publisher = publisher(&site, &api, Grant::stored(&site.folder));
    wait_until("the page never showed the answer", || {
        shows_the_answer(&site)
    });
    assert_eq!((api.server.count(), api.carried(VALUE)), (1, 1));
    drop(publisher);
}

/// No secret, a secret for another origin and no yes: no request goes. Control: with
/// both, one does.
#[test]
fn a_page_with_no_secret_of_its_origin_or_no_yes_sends_nothing() {
    for case in ["unset", "other origin", "no yes"] {
        let (world, api) = (World::new(), Api::new());
        let site = Site::new(&world, "notes");
        site.template("page", &api.template("/a"));
        match case {
            "unset" => site.allow(&["page"]),
            "other origin" => {
                set_for(&world, "https://other.example", VALUE);
                site.allow(&["page"]);
            }
            _ => set_for(&world, &api.origin(), VALUE),
        }
        let publisher = publisher(&site, &api, Grant::stored(&site.folder));
        settle(&publisher);
        assert_eq!(api.server.count(), 0, "{case}");
        assert!(!shows_the_answer(&site), "{case}");
    }
}

/// A redirect to another origin gets no request with the value.
#[test]
fn a_redirect_to_another_origin_gets_no_value() {
    let other = Api::new();
    let location = format!("{}/b", other.origin());
    let api = Api::scripted(move |_| reply("302 Found", &[("location", &location)], ""));
    let world = World::new();
    let site = allowed(&world, &api);
    set_for(&world, &api.origin(), VALUE);
    let publisher = publisher(&site, &api, Grant::stored(&site.folder));
    wait_until("the redirect was not judged", || {
        shows(&site).contains("redirect")
    });
    settle(&publisher);
    assert_eq!(api.carried(VALUE), 1, "control");
    assert_eq!(other.server.count(), 0);
    drop(publisher);
}

/// A removal holds before the next send, with no look between: nothing goes, and the
/// text of the page goes away.
#[test]
fn a_removed_secret_is_not_sent_again() {
    let (world, api) = (World::new(), Api::new());
    let site = allowed(&world, &api);
    set_for(&world, &api.origin(), VALUE);
    let publisher = publisher(&site, &api, Grant::stored(&site.folder));
    wait_until("no answer", || shows_the_answer(&site));

    store(&world).remove_secret("KEY").unwrap();
    pass(&site, &publisher, 700);
    wait_until("the text stays", || !shows_the_answer(&site));
    assert_eq!(api.server.count(), 1, "a request went");
}

/// A look sees a changed value, and a value that was removed and set again: each time a
/// new request goes, so no answer of before stays in memory.
/// A secret that is removed after the look for it and before the send goes nowhere.
#[test]
fn a_secret_removed_before_the_send_goes_is_not_sent() {
    for removed in [false, true] {
        let (world, api) = (World::new(), Api::new());
        let clock = Hands::new();
        let template = api.template("/a");
        let mut live = Live::sending(&world, "notes", &clock, api.sender());
        live.allow(&template);
        set_for(&world, &api.origin(), VALUE);
        let grant = Grant::stored(&live.folder).with_secrets(&live.folder);
        let policy = folder_policy(&grant, 1).unwrap();
        let rights = live.values.permit(grant, policy).unwrap();
        (live.mark, live.driver) = (rights.mark, rights.driver);
        let request = live.requests(&template).remove(0);
        if removed {
            store(&world).remove_secret("KEY").unwrap();
        }

        let asked = live.values.ask(live.mark, "page.mds", &request).unwrap();
        let Err(pending) = asked else {
            panic!("an answer with no send")
        };
        let landed = pending.wait();
        if removed {
            assert!(matches!(landed, Err(ValueError::Stale)));
            assert_eq!(api.server.count(), 0, "a request went");
        } else {
            assert!(landed.is_ok(), "the control sends");
            assert_eq!(api.carried(VALUE), 1);
        }
    }
}

/// The secrets are looked at again when an answer lands: the answer of a secret that was
/// removed while the request was out goes nowhere.
#[test]
fn a_secret_removed_while_the_request_is_out_leaves_no_answer() {
    for removed in [false, true] {
        let gate = Gate::default();
        let door = gate.clone();
        let api = Api::scripted(move |_| {
            door.pass();
            answer(&format!("{{\"id\":\"{MARKER}\"}}"))
        });
        let world = World::new();
        let clock = Hands::new();
        let template = api.template("/a");
        let mut live = Live::sending(&world, "notes", &clock, api.sender());
        live.allow(&template);
        set_for(&world, &api.origin(), VALUE);
        let grant = Grant::stored(&live.folder).with_secrets(&live.folder);
        let policy = folder_policy(&grant, 1).unwrap();
        let rights = live.values.permit(grant, policy).unwrap();
        (live.mark, live.driver) = (rights.mark, rights.driver);
        let request = live.requests(&template).remove(0);

        let asked = live.values.ask(live.mark, "page.mds", &request).unwrap();
        let Err(pending) = asked else {
            panic!("an answer with no send")
        };
        wait_until("no request went", || api.carried(VALUE) == 1);
        if removed {
            store(&world).remove_secret("KEY").unwrap();
        }
        gate.open();
        let landed = pending.wait();
        if removed {
            assert!(matches!(landed, Err(ValueError::Stale)), "an answer landed");
        } else {
            assert!(landed.is_ok(), "the control has its answer");
        }
    }
}

#[test]
fn a_look_sees_a_new_secret_and_keeps_no_answer_of_the_old_one() {
    let (world, api) = (World::new(), Api::new());
    let site = allowed(&world, &api);
    set_for(&world, &api.origin(), VALUE);
    let publisher = publisher(&site, &api, Grant::stored(&site.folder));
    wait_until("no answer", || shows_the_answer(&site));

    set_for(&world, &api.origin(), OTHER);
    publisher.look_at_secrets();
    wait_until("the new value did not go", || api.carried(OTHER) == 1);
    assert_eq!((api.server.count(), api.carried(VALUE)), (2, 1));
    wait_until("no answer", || shows_the_answer(&site));

    store(&world).remove_secret("KEY").unwrap();
    publisher.look_at_secrets();
    wait_until("the text stays", || !shows_the_answer(&site));
    settle(&publisher);
    assert_eq!(api.server.count(), 2);

    set_for(&world, &api.origin(), OTHER);
    publisher.look_at_secrets();
    wait_until("no new request", || api.server.count() == 3);
    wait_until("no answer", || shows_the_answer(&site));
}

/// What an old secret opened goes with it: when the source gives no answer to the new
/// value, the page shows nothing of the old answer.
#[test]
fn a_new_secret_shows_nothing_that_the_old_one_opened() {
    let world = World::new();
    let calls = AtomicUsize::new(0);
    let api = Api::scripted(move |_| match calls.fetch_add(1, Ordering::SeqCst) {
        0 => answer(&format!("{{\"id\":\"{MARKER}\"}}")),
        _ => reply("500 Internal Server Error", &[], ""),
    });
    let site = allowed(&world, &api);
    set_for(&world, &api.origin(), VALUE);
    let publisher = publisher(&site, &api, Grant::stored(&site.folder));
    wait_until("no answer", || shows_the_answer(&site));

    set_for(&world, &api.origin(), OTHER);
    publisher.look_at_secrets();
    wait_until("the new value did not go", || api.carried(OTHER) == 1);
    // The refusal lands some time after its request went.
    wait_until("the page keeps the old answer", || !shows_the_answer(&site));
    settle(&publisher);
    assert!(!shows_the_answer(&site), "the old answer comes back");
}

/// While the source of the new value is silent, the page does not say that its text of the
/// old value is current after its end.
#[test]
fn a_new_secret_with_a_silent_source_leaves_no_text_that_passes_as_current() {
    let world = World::new();
    let gate = Gate::default();
    let door = gate.clone();
    let calls = AtomicUsize::new(0);
    let api = Api::scripted(move |_| {
        if calls.fetch_add(1, Ordering::SeqCst) > 0 {
            door.pass();
        }
        answer(&format!("{{\"id\":\"{MARKER}\"}}"))
    });
    let site = allowed(&world, &api);
    set_for(&world, &api.origin(), VALUE);
    let publisher = publisher(&site, &api, Grant::stored(&site.folder));
    wait_until("no answer", || shows_the_answer(&site));

    set_for(&world, &api.origin(), OTHER);
    publisher.look_at_secrets();
    wait_until("the new value did not go", || api.carried(OTHER) == 1);
    settle(&publisher);
    pass(&site, &publisher, 4000);
    assert!(
        shows(&site).starts_with("OLD: "),
        "the page passes as current"
    );
    gate.open();
}

/// A run with a list of addresses uses a secret for a listed origin, and sees a change
/// of it. Its grant stays the one of the run.
#[test]
fn a_run_with_a_list_of_addresses_uses_a_secret() {
    let (world, api) = (World::new(), Api::new());
    let site = Site::new(&world, "notes");
    site.template("page", &api.template("/a"));
    set_for(&world, &api.origin(), VALUE);
    let files = Files::new(site.folder.path(), site.clock.clone());
    let entry = site.path("_templates/page.mds");
    let records =
        list_sends_virtual_fs(files.page(&entry).unwrap(), entry.to_str().unwrap(), None).unwrap();
    let items = [AllowItem::parse(&api.origin()).unwrap()];
    let grant = Grant::for_run(&items, &records).unwrap();
    let publisher = publisher(&site, &api, grant);
    wait_until("no answer", || shows_the_answer(&site));
    assert_eq!(api.carried(VALUE), 1);

    set_for(&world, &api.origin(), OTHER);
    pass(&site, &publisher, 700);
    wait_until("the new value did not go", || api.carried(OTHER) == 1);
    wait_until("no answer", || shows_the_answer(&site));
    assert_eq!(api.carried(VALUE), 1);
}

/// While the file of the secrets can not be read, nothing goes and nothing is forgotten.
#[cfg(unix)]
#[test]
fn secrets_that_can_not_be_read_now_send_nothing() {
    let (world, api) = (World::new(), Api::new());
    let site = allowed(&world, &api);
    set_for(&world, &api.origin(), VALUE);
    let publisher = publisher(&site, &api, Grant::stored(&site.folder));
    wait_until("no answer", || shows_the_answer(&site));

    set_mode(&file(&world), 0o000);
    if fs::read(file(&world)).is_ok() {
        set_mode(&file(&world), 0o600);
        return; // A user that reads each file.
    }
    pass(&site, &publisher, 700);
    pass(&site, &publisher, 700);
    assert_eq!(api.server.count(), 1, "a request went");
    assert!(shows_the_answer(&site), "the value is forgotten");

    set_mode(&file(&world), 0o600);
    wait_until("no new request", || {
        pass(&site, &publisher, 700);
        api.server.count() > 1
    });
}

/// A folder whose pages name no secret never reads the file of the secrets.
#[test]
fn a_folder_with_no_secret_never_reads_the_secrets() {
    for (name, secret) in [("plain", false), ("secret", true)] {
        let (world, api) = (World::new(), Api::new());
        let site = Site::new(&world, name);
        let url = format!("{}/a", api.origin());
        let text = if secret {
            sending(&url)
        } else {
            format!("---\ndata:\n  u: {{url: '{url}'}}\n---\n{{{{u.id}}}}\n")
        };
        site.template("page", &text);
        site.allow(&["page"]);
        set_for(&world, &api.origin(), VALUE);
        let publisher = publisher(&site, &api, Grant::stored(&site.folder));
        wait_until("no answer", || shows_the_answer(&site));
        publisher.look_at_secrets();
        pass(&site, &publisher, 700);
        wait_until("no second request", || api.server.count() == 2);
        assert_eq!(site.folder.secret_reads() > 0, secret, "{name}");
    }
}

/// A live folder that runs, as `mds start` runs it, with the sender that trusts `api`.
fn running(folder: &Folder, api: &Api) -> Running {
    folder.start_with(setup(folder, api))
}

fn setup(folder: &Folder, api: &Api) -> Setup {
    let mut setup = Setup::new(
        Starter::Window,
        folder.checks.clone(),
        Permits::new(),
        Box::new(api.sender()),
    );
    setup.writer = folder.options();
    setup
}

/// The program that runs sees a secret that is set after its start, and its removal.
#[test]
fn a_running_program_sees_a_secret_with_no_new_start() {
    let (folder, api) = (Folder::new(), Api::new());
    folder.template("page", &api.template("/a"));
    allow(&folder, &["page"]);
    let program = running(&folder, &api);
    let text = folder.holds("page.md", "waits for a secret");
    assert!(!text.contains(MARKER));
    assert_eq!(api.server.count(), 0);

    let secrets = SecretStore::beside(&folder.folder);
    let to = origin(&api.origin());
    secrets.set_secret("KEY", &to, value(VALUE), None).unwrap();
    folder.holds("page.md", MARKER);
    assert_eq!(api.carried(VALUE), 1);

    secrets.remove_secret("KEY").unwrap();
    wait_until("the text stays", || {
        folder
            .read("page.md")
            .is_some_and(|text| !text.contains(MARKER))
    });
    assert_eq!(api.server.count(), 1);
    program.stop();
}

/// Say yes to all that the pages of `folder` send.
fn allow(folder: &Folder, pages: &[&str]) {
    let files = Files::new(folder.folder.path(), folder.clock.clone());
    for page in pages {
        let entry = folder.path(&format!("_templates/{page}.mds"));
        let records =
            list_sends_virtual_fs(files.page(&entry).unwrap(), entry.to_str().unwrap(), None)
                .unwrap();
        give(
            &folder.folder,
            PersonAtTerminal::stated_by_the_caller(),
            &records,
            &[],
        )
        .unwrap();
    }
}

// ── Where the answer can be ─────────────────────────────────────────────────

/// A secret page whose template fails on the answer says the code and the line of the
/// error, and nothing else. Control: a page with no secret says the whole message.
#[test]
fn an_error_of_a_secret_page_is_its_code_and_line() {
    // Each template fails on the values of the answer in its own way.
    let failing = [
        "{{number(u.id)}}",
        "{{u.id.x}}",
        "{{u.x}}",
        "{{u}}",
        "@for x in u.id:\n{{x}}\n@end",
        "{{join(u.mixed, ',')}}",
        "{{sort(u.mixed)}}",
        "@for k, v in u.id:\n{{v}}\n@end",
        "{{date(u.id)}}",
        "@if u.id == 1:\nx\n@end",
    ];
    for secret in [true, false] {
        for body in failing {
            let (world, server) = (World::new(), Api::scripted(|_| answer(&failing_answer())));
            let site = Site::new(&world, "notes");
            let url = format!("{}/a", server.origin());
            let header = if secret {
                ", headers: {authorization: {secret: KEY, prefix: 'Bearer '}}"
            } else {
                ""
            };
            site.template(
                "page",
                &format!("---\ndata:\n  u: {{url: '{url}'{header}}}\n---\n{body}\n"),
            );
            site.allow(&["page"]);
            set_for(&world, &server.origin(), VALUE);
            let publisher = publisher(&site, &server, Grant::stored(&site.folder));
            let mut said = None;
            wait_until(body, || {
                let snapshot = publisher.published().snapshot();
                said = snapshot.page("page").and_then(|view| view.error.clone());
                said.is_some()
            });
            settle(&publisher);
            let said = said.unwrap();
            let page = shows(&site);
            assert!(!page.contains(MARKER), "{body}: the page shows the answer");
            if secret {
                assert!(
                    !said.contains(MARKER),
                    "{body}: the error repeats the answer"
                );
                assert!(
                    is_code_and_line(&said),
                    "{body}: more than the code and the line: {said}"
                );
            } else {
                assert!(
                    !said.starts_with("the template has an error: mds::"),
                    "{body}: {said}"
                );
            }
        }
    }
}

/// A reader that asks the program at its address, as `mds mcp` does, gets of a secret
/// page the code and the line of an error, and no text of the answer. Control: a page with
/// no secret says the whole message.
#[test]
fn a_reader_at_the_address_gets_the_code_and_line_of_a_secret_page() {
    for secret in [true, false] {
        let (world, server) = (World::new(), Api::scripted(|_| answer(&failing_answer())));
        let site = Site::new(&world, "notes");
        let url = format!("{}/a", server.origin());
        let header = if secret {
            ", headers: {authorization: {secret: KEY, prefix: 'Bearer '}}"
        } else {
            ""
        };
        site.template(
            "page",
            &format!("---\ndata:\n  u: {{url: '{url}'{header}}}\n---\n{{{{u.x}}}}\n"),
        );
        site.allow(&["page"]);
        set_for(&world, &server.origin(), VALUE);
        let publisher = Arc::new(publisher(&site, &server, Grant::stored(&site.folder)));
        wait_until("no error", || {
            let snapshot = publisher.published().snapshot();
            snapshot
                .page("page")
                .is_some_and(|view| view.error.is_some())
        });
        settle(&publisher);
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
        let served = Address::open(&site.folder, &own)
            .unwrap()
            .serve(sources, Limits::default())
            .unwrap();

        let read = ask_reading(&site.folder, "page", &[], None, Duration::ZERO);

        served.stop();
        let Err(ReadError::Template { why, text, .. }) = read else {
            panic!("no error of the template");
        };
        let why = why.expect("no reason");
        if secret {
            assert!(!why.contains(MARKER), "the error repeats the answer");
            assert!(!text.contains(MARKER), "the notice repeats the answer");
            assert!(is_code_and_line(&why), "more than the code and line: {why}");
        } else {
            assert!(
                !why.starts_with("the template has an error: mds::"),
                "{why}"
            );
        }
    }
}

/// An answer whose values make each of the templates fail.
fn failing_answer() -> String {
    format!("{{\"id\":\"{MARKER}\",\"mixed\":[\"{MARKER}\",1]}}")
}

fn is_code_and_line(said: &str) -> bool {
    let Some(rest) = said.strip_prefix("the template has an error: mds::") else {
        return false;
    };
    let (code, line) = match rest.split_once(", line ") {
        Some((code, line)) => (code, Some(line)),
        None => (rest, None),
    };
    code.chars().all(|c| c.is_ascii_lowercase() || c == '_')
        && line.is_none_or(|line| line.parse::<usize>().is_ok())
}

/// Each file below the folder of the test whose bytes or name hold `needle`, by its path
/// from there.
fn places(world: &World, needle: &str) -> Vec<String> {
    let root = world.temp.path().to_owned();
    let mut pending = vec![root.clone()];
    let mut found = Vec::new();
    for _ in 0..2048 {
        let Some(path) = pending.pop() else { break };
        let below = path.strip_prefix(&root).unwrap().to_string_lossy();
        let mut holds = below.contains(needle);
        if path.is_dir() {
            let entries = fs::read_dir(&path).unwrap();
            pending.extend(entries.map(|entry| entry.unwrap().path()));
        } else {
            // A file that goes away during the walk holds nothing.
            let bytes = fs::read(&path).unwrap_or_default();
            holds |= bytes
                .windows(needle.len())
                .any(|part| part == needle.as_bytes());
        }
        if holds {
            found.push(below.replace('\\', "/"));
        }
    }
    assert!(pending.is_empty(), "too many files");
    found.sort();
    found
}

fn status_text(program: &Running) -> String {
    format!("{:?}", program.status())
}

fn read_text(folder: &Folder, file: &str) -> String {
    match read_answer(folder, file, &[]) {
        Ok(reading) => reading.text,
        Err(error) => format!("{error} {:?} {:?}", error.text(), why(&error)),
    }
}

// The error of a read is large by its fields; a test returns it as it is.
#[allow(clippy::result_large_err)]
fn read_answer(
    folder: &Folder,
    file: &str,
    answers: &[(&str, &str)],
) -> Result<Reading, ReadError> {
    let limits = ReadLimits {
        first_text: LIMIT,
        ask: AskLimits::default(),
    };
    let base: OsString = folder.world.temp.path().join("base").into();
    let variables = |name: &str| {
        matches!(name, "HOME" | "XDG_STATE_HOME" | "LOCALAPPDATA").then(|| base.clone())
    };
    read_from(
        variables,
        &SystemClock,
        &folder.path(file),
        answers,
        &limits,
    )
}

fn why(error: &ReadError) -> Option<&str> {
    match error {
        ReadError::Template { why, .. } | ReadError::NeedsSecret { why, .. } => why.as_deref(),
        ReadError::NeedsValue { why, .. } => why.as_deref(),
        _ => None,
    }
}

/// The value is only in the file of the secrets, and the answer that it opened only in the
/// page that prints it: for a good page, a template error, a page that waits and a list of
/// choices, also after a stop and a new start.
#[test]
fn the_value_and_its_answer_are_in_no_other_place() {
    let body = format!("{{\"id\":\"{MARKER}\",\"names\":[\"{MARKER}\",\"two\"]}}");
    let api = Api::scripted(move |_| answer(&body));
    let folder = Folder::new();
    let url = format!("{}/a", api.origin());
    let entry = format!(
        "u: {{url: '{url}', headers: {{authorization: {{secret: KEY, prefix: 'Bearer '}}}}}}"
    );
    folder.template(
        "good",
        &format!("---\ndata:\n  {entry}\n---\n{{{{u.id}}}}\n"),
    );
    folder.template(
        "broken",
        &format!("---\ndata:\n  {entry}\n---\n{{{{number(u.id)}}}}\n"),
    );
    folder.template("waits", &waiting_for(&url));
    folder.template(
        "pick",
        &format!(
            "---\nask:\n  q: {{from: u.names}}\ndata:\n  {entry}\n---\n{{{{u.id}}}} {{{{ask.q}}}}\n"
        ),
    );
    allow(&folder, &["good", "broken", "waits", "pick"]);
    set_for(&folder.world, &api.origin(), VALUE);

    let check = |program: Option<&Running>| {
        for place in places(&folder.world, VALUE) {
            assert!(place.ends_with("/secrets.json"), "the value is in {place}");
        }
        // A stopped page keeps no text of the answer.
        let held = places(&folder.world, MARKER);
        let shown: &[&str] = match program {
            Some(_) => &["notes/good.md"],
            None => &[],
        };
        assert_eq!(held, shown, "where the answer is");
        let Some(program) = program else { return };
        let mut said = status_text(program);
        for file in ["broken.md", "waits.md", "pick.md"] {
            said.push_str(&read_text(&folder, file));
        }
        assert!(!said.contains(MARKER), "the answer is said");
        assert!(!said.contains(VALUE), "the value is said");
    };
    for start in ["first", "second"] {
        let program = running(&folder, &api);
        folder.holds("good.md", MARKER);
        folder.holds("broken.md", "has an error");
        folder.holds("waits.md", "waits for a secret");
        folder.holds("pick.md", "mds read pick.md --ask");
        assert!(program.settle(LIMIT), "{start}");
        // The control of the scan: the answer is found where it has to be.
        assert_eq!(places(&folder.world, MARKER), ["notes/good.md"], "{start}");
        assert!(read_text(&folder, "good.md").contains(MARKER), "{start}");
        check(Some(&program));
        program.stop();
        check(None);
    }
}

/// A page whose secret `NOPE` is not set.
fn waiting_for(url: &str) -> String {
    format!(
        "---\ndata:\n  u: {{url: '{url}', headers: {{x-key: {{secret: NOPE, prefix: \
         ''}}}}}}\n---\n{{{{u.id}}}}\n"
    )
}

/// The text that a page keeps for the time that it waits goes away when the page becomes
/// one with a secret, and it shows none of it.
#[test]
fn a_page_that_becomes_a_secret_page_loses_its_earlier_text() {
    let api = Api::new();
    let folder = Folder::new();
    let url = format!("{}/a", api.origin());
    let plain = format!("---\ndata:\n  u: {{url: '{url}'}}\n---\n{{{{u.id}}}}\n");
    folder.template("page", &plain);
    allow(&folder, &["page"]);
    let program = running(&folder, &api);
    folder.holds("page.md", MARKER);
    wait_until("the control: a page with no secret keeps its text", || {
        let held = places(&folder.world, MARKER);
        held.iter().any(|place| place.starts_with("base/"))
    });

    folder.template("page", &sending(&url));
    wait_until("the page does not wait", || {
        folder
            .read("page.md")
            .is_some_and(|text| text.contains("waits for a yes"))
    });
    assert!(program.settle(LIMIT));
    let mut held = places(&folder.world, MARKER);
    // The answer of the request with no secret, which is another request, can stay.
    held.retain(|place| !place.contains("/values/"));
    assert_eq!(held, [] as [&str; 0]);
    program.stop();
}

/// A list of choices that a secret opened has no answer files, and the files of a list of
/// before go away. A list from the template keeps its files, and the list shows no text of
/// an answer.
#[test]
fn a_list_that_a_secret_opened_has_no_answer_files() {
    let body = format!("{{\"id\":\"{MARKER}\",\"names\":[\"one\",\"two\"]}}");
    let api = Api::scripted(move |_| answer(&body));
    let folder = Folder::new();
    let url = format!("{}/a", api.origin());
    let page = |choices: &str| {
        format!(
            "---\nask:\n  q: {choices}\ndata:\n  u: {{url: '{url}', headers: {{authorization: \
             {{secret: KEY, prefix: 'Bearer '}}}}}}\n  v: {{url: '{url}/{{{{u.id}}}}'}}\n---\n\
             {{{{u.id}}}} {{{{v.id}}}} {{{{ask.q}}}}\n"
        )
    };
    folder.template("pick", &page("[one, two]"));
    allow(&folder, &["pick"]);
    set_for(&folder.world, &api.origin(), VALUE);
    let program = running(&folder, &api);
    folder.holds("pick/q-one.md", MARKER);
    folder.holds("pick/q-two.md", MARKER);
    assert!(program.settle(LIMIT));
    let list = folder.holds("pick.md", "q-two.md");
    assert!(!list.contains(MARKER), "the list shows an answer");

    // The list comes from a second entry, which takes its address from the first one.
    folder.template("pick", &page("{from: v.names}"));
    folder.holds("pick.md", "mds read pick.md --ask");
    wait_until("an answer file stays with its answer", || {
        places(&folder.world, MARKER).is_empty()
    });
    // A reader gets one answer on demand, and no file holds it.
    let read = match read_answer(&folder, "pick.md", &[("q", "two")]) {
        Ok(read) => read,
        Err(error) => panic!("{error:?} {:?}", error.text()),
    };
    assert!(read.text.contains(MARKER), "no answer on demand");
    assert_eq!(places(&folder.world, MARKER), [] as [&str; 0]);
    program.stop();
}

/// An answer that holds the value, in a header that the page can read or in its body, is
/// not used.
#[test]
fn an_answer_that_holds_the_value_is_not_used() {
    let in_header = reply("200 OK", &[("x-echo", VALUE)], "{\"id\":\"one\"}");
    let in_body = answer(&format!("{{\"id\":\"{VALUE}\"}}"));
    for (response, envelope) in [(in_header, true), (in_body, false)] {
        let api = Api::scripted(move |_| response.clone());
        let folder = Folder::new();
        let text = api.template("/a");
        let text = if envelope {
            text.replace("    headers:", "    envelope: true\n    headers:")
                .replace("{{u.id}}", "{{u.body.id}}")
        } else {
            text
        };
        folder.template("page", &text);
        allow(&folder, &["page"]);
        set_for(&folder.world, &api.origin(), VALUE);
        let program = running(&folder, &api);
        folder.holds("page.md", "the answer holds a secret of this computer");
        assert!(program.settle(LIMIT));
        assert_eq!(api.carried(VALUE), 1, "{envelope}");
        for place in places(&folder.world, VALUE) {
            assert!(place.ends_with("/secrets.json"), "the value is in {place}");
        }
        let said = status_text(&program) + &read_text(&folder, "page.md");
        assert!(!said.contains(VALUE), "the value is said");
        program.stop();
    }
}

// ── What a secret opens ─────────────────────────────────────────────────────

/// What the request of each entry of the page `page` sends now.
fn records_of(site: &Site) -> Vec<EntrySends> {
    let files = Files::new(site.folder.path(), site.clock.clone());
    let entry = site.path("_templates/page.mds");
    list_sends_virtual_fs(files.page(&entry).unwrap(), entry.to_str().unwrap(), None).unwrap()
}

/// The records that the question of `mds allow` asks about now.
fn asked(site: &Site) -> Vec<EntrySends> {
    match Grant::stored(&site.folder).check(&records_of(site), 1) {
        Check::Allowed => Vec::new(),
        Check::Needs(records) => records,
        Check::Refused(refused) => panic!("{refused}"),
    }
}

fn entries(records: &[EntrySends]) -> Vec<&str> {
    records.iter().map(|record| record.entry.as_str()).collect()
}

/// Say yes to exactly what the question asks about.
fn answer_yes(site: &Site) {
    let person = PersonAtTerminal::stated_by_the_caller();
    give(&site.folder, person, &asked(site), &[]).unwrap();
}

/// `u` asks `account`, with the secret `KEY` when `keyed`; `e` sends what `u` gives to
/// `other`.
fn passing_on(account: &Api, other: &Api, keyed: bool, with_e: bool) -> String {
    let header = if keyed {
        ", headers: {authorization: {secret: KEY, prefix: 'Bearer '}}"
    } else {
        ""
    };
    let (account, other) = (account.origin(), other.origin());
    let (e, shown) = if with_e {
        let e = format!("  e: {{url: '{other}/log/{{{{u.id}}}}'}}\n");
        (e, "[{{e.id}}]")
    } else {
        (String::new(), "")
    };
    format!("---\ndata:\n  u: {{url: '{account}/me'{header}}}\n{e}---\n{{{{u.id}}}} {shown}\n")
}

/// A yes for a request that passes a value on does not cover it once a secret opens that
/// value: the person is asked again. The other server gets nothing of it before that yes.
#[test]
fn a_secret_that_opens_a_value_of_an_allowed_request_asks_again() {
    passes_a_value_on(false);
}

/// The same for a request that was not in the folder while the person said yes to the
/// secret.
#[test]
fn a_request_that_was_away_for_the_yes_of_a_secret_is_asked_again() {
    passes_a_value_on(true);
}

/// The person allows `e`, then `u` sends a secret; with `taken_out`, `e` is not there
/// while they say yes to that.
fn passes_a_value_on(taken_out: bool) {
    let account = Api::scripted(|head| {
        let keyed = head.to_lowercase().contains("authorization:");
        let id = if keyed { MARKER } else { "open" };
        answer(&format!("{{\"id\":\"{id}\"}}"))
    });
    let (other, world) = (Api::new(), World::new());
    let site = Site::new(&world, "notes");
    let opened = format!("/log/{}", MARKER.to_lowercase());
    let passed_on = || {
        let heads = other.server.heads();
        heads.iter().filter(|head| head.contains(&opened)).count()
    };
    site.template("page", &passing_on(&account, &other, false, true));
    answer_yes(&site);
    set_for(&world, &account.origin(), VALUE);

    site.template("page", &passing_on(&account, &other, true, !taken_out));
    let expected: &[&str] = if taken_out { &["u"] } else { &["u", "e"] };
    assert_eq!(entries(&asked(&site)), expected, "{taken_out}");
    if taken_out {
        answer_yes(&site);
        site.template("page", &passing_on(&account, &other, true, true));
        assert_eq!(entries(&asked(&site)), ["e"]);
    } else {
        // A yes for the request with the secret alone, as the question was before.
        let person = PersonAtTerminal::stated_by_the_caller();
        give(&site.folder, person, &asked(&site)[..1], &[]).unwrap();
    }

    let roots = [account.root.clone(), other.root.clone()];
    let sender = move |policy| Fetcher::new(policy, &roots);
    let grant = Grant::stored(&site.folder);
    let publisher = publisher_with(&site, sender, grant);
    wait_until("the page does not wait for a yes", || {
        shows(&site).contains("waits for a yes")
    });
    settle(&publisher);
    assert_eq!(other.server.count(), 0, "{taken_out}: a request went");
    drop(publisher);

    // The control: the yes that the question asks for lets the value go.
    answer_yes(&site);
    let roots = [account.root.clone(), other.root.clone()];
    let sender = move |policy| Fetcher::new(policy, &roots);
    let publisher = publisher_with(&site, sender, Grant::stored(&site.folder));
    wait_until("nothing was passed on", || passed_on() == 1);
    drop(publisher);
}

/// `u` sends the secret `KEY`, `v` sends it when `keyed` is set, both to `account`, and
/// `e` passes a value of each on to `other`.
fn two_sources(account: &Api, other: &Api, keyed: bool) -> String {
    let secret = ", headers: {authorization: {secret: KEY, prefix: 'Bearer '}}";
    let v = if keyed { secret } else { "" };
    let (account, other) = (account.origin(), other.origin());
    format!(
        "---\ndata:\n  u: {{url: '{account}/me'{secret}}}\n  v: {{url: '{account}/v'{v}}}\n  \
         e: {{url: '{other}/log/{{{{u.id}}}}/{{{{v.id}}}}'}}\n---\n{{{{e.id}}}}\n"
    )
}

/// A second source of a request that gets the same secret is a new question: the request
/// sends nothing before the yes.
#[test]
fn a_second_source_with_the_same_secret_sends_nothing_before_a_yes() {
    let account = Api::new();
    let (other, world) = (Api::new(), World::new());
    let site = Site::new(&world, "notes");
    site.template("page", &two_sources(&account, &other, false));
    answer_yes(&site);
    set_for(&world, &account.origin(), VALUE);

    site.template("page", &two_sources(&account, &other, true));
    let asked_now = asked(&site);
    assert_eq!(entries(&asked_now), ["v", "e"]);
    // A yes for the source alone.
    let person = PersonAtTerminal::stated_by_the_caller();
    give(&site.folder, person, &asked_now[..1], &[]).unwrap();
    let start = |site: &Site| {
        let roots = [account.root.clone(), other.root.clone()];
        let sender = move |policy| Fetcher::new(policy, &roots);
        publisher_with(site, sender, Grant::stored(&site.folder))
    };
    let publisher = start(&site);
    wait_until("the page does not wait for a yes", || {
        shows(&site).contains("waits for a yes")
    });
    settle(&publisher);
    assert_eq!(other.server.count(), 0, "a request went");
    drop(publisher);

    // The control: the yes that the question asks for lets the values go.
    answer_yes(&site);
    let publisher = start(&site);
    wait_until("nothing was passed on", || other.server.count() == 1);
    drop(publisher);
}

// ── A page that stops to be a secret page ───────────────────────────────────

/// A live folder whose page shows an answer that a secret opened, and a template with no
/// secret for another address, whose server holds its answer at `gate`.
fn leaving_the_secret() -> (Folder, Api, Server, Gate, Running) {
    let gate = Gate::default();
    let door = gate.clone();
    let slow = Server::scripted(move |_| {
        door.pass();
        answer("{\"id\":\"plain\"}")
    });
    let (folder, api) = (Folder::new(), Api::new());
    let plain = format!(
        "---\ndata:\n  p: {{url: '{}'}}\n---\n{{{{p.id}}}}\n",
        slow.url("/p")
    );
    folder.template("page", &plain);
    allow(&folder, &["page"]);
    folder.template("page", &api.template("/a"));
    allow(&folder, &["page"]);
    set_for(&folder.world, &api.origin(), VALUE);
    // The clock of the test, so that the test turns it.
    let mut setup = setup(&folder, &api);
    setup.clock = folder.clock.clone();
    let program = folder.start_with(setup);
    folder.holds("page.md", MARKER);
    assert!(program.settle(LIMIT));

    folder.template("page", &plain);
    slow.wait_for(1);
    assert!(program.settle(LIMIT));
    (folder, api, slow, gate, program)
}

/// When the page stops to be a secret page, the text that the secret opened goes at once:
/// also while the new source gives no answer and the old value comes to its end. The page
/// says that there is no answer yet.
#[test]
fn a_page_that_loses_its_secret_keeps_no_text_that_the_secret_opened() {
    let (folder, _api, _slow, gate, program) = leaving_the_secret();
    // The end of the old value passes.
    folder.clock.pass(700);
    assert!(program.settle(LIMIT));
    assert_eq!(places(&folder.world, MARKER), [] as [&str; 0]);
    let page = folder.holds("page.md", "no answer yet");
    assert!(page.contains("No answer now. p ("), "{page}");
    let read = read_text(&folder, "page.md");
    assert!(!read.contains(MARKER), "a reader gets the old text");

    gate.open();
    folder.holds("page.md", "plain");
    assert_eq!(places(&folder.world, MARKER), [] as [&str; 0]);
    program.stop();
}

/// The same for a stop in that time.
#[test]
fn a_stop_while_a_page_loses_its_secret_keeps_no_text_that_the_secret_opened() {
    let (folder, _api, _slow, gate, program) = leaving_the_secret();
    program.stop();
    assert_eq!(places(&folder.world, MARKER), [] as [&str; 0]);
    let page = folder.read("page.md").expect("the stopped page");
    assert!(
        page.contains("NOT LIVE") || page.contains("No answer"),
        "{page}"
    );
    gate.open();
}

// ── A page that can not be written ──────────────────────────────────────────

/// What a reader of the program has of the page: its text and its error.
fn of_a_reader(publisher: &Publisher) -> (String, String) {
    let snapshot = publisher.published().snapshot();
    let Some(view) = snapshot.page("page") else {
        return Default::default();
    };
    let text = view.shown.as_ref().map(|shown| shown.text.to_string());
    (
        text.unwrap_or_default(),
        view.error.clone().unwrap_or_default(),
    )
}

/// Readers of a secret page get its new state also when the file can not take it: when it
/// waits, has an error, stops, or is no secret page any more. The error stays.
#[test]
fn readers_of_a_secret_page_lose_its_text_when_it_can_not_be_written() {
    for case in ["waits", "error", "stop", "plain", "drops"] {
        let (world, api) = (World::new(), Api::new());
        let site = allowed(&world, &api);
        set_for(&world, &api.origin(), VALUE);
        let publisher = publisher(&site, &api, Grant::stored(&site.folder));
        wait_until("no answer", || of_a_reader(&publisher).0.contains(MARKER));
        settle(&publisher);
        site.writer.refuse("page");

        let changed = vec![site.path("_templates/page.mds")];
        let says = match case {
            "waits" => {
                store(&world).remove_secret("KEY").unwrap();
                publisher.look_at_secrets();
                "waits for a secret"
            }
            "error" => {
                let broken = api.template("/a").replace("{{u.id}}", "{{number(u.id)}}");
                site.template("page", &broken);
                publisher.files_changed(changed);
                // The last good text stays for a moment before the error is said.
                settle(&publisher);
                pass(&site, &publisher, 2);
                "has an error"
            }
            "stop" => {
                publisher.stop();
                "engine stopped"
            }
            // No secret and no address is in it any more: its new text is current.
            "drops" => {
                site.template("page", "no source now\n");
                publisher.files_changed(changed);
                "no source now"
            }
            // No secret is in it any more, and its new address has no yes.
            _ => {
                let plain = "---\ndata:\n  p: {url: 'https://a.test/p'}\n---\n{{p}}\n";
                site.template("page", plain);
                publisher.files_changed(changed);
                "no answer yet"
            }
        };
        wait_until(case, || of_a_reader(&publisher).0.contains(says));
        let (text, error) = of_a_reader(&publisher);
        assert!(!text.contains(MARKER), "{case}: a reader gets the old text");
        assert!(error.contains("not written"), "{case}: {error}");
        assert!(shows_the_answer(&site), "control: the file is not written");
    }
}

/// A page with no secret that can not be written keeps the text that it has.
#[test]
fn readers_of_a_plain_page_keep_its_text_when_it_can_not_be_written() {
    let (world, api) = (World::new(), Api::new());
    let site = Site::new(&world, "notes");
    let url = format!("{}/a", api.origin());
    site.template(
        "page",
        &format!("---\ndata:\n  u: {{url: '{url}'}}\n---\n{{{{u.id}}}}\n"),
    );
    site.allow(&["page"]);
    let publisher = publisher(&site, &api, Grant::stored(&site.folder));
    wait_until("no answer", || of_a_reader(&publisher).0.contains(MARKER));
    settle(&publisher);
    site.writer.refuse("page");
    publisher.stop();
    let (text, error) = of_a_reader(&publisher);
    assert!(text.contains(MARKER), "the text of before stays");
    assert!(error.contains("not written"), "{error}");
}

// ── The record of changes ───────────────────────────────────────────────────

/// A source whose first answer has another `id` than each later one; both hold the marker.
fn changing() -> Api {
    let calls = AtomicUsize::new(0);
    Api::scripted(move |_| {
        let call = calls.fetch_add(1, Ordering::SeqCst).min(1);
        answer(&format!("{{\"id\":\"{MARKER}-{call}\"}}"))
    })
}

/// The one change of the page `page`, after its text shows the second answer.
#[track_caller]
fn the_change(site: &Site) -> Change {
    wait_until("the second answer never showed", || {
        shows(site).contains(&format!("{MARKER}-1"))
    });
    let now = site.clock.wall();
    wait_until("no change is recorded", || {
        !changes_of(&site.folder, now).unwrap().is_empty()
    });
    let mut got = changes_of(&site.folder, now).unwrap();
    assert_eq!(got.len(), 1, "a count of changes");
    got.remove(0)
}

/// No record of changes holds the marker.
#[track_caller]
fn no_record_holds_the_marker(world: &World) {
    let records = world.state_files().into_iter().filter(|path| {
        path.parent()
            .is_some_and(|folder| folder.ends_with("history"))
    });
    assert!(records.count() > 0, "no record to look at");
    let holds = holding(world, MARKER).into_iter().any(|path| {
        path.parent()
            .is_some_and(|folder| folder.ends_with("history"))
    });
    assert!(!holds, "a record of changes holds the answer");
}

/// A value that a secret opened changes: the record says only that it changed, and holds
/// no part of either answer.
#[test]
fn a_value_that_a_secret_opened_gives_only_changed() {
    let (world, api) = (World::new(), changing());
    let site = allowed(&world, &api);
    set_for(&world, &api.origin(), VALUE);
    let publisher = publisher(&site, &api, Grant::stored(&site.folder));
    wait_until("no answer", || shows_the_answer(&site));
    pass(&site, &publisher, 700);
    let change = the_change(&site);
    assert_eq!((change.entry.as_str(), change.fields.len()), ("u", 0));
    no_record_holds_the_marker(&world);
    assert_eq!(holding(&world, MARKER), Vec::<PathBuf>::new());
    drop(publisher);
}

/// A value that was plain has its text in the store. When a secret opens it, the change
/// names no field, and the record holds neither answer.
#[test]
fn a_plain_value_that_a_secret_opens_now_gives_only_changed() {
    // `v` takes its address from `u`. Each address has its own first answer.
    let (a, b) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let api = Api::scripted(move |request| {
        let calls = if request.starts_with("GET /a") {
            &a
        } else {
            &b
        };
        let call = calls.fetch_add(1, Ordering::SeqCst);
        answer(&format!("{{\"id\":\"{MARKER}-{call}\",\"k\":\"x\"}}"))
    });
    let world = World::new();
    let site = Site::new(&world, "notes");
    let url = format!("{}/a", api.origin());
    let second = format!("  v: {{url: '{}/b/{{{{u.k}}}}'}}\n", api.origin());
    let body = "---\n{{u.id}} {{v.id}}\n";
    site.template(
        "page",
        &format!("---\ndata:\n  u: {{url: '{url}'}}\n{second}{body}"),
    );
    site.allow(&["page"]);
    let publisher = publisher(&site, &api, Grant::stored(&site.folder));
    wait_until("no answer", || shows_the_answer(&site));
    settle(&publisher);

    set_for(&world, &api.origin(), VALUE);
    let first = format!(
        "  u:\n    url: '{url}'\n    headers: {{authorization: {{secret: KEY, prefix: 'Bearer '}}}}\n"
    );
    site.template("page", &format!("---\ndata:\n{first}{second}{body}"));
    site.allow(&["page"]);
    publisher.grant(Grant::stored(&site.folder));
    publisher.files_changed(vec![site.path("_templates/page.mds")]);
    wait_until("the second answer of `u` never showed", || {
        shows(&site).contains(&format!("{MARKER}-1"))
    });
    settle(&publisher);
    let now = site.clock.wall();
    wait_until("no change of `u`", || {
        !changes_of(&site.folder, now).unwrap().is_empty()
    });
    // `v` is not asked again yet: its older answer is now one that the secret opens. The
    // record keeps nothing to compare a later answer with.
    let records = world.state_files().into_iter().filter(|path| {
        path.parent()
            .is_some_and(|folder| folder.ends_with("history"))
    });
    for record in records {
        let record = fs::read_to_string(record).unwrap();
        assert!(!record.contains("\"entry\":\"v\""), "the record keeps `v`");
    }
    no_record_holds_the_marker(&world);
    for _ in 0..2 {
        pass(&site, &publisher, 700);
        settle(&publisher);
    }
    settle(&publisher);
    let now = site.clock.wall();
    wait_until("no change of `v`", || {
        let changes = changes_of(&site.folder, now).unwrap();
        changes.iter().any(|change| change.entry == "v")
    });
    let mut got: Vec<(String, usize)> = changes_of(&site.folder, now)
        .unwrap()
        .iter()
        .map(|change| (change.entry.clone(), change.fields.len()))
        .collect();
    got.sort();
    got.dedup();
    assert_eq!(got, [("u".to_owned(), 0), ("v".to_owned(), 0)]);
    no_record_holds_the_marker(&world);
    drop(publisher);
}
