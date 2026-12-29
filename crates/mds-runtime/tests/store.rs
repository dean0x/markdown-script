//! The values of a live folder: what stays on disk, what stays in memory, and how long
//! a value is good.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mds::{CacheRule, DeclaredCache, RequestId, Response};
use mds_runtime::state::LiveFolder;
use mds_runtime::store::{lifetime, Answer, CacheRefused, Keep, Store};

mod support;
use support::World;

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
        turned: UNIX_EPOCH,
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
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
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
