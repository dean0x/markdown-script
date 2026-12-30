//! The secrets of a user, and what an answer that a secret opened leaves behind. Each
//! state folder is in a temporary folder with a given base. Each value here is invented.
//! No assertion prints a value or a whole file.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use mds::{Origin, SecretValue};
use mds_runtime::secrets::{https_origin, SecretError, SecretStore, MAX_SECRETS};

mod support;
use support::World;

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
    store.set(name, &to, value(text), None).expect("set");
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
    secrets.set("ZED", &other, value(OTHER), None).unwrap();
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

    secrets.remove("KEY").unwrap();
    assert_eq!(names(&secrets), [pair("ZED", "https://other.example:8443")]);
    assert!(holding(&world, VALUE).is_empty(), "the value stays");
    assert!(matches!(secrets.remove("KEY"), Err(SecretError::Unknown)));
}

/// A name that is there is replaced only when the caller says which origin the person
/// saw, and only when that is still so.
#[test]
fn a_replace_needs_the_origin_that_was_seen() {
    let world = World::new();
    let secrets = store(&world);
    let (first, second) = (origin("https://api.example"), origin("https://two.example"));
    set(&secrets, "KEY", VALUE);

    let refused = secrets.set("KEY", &second, value(OTHER), None);
    assert!(matches!(&refused, Err(SecretError::There(now)) if *now == first));
    let refused = secrets.set("KEY", &second, value(OTHER), Some(&second));
    assert!(matches!(refused, Err(SecretError::Changed)));
    let refused = secrets.set("GONE", &second, value(OTHER), Some(&first));
    assert!(matches!(refused, Err(SecretError::Changed)));
    assert_eq!(names(&secrets), [pair("KEY", "https://api.example")]);
    assert!(holding(&world, OTHER).is_empty(), "a refused value stays");

    secrets
        .set("KEY", &second, value(OTHER), Some(&first))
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
                secrets.set("KEY", &to, value(OTHER), Some(&to)).unwrap();
            }
            _ => {
                fs::write(&left, OTHER).unwrap();
                secrets.remove("KEY").unwrap();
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
    let failed = secrets.set("NEW", &to, value(OTHER), None);
    let removed = secrets.remove("KEY");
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
        secrets.set("NEW", &to, value(OTHER), None),
        secrets.remove("KEY"),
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
        let refused = secrets.set(name, &to, value(VALUE), None);
        assert!(matches!(refused, Err(SecretError::Name)), "{name:?}");
    }
    let long = "v".repeat(8 * 1024);
    secrets.set("LONG", &to, value(&long), None).unwrap();
    let refused = secrets.set("LONGER", &to, value(&format!("{long}v")), None);
    assert!(matches!(refused, Err(SecretError::TooLong)));

    for number in 1..MAX_SECRETS {
        set(&secrets, &format!("k{number}"), VALUE);
    }
    let refused = secrets.set("more", &to, value(VALUE), None);
    assert!(matches!(refused, Err(SecretError::Full)));
    assert_eq!(names(&secrets).len(), MAX_SECRETS);
    secrets.set("k1", &to, value(OTHER), Some(&to)).unwrap();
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
