//! The state folder. Each test gives its own base folder in a temporary folder, so no
//! test reads or writes the real home folder.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Barrier, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mds_runtime::state::{
    user_base, FolderLock, Owner, Relation, Starter, StateError, StateFolder,
};

/// An environment where each variable of a base names `base`.
fn env(base: &Path) -> impl FnMut(&str) -> Option<OsString> + '_ {
    move |name| {
        matches!(name, "HOME" | "XDG_STATE_HOME" | "LOCALAPPDATA")
            .then(|| base.as_os_str().to_owned())
    }
}

/// Windows gives a folder no number, only the time it was made, and folders of one clock
/// tick share it. So a test waits before and after it makes a folder.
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

    fn base(&self) -> PathBuf {
        self.temp.path().join("base")
    }

    fn state(&self) -> StateFolder {
        StateFolder::open(env(&self.base())).unwrap()
    }

    /// The folder of the program below the base.
    fn root(&self) -> PathBuf {
        user_base(env(&self.base())).unwrap().join("mds")
    }

    fn folder(&self, name: &str) -> PathBuf {
        let path = self.temp.path().join(name);
        settle();
        fs::create_dir_all(&path).unwrap();
        settle();
        path
    }

    /// The subfolders of the live folders, in name order.
    fn subfolders(&self) -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = fs::read_dir(self.root().join("live"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_dir())
            .collect();
        found.sort();
        found
    }
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// The base is the state place of the system, never the cache place.
#[test]
fn the_base_is_the_state_place_of_the_system() {
    let root = if cfg!(windows) { "C:\\x" } else { "/x" };
    let given = |name: &str| Some(OsString::from(format!("{root}/{name}")));
    let base = user_base(given).unwrap();
    let expected = if cfg!(windows) {
        PathBuf::from(format!("{root}/LOCALAPPDATA"))
    } else if cfg!(target_os = "macos") {
        PathBuf::from("/x/HOME/Library/Application Support")
    } else {
        PathBuf::from("/x/XDG_STATE_HOME")
    };
    assert_eq!(base, expected);

    if cfg!(all(unix, not(target_os = "macos"))) {
        for unset in [None, Some(OsString::new())] {
            let home = |name: &str| match name {
                "XDG_STATE_HOME" => unset.clone(),
                _ => given(name),
            };
            assert_eq!(
                user_base(home).unwrap(),
                PathBuf::from("/x/HOME/.local/state")
            );
        }
    }
}

/// An unset, a relative or a forbidden base is refused. The message names the variable
/// and never its value.
#[test]
fn a_bad_base_is_refused_and_its_value_is_not_shown() {
    let bad = [
        (None, "is unset"),
        (Some(""), "is unset"),
        (Some("relative-secret"), "is relative"),
        (Some("/secret\u{1b}x"), "holds a forbidden character"),
    ];
    for (value, why) in bad {
        let error = user_base(|_| value.map(OsString::from)).unwrap_err();
        let text = format!("{error} {error:?}");
        assert!(matches!(error, StateError::Base { .. }), "{text}");
        assert!(error.to_string().ends_with(why), "{text}");
        assert!(!text.contains("secret"), "{text}");
    }
}

/// Each level of the state folder is for its owner alone, and the record of a live folder
/// holds the format version and the identity of the folder. All of the state is below
/// `mds/live`, so it shares no name with the cache.
#[test]
fn the_state_folder_holds_private_folders_and_a_record() {
    let world = World::new();
    let notes = world.folder("notes");
    let live = world.state().live(&notes).unwrap();
    assert_eq!(live.path(), notes.canonicalize().unwrap());

    let names: Vec<_> = fs::read_dir(world.root())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["live"]);
    let subfolders = world.subfolders();
    let [sub] = subfolders.as_slice() else {
        panic!("one subfolder: {subfolders:?}");
    };
    let name = sub.file_name().unwrap().to_str().unwrap();
    assert!(
        name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()),
        "{name}"
    );
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(sub.join("record.json")).unwrap()).unwrap();
    assert_eq!(record["version"], 1);
    assert!(!record["identity"].as_str().unwrap().is_empty(), "{record}");
    #[cfg(unix)]
    {
        for folder in [world.root(), world.root().join("live"), sub.clone()] {
            assert_eq!(mode(&folder), 0o700, "{}", folder.display());
        }
        assert_eq!(mode(&sub.join("record.json")), 0o600);
    }
}

