//! The secrets of a user, and what an answer that a secret opened leaves behind. Each
//! state folder is in a temporary folder with a given base. Each value here is invented.
//! No assertion prints a value or a whole file.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mds::{list_sends_virtual_fs, AllowItem, NetworkPolicy, Origin, SecretValue};
use mds_fetch::{Fetcher, SetupError};
use mds_runtime::folder::{Running, Setup};
use mds_runtime::publisher::{Host, Permits, Publisher};
use mds_runtime::refresh::Values;
use mds_runtime::secrets::{https_origin, SecretError, SecretStore, MAX_SECRETS};
use mds_runtime::snapshot::Files;
use mds_runtime::state::Starter;
use mds_runtime::trust::{give, Grant, PersonAtTerminal};
use rustls::pki_types::CertificateDer;

mod support;
use support::running::Folder;
use support::site::{pass, settle, specs, Site, LIMIT};
use support::{reply, Server, World};

const VALUE: &str = "invented-value-one-7Qx";
const OTHER: &str = "invented-value-two-4Kp";

fn origin(text: &str) -> Origin {
    https_origin(text).unwrap_or_else(|| panic!("an https origin: {text}"))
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

fn file(world: &World) -> PathBuf {
    root(world).join("secrets.json")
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
    assert_eq!(mode(&file(&world)), 0o600);

    secrets.remove_secret("KEY").unwrap();
    assert_eq!(names(&secrets), [pair("ZED", "https://other.example:8443")]);
    assert!(holding(&world, VALUE).is_empty(), "the value stays");
    assert!(matches!(
        secrets.remove_secret("KEY"),
        Err(SecretError::Unknown)
    ));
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
    let left = root(&world).join(format!(".mds-tmp-{random}.tmp"));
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
    set_mode(&root(&world), 0o500);
    let to = origin("https://api.example");
    let failed = secrets.set_secret("NEW", &to, value(OTHER), None);
    let removed = secrets.remove_secret("KEY");
    set_mode(&root(&world), 0o700);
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
    let values = Values::open(Arc::clone(&site.folder), site.clock.clone(), api.sender()).unwrap();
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
    let mut setup = Setup::new(
        Starter::Window,
        folder.checks.clone(),
        Permits::new(),
        Box::new(api.sender()),
    );
    setup.writer = folder.options();
    folder.start_with(setup)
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
        )
        .unwrap();
    }
}
