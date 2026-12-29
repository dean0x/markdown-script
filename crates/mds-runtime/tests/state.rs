//! The state folder. Each test gives its own base folder in a temporary folder, so no
//! test reads or writes the real home folder.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use mds_runtime::state::{user_base, StateError, StateFolder};

/// An environment where each variable of a base names `base`.
fn env(base: &Path) -> impl FnMut(&str) -> Option<OsString> + '_ {
    move |name| {
        matches!(name, "HOME" | "XDG_STATE_HOME" | "LOCALAPPDATA")
            .then(|| base.as_os_str().to_owned())
    }
}

struct World {
    temp: tempfile::TempDir,
}

impl World {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("base")).unwrap();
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
        fs::create_dir_all(&path).unwrap();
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