/// Each live folder has its own subfolder. A link to a folder is that folder. A new
/// folder at the same path gets a new record.
#[test]
fn each_live_folder_has_its_own_subfolder() {
    let world = World::new();
    let (a, b) = (world.folder("a"), world.folder("b"));
    let state = world.state();
    state.live(&a).unwrap();
    state.live(&b).unwrap();
    assert_eq!(world.subfolders().len(), 2);

    #[cfg(unix)]
    {
        let link = world.temp.path().join("link");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        state.live(&link).unwrap();
        assert_eq!(world.subfolders().len(), 2);
    }

    let records = || -> Vec<Vec<u8>> {
        world
            .subfolders()
            .iter()
            .map(|sub| fs::read(sub.join("record.json")).unwrap())
            .collect()
    };
    let before = records();
    // The old folder stays, so the new one can not take its identity again.
    fs::rename(&a, world.temp.path().join("old")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::create_dir(&a).unwrap();
    // Windows gives a new folder the creation time of the folder that had its name.
    if cfg!(unix) {
        state.live(&a).unwrap();
        assert_ne!(records(), before);
        assert_eq!(world.subfolders().len(), 2);
    }
}

/// A live folder inside, around or equal to the state folder is refused, also through a
/// link. Control: a folder beside it is not.
#[test]
fn a_live_folder_that_meets_the_state_folder_is_refused() {
    let world = World::new();
    let state = world.state();
    let inside = world.root().join("live").join("inside");
    fs::create_dir(&inside).unwrap();
    // Only the unix block below adds to the list.
    #[cfg_attr(windows, allow(unused_mut))]
    let mut refused = vec![
        world.root(),
        inside,
        world.base(),
        world.temp.path().to_path_buf(),
    ];
    #[cfg(unix)]
    {
        let link = world.temp.path().join("into-state");
        std::os::unix::fs::symlink(world.root(), &link).unwrap();
        refused.push(link);
    }
    for folder in refused {
        let error = state.live(&folder).unwrap_err();
        assert!(
            matches!(error, StateError::Overlap),
            "{}: {error:?}",
            folder.display()
        );
    }
    state.live(&world.folder("beside")).unwrap();
}

/// A live folder that is not there, or is a file, is refused with no path in the message.
#[test]
fn a_live_folder_that_is_no_folder_is_refused() {
    let world = World::new();
    let state = world.state();
    let file = world.temp.path().join("plain-secret-name");
    fs::write(&file, "x").unwrap();
    for folder in [file, world.temp.path().join("missing-secret-name")] {
        let error = state.live(&folder).unwrap_err();
        let text = format!("{error} {error:?}");
        assert!(matches!(error, StateError::Folder(_)), "{text}");
        assert!(!text.contains("secret-name"), "{text}");
    }
}

/// A state folder that other users can open is refused.
#[cfg(unix)]
#[test]
fn a_state_folder_that_is_not_private_is_refused() {
    use std::os::unix::fs::PermissionsExt as _;

    let world = World::new();
    world.state();
    for folder in [world.root(), world.root().join("live")] {
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        let error = StateFolder::open(env(&world.base())).unwrap_err();
        assert!(matches!(error, StateError::State(_)), "{error:?}");
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        world.state();
    }
}

// ── The lock of a folder ────────────────────────────────────────────────────

/// Until a new program has started its own image, it holds a copy of each open lock,
/// on macOS also for a moment after `spawn` returns. So a test that frees a lock and
/// takes it again must not run while a test starts a program.
static STARTS_A_PROGRAM: RwLock<()> = RwLock::new(());

fn no_program_starts() -> RwLockReadGuard<'static, ()> {
    STARTS_A_PROGRAM.read().unwrap_or_else(|e| e.into_inner())
}

fn start(command: &mut Command) -> Child {
    let _alone = STARTS_A_PROGRAM.write().unwrap_or_else(|e| e.into_inner());
    let child = command.spawn().unwrap();
    // A program that keeps a lock keeps it until it ends, long after this pause.
    std::thread::sleep(Duration::from_millis(500));
    child
}

fn lock(world: &World, folder: &Path, starter: Starter) -> Result<FolderLock, StateError> {
    world.state().live(folder).unwrap().claim(starter)
}

/// The refusal of a start: how the held folder stands to the new one, and its owner.
fn held(result: Result<FolderLock, StateError>) -> (Relation, Option<Owner>) {
    match result {
        Err(StateError::Held { relation, owner }) => (relation, owner),
        other => panic!("expected a held folder, got {other:?}"),
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// A folder has one owner. A second start gets the owner as data. A dropped lock is free.
#[test]
fn a_folder_has_one_owner() {
    let _quiet = no_program_starts();
    let world = World::new();
    let notes = world.folder("notes");
    let before = now();
    let first = lock(&world, &notes, Starter::Window).unwrap();
    let error = lock(&world, &notes, Starter::Autostart).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "this folder is in use by a window (process {})",
            std::process::id()
        )
    );
    let (relation, owner) = held(Err(error));
    let owner = owner.unwrap();
    assert_eq!(relation, Relation::Same);
    assert_eq!(owner.starter, Starter::Window);
    assert_eq!(owner.pid, std::process::id());
    assert!((before..=now()).contains(&owner.started), "{owner:?}");
    drop(first);
    let _second = lock(&world, &notes, Starter::Autostart).unwrap();
    let (_, owner) = held(lock(&world, &notes, Starter::Window));
    assert_eq!(owner.unwrap().starter, Starter::Autostart);
}

/// A folder inside, around or equal to a held folder is refused, also through a link.
/// Control: a folder beside it is not, and each passes after the lock is free.
#[test]
fn a_folder_that_meets_a_held_folder_is_refused() {
    let _quiet = no_program_starts();
    let world = World::new();
    let (p, q) = (world.folder("p"), world.folder("p/q"));
    let (r, beside) = (world.folder("p/q/r"), world.folder("p/s"));
    let held_q = lock(&world, &q, Starter::Window).unwrap();
    // Only the unix block below adds to the list.
    #[cfg_attr(windows, allow(unused_mut))]
    let mut cases = vec![(r.clone(), Relation::Inside), (p.clone(), Relation::Around)];
    #[cfg(unix)]
    for (name, target, relation) in [
        ("to-r", &r, Relation::Inside),
        ("to-p", &p, Relation::Around),
        ("to-q", &q, Relation::Same),
    ] {
        let link = world.temp.path().join(name);
        std::os::unix::fs::symlink(target, &link).unwrap();
        cases.push((link, relation));
    }
    for (folder, expected) in &cases {
        let (relation, owner) = held(lock(&world, folder, Starter::Window));
        assert_eq!(relation, *expected, "{}", folder.display());
        assert_eq!(owner.unwrap().pid, std::process::id());
    }
    drop(lock(&world, &beside, Starter::Window).unwrap());
    drop(held_q);
    for folder in [&r, &p] {
        drop(lock(&world, folder, Starter::Window).unwrap());
    }
}

#[cfg(target_os = "macos")]
fn made_at(folder: &Path, time: SystemTime) {
    use std::os::macos::fs::FileTimesExt as _;

    let times = fs::FileTimes::new().set_created(time);
    fs::File::open(folder).unwrap().set_times(times).unwrap();
}

#[cfg(windows)]
fn made_at(folder: &Path, time: SystemTime) {
    use std::os::windows::fs::{FileTimesExt as _, OpenOptionsExt as _};

    // The right to write the attributes, and the flag that a folder needs to open.
    let folder = fs::OpenOptions::new()
        .access_mode(0x0100)
        .custom_flags(0x0200_0000)
        .open(folder)
        .unwrap();
    let times = fs::FileTimes::new().set_created(time);
    folder.set_times(times).unwrap();
}

/// Windows gives a folder no number, only the time it was made. Folders that were made at
/// one time, the state folder among them, still do not meet.
#[cfg(any(windows, target_os = "macos"))]
#[test]
fn folders_made_at_one_time_do_not_meet() {
    let _quiet = no_program_starts();
    let world = World::new();
    world.state();
    let (notes, beside) = (world.folder("notes"), world.folder("beside"));
    let time = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    for folder in [&world.root(), &notes, &beside] {
        made_at(folder, time);
        assert_eq!(fs::metadata(folder).unwrap().created().unwrap(), time);
    }
    let _notes = lock(&world, &notes, Starter::Window).unwrap();
    let _beside = lock(&world, &beside, Starter::Window).unwrap();
}

/// The one subfolder of a world with one live folder.
fn only_subfolder(world: &World) -> PathBuf {
    let subfolders = world.subfolders();
    assert_eq!(subfolders.len(), 1, "{subfolders:?}");
    subfolders[0].clone()
}

/// An owner file that can not be read gives no owner, never a free lock.
#[test]
fn an_owner_file_that_cannot_be_read_gives_no_owner_and_no_free_lock() {
    let world = World::new();
    let notes = world.folder("notes");
    let _held = lock(&world, &notes, Starter::Window).unwrap();
    let file = only_subfolder(&world).join("owner.json");
    let good = fs::read_to_string(&file).unwrap();
    let damaged = [
        String::new(),
        good[..good.len() / 2].to_owned(),
        good.replace("\"version\":1", "\"version\":2"),
        good.replace('{', "{\"more\":1,"),
        format!("{good}{}", " ".repeat(1024)),
    ];
    let unknown = |case: &str| {
        let result = lock(&world, &notes, Starter::Window);
        assert!(
            result
                .as_ref()
                .is_err_and(|e| e.to_string() == "this folder is in use; the owner is not known"),
            "{case}: {result:?}"
        );
        assert_eq!(held(result), (Relation::Same, None), "{case}");
    };
    for text in &damaged {
        assert_ne!(*text, good);
        fs::write(&file, text).unwrap();
        unknown(text);
    }
    fs::remove_file(&file).unwrap();
    unknown("no file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let other = world.temp.path().join("owner-copy");
        fs::write(&other, &good).unwrap();
        std::os::unix::fs::symlink(&other, &file).unwrap();
        unknown("a link");
        fs::remove_file(&file).unwrap();
        fs::write(&file, &good).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        unknown("mode 0644");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fs::write(&file, &good).unwrap();
    let (_, owner) = held(lock(&world, &notes, Starter::Window));
    assert!(owner.is_some(), "control: the good file is read");
}

/// A held folder whose record can not be read refuses each other folder: nothing shows
/// that the two do not meet. Control: with the record, a folder beside it passes.
#[test]
fn a_held_folder_with_a_damaged_record_refuses_other_folders() {
    let _quiet = no_program_starts();
    let world = World::new();
    let (notes, beside) = (world.folder("notes"), world.folder("beside"));
    let _held = lock(&world, &notes, Starter::Window).unwrap();
    let record = only_subfolder(&world).join("record.json");
    let good = fs::read(&record).unwrap();
    fs::write(&record, "{").unwrap();
    let (relation, owner) = held(lock(&world, &beside, Starter::Window));
    assert_eq!(relation, Relation::Unknown);
    assert!(owner.is_some());
    fs::write(&record, good).unwrap();
    lock(&world, &beside, Starter::Window).unwrap();
}

/// A start waits for the one short lock of all starts, for a fixed time only.
#[cfg(unix)]
#[test]
fn a_start_waits_for_the_starts_lock_with_a_limit() {
    let _quiet = no_program_starts();
    use std::os::fd::AsRawFd as _;

    let world = World::new();
    let notes = world.folder("notes");
    let live = world.state().live(&notes).unwrap();
    let starts = fs::File::create(world.root().join("live").join("starts")).unwrap();
    // SAFETY: the descriptor is open for as long as `starts` lives.
    assert_eq!(unsafe { libc::flock(starts.as_raw_fd(), libc::LOCK_EX) }, 0);
    let began = Instant::now();
    let error = live.claim(Starter::Window).unwrap_err();
    let waited = began.elapsed();
    assert!(matches!(error, StateError::Busy), "{error:?}");
    assert!(
        (Duration::from_secs(4)..Duration::from_secs(30)).contains(&waited),
        "{waited:?}"
    );
    drop(starts);
    live.claim(Starter::Window).unwrap();
}

/// Two starts at the same time for folders that meet: exactly one passes.
#[test]
fn of_two_starts_at_one_time_exactly_one_passes() {
    let _quiet = no_program_starts();
    let world = World::new();
    let folders = [world.folder("p"), world.folder("p/q")];
    let state = world.state();
    let live = folders.map(|folder| state.live(&folder).unwrap());
    for round in 0..50 {
        let start = Barrier::new(2);
        let results: Vec<_> = std::thread::scope(|scope| {
            let threads = live.each_ref().map(|live| {
                scope.spawn(|| {
                    start.wait();
                    live.claim(Starter::Window)
                })
            });
            threads.map(|thread| thread.join().unwrap()).into()
        });
        let passed = results.iter().filter(|result| result.is_ok()).count();
        assert_eq!(passed, 1, "round {round}: {results:?}");
    }
}

const CHILD_BASE: &str = "MDS_TEST_CHILD_BASE";
const CHILD_FOLDER: &str = "MDS_TEST_CHILD_FOLDER";

/// The child of the kill test: it takes a lock and waits to be killed. Without the two
/// variables it does nothing.
#[test]
fn child_that_holds_a_lock() {
    let (Some(base), Some(folder)) = (std::env::var_os(CHILD_BASE), std::env::var_os(CHILD_FOLDER))
    else {
        return;
    };
    let base = PathBuf::from(base);
    let state = StateFolder::open(env(&base)).unwrap();
    let live = state.live(Path::new(&folder)).unwrap();
    let _lock = live.claim(Starter::Autostart).unwrap();
    fs::write(base.join("locked"), "").unwrap();
    // The hard limit of the child, if the parent does not kill it.
    std::thread::sleep(Duration::from_secs(60));
}

/// The system frees the lock of a program that is killed.
#[test]
fn the_system_frees_the_lock_of_a_killed_program() {
    let world = World::new();
    let notes = world.folder("notes");
    let mut child = start(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child_that_holds_a_lock"])
            .env(CHILD_BASE, world.base())
            .env(CHILD_FOLDER, &notes)
            .stdout(Stdio::null())
            .stderr(Stdio::null()),
    );
    // The first start of a new program can stall on macOS.
    let began = Instant::now();
    let ready = || world.base().join("locked").exists();
    while !ready() && began.elapsed() < Duration::from_secs(50) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let ready = ready();
    let while_alive = ready.then(|| lock(&world, &notes, Starter::Window));
    // `kill` is SIGKILL on unix.
    child.kill().unwrap();
    child.wait().unwrap();
    let _quiet = no_program_starts();
    let (relation, owner) = held(while_alive.expect("the child took the lock"));
    assert_eq!(relation, Relation::Same);
    let owner = owner.unwrap();
    assert_eq!((owner.starter, owner.pid), (Starter::Autostart, child.id()));
    lock(&world, &notes, Starter::Window).unwrap();
}

/// A child program does not keep the lock of its parent.
#[cfg(unix)]
#[test]
fn a_child_program_does_not_keep_the_lock() {
    let world = World::new();
    let notes = world.folder("notes");
    let held = lock(&world, &notes, Starter::Window).unwrap();
    let mut child = start(Command::new("sleep").arg("30"));
    let _quiet = no_program_starts();
    drop(held);
    let after = lock(&world, &notes, Starter::Window);
    child.kill().unwrap();
    child.wait().unwrap();
    after.unwrap();
}

/// A start reads at most 4,096 subfolders, and says so when there are more.
#[test]
fn too_many_subfolders_are_refused() {
    let _quiet = no_program_starts();
    let world = World::new();
    let notes = world.folder("notes");
    let live = world.state().live(&notes).unwrap();
    let made = world.root().join("live");
    for number in 1..4096 {
        fs::create_dir(made.join(format!("{number:064x}"))).unwrap();
    }
    drop(live.claim(Starter::Window).unwrap());
    fs::create_dir(made.join(format!("{:064x}", 4096))).unwrap();
    let error = live.claim(Starter::Window).unwrap_err();
    assert!(matches!(error, StateError::Full), "{error:?}");
}

/// The look before a start says what a start would say, and makes nothing on disk.
#[test]
fn a_look_for_a_held_folder_makes_nothing() {
    let _quiet = no_program_starts();
    let world = World::new();
    let (p, q) = (world.folder("p"), world.folder("p/q"));
    let (r, beside) = (world.folder("p/q/r"), world.folder("p/s"));
    let state = world.state();
    state.held_against(&q).unwrap();
    let held_q = lock(&world, &q, Starter::Window).unwrap();
    let before = world.subfolders();

    for (folder, expected) in [
        (&q, Relation::Same),
        (&r, Relation::Inside),
        (&p, Relation::Around),
    ] {
        let error = state.held_against(folder).unwrap_err();
        let StateError::Held { relation, owner } = error else {
            panic!("{}: {error:?}", folder.display());
        };
        assert_eq!(relation, expected, "{}", folder.display());
        assert_eq!(owner.unwrap().pid, std::process::id());
    }
    state.held_against(&beside).unwrap();
    assert_eq!(world.subfolders(), before, "a look made a subfolder");

    drop(held_q);
    for folder in [&p, &q, &r] {
        state.held_against(folder).unwrap();
    }
}

/// A request to stop names one run: its process and the second in which it took the
/// folder. It goes when that run ends, and a new run removes an old one.
#[test]
fn a_request_to_stop_names_one_run() {
    let _quiet = no_program_starts();
    let world = World::new();
    let notes = world.folder("notes");
    let live = world.state().live(&notes).unwrap();
    let held = live.claim(Starter::Window).unwrap();
    let owner = held.owner();
    assert_eq!(Some(owner), live.owner_now().unwrap());
    assert!(!live.stop_asked(&owner), "no request yet");

    let other_process = Owner {
        pid: owner.pid + 1,
        ..owner
    };
    let other_second = Owner {
        started: owner.started - 1,
        ..owner
    };
    for other in [other_process, other_second] {
        live.ask_to_stop(&other).unwrap();
        assert!(!live.stop_asked(&owner), "{other:?}");
        assert!(live.stop_asked(&other), "control: {other:?}");
    }
    live.ask_to_stop(&owner).unwrap();
    assert!(live.stop_asked(&owner));

    let file = only_subfolder(&world).join("stop.json");
    assert!(file.is_file());
    #[cfg(unix)]
    assert_eq!(mode(&file), 0o600);
    drop(held);
    assert!(!file.exists(), "the request stays after its run");

    live.ask_to_stop(&owner).unwrap();
    let again = live.claim(Starter::Window).unwrap();
    assert!(!file.exists(), "a new run keeps an old request");
    drop(again);
}

/// The folders that a start recorded, by path: one that is gone says so, and a damaged
/// record makes one entry and no error. The look makes nothing.
#[test]
fn the_known_folders_are_listed_by_path_with_the_damaged_ones_apart() {
    let world = World::new();
    let state = world.state();
    let none = state.known().unwrap();
    assert!(none.folders.is_empty() && none.damaged.is_empty() && !none.more);
    for name in ["zeta", "gone", "alpha"] {
        state.live(&world.folder(name)).unwrap();
    }
    let before = world.subfolders();
    state.live(&world.folder("broken")).unwrap();
    let damaged: Vec<PathBuf> = world
        .subfolders()
        .into_iter()
        .filter(|sub| !before.contains(sub))
        .collect();
    fs::write(damaged[0].join("record.json"), "x").unwrap();
    fs::remove_dir(world.temp.path().join("gone")).unwrap();
    let subfolders = world.subfolders();

    let known = state.known().unwrap();

    let top = world.temp.path().canonicalize().unwrap();
    let listed: Vec<(PathBuf, bool)> = known
        .folders
        .iter()
        .map(|known| (known.folder.path().to_owned(), known.gone))
        .collect();
    assert_eq!(
        listed,
        [
            (top.join("alpha"), false),
            (top.join("gone"), true),
            (top.join("zeta"), false),
        ]
    );
    assert_eq!(known.damaged.len(), 1);
    assert_eq!(known.damaged[0].file_name(), damaged[0].file_name());
    assert!(!known.more);
    assert!(known.folders[1].folder.owner_now().unwrap().is_none());
    assert_eq!(world.subfolders(), subfolders);
}

/// A record that names a path of another folder is not taken for it.
#[test]
fn a_record_with_the_path_of_another_folder_is_damaged() {
    let world = World::new();
    let state = world.state();
    state.live(&world.folder("notes")).unwrap();
    let record = only_subfolder(&world).join("record.json");
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    value["path"] = "/elsewhere".into();
    fs::write(&record, value.to_string()).unwrap();

    let known = state.known().unwrap();

    assert!(known.folders.is_empty(), "{}", known.folders.len());
    assert_eq!(known.damaged.len(), 1);
}

/// A reader of the kept edits makes no folder for them.
#[test]
fn a_look_for_kept_edits_makes_nothing() {
    let world = World::new();
    let live = world.state().live(&world.folder("notes")).unwrap();
    let sub = only_subfolder(&world);

    assert!(mds_runtime::publish::kept_edits(&live).unwrap().is_empty());

    assert!(!sub.join("edits").exists());
}
