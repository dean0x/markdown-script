//! The write of a live page: the order of a publish, the record of each page, the stops
//! in the middle and the faults of a disk.

use std::fs;
use std::path::{Path, PathBuf};

use mds_runtime::write::{write_live_page, DirIdentity, LiveNotWritten, LiveSteps, WriteTarget};

// ── The write of one live page ──────────────────────────────────────────────

type Act<'a> = Box<dyn FnMut() -> Result<(), String> + 'a>;

/// The steps of a test: what it answers, and what it does between two steps.
struct Steps<'a> {
    accept: bool,
    seen: Vec<Vec<u8>>,
    beside: Act<'a>,
    looked: Act<'a>,
}

impl<'a> Steps<'a> {
    fn accepting(accept: bool) -> Self {
        Self {
            accept,
            seen: Vec::new(),
            beside: Box::new(|| Ok(())),
            looked: Box::new(|| Ok(())),
        }
    }
}

impl LiveSteps for Steps<'_> {
    fn beside(&mut self) -> Result<(), String> {
        (self.beside)()
    }

    fn accepts(&mut self, present: &[u8]) -> bool {
        self.seen.push(present.to_vec());
        self.accept
    }

    fn looked(&mut self) -> Result<(), String> {
        (self.looked)()
    }
}

/// A live folder as it was checked.
struct Root {
    _temp: tempfile::TempDir,
    path: PathBuf,
    identity: DirIdentity,
}

impl Root {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = fs::canonicalize(temp.path()).unwrap().join("notes");
        fs::create_dir(&path).unwrap();
        let identity = DirIdentity::of(&path).unwrap();
        Self {
            _temp: temp,
            path,
            identity,
        }
    }

    fn target(&self, rel: &str) -> WriteTarget {
        WriteTarget::below(&self.path, Path::new(""), Path::new(rel)).below_checked_anchor(
            &self.path,
            0,
            self.identity,
        )
    }

    fn write(&self, rel: &str, text: &str, steps: &mut Steps<'_>) -> Result<(), LiveNotWritten> {
        write_live_page(&self.target(rel), text.as_bytes(), 1024, steps)
    }

    fn file(&self, rel: &str) -> String {
        fs::read_to_string(self.path.join(rel)).unwrap()
    }

    fn names(&self, rel: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.path.join(rel))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[test]
fn a_live_page_is_new_or_replaced_and_leaves_no_temporary_file() {
    let root = Root::new();
    let mut steps = Steps::accepting(false);
    root.write("deploy/node.md", "one", &mut steps).unwrap();
    assert!(steps.seen.is_empty(), "there was no file to look at");
    let mut steps = Steps::accepting(true);
    root.write("deploy/node.md", "two", &mut steps).unwrap();
    assert_eq!(steps.seen, [b"one".to_vec()]);
    assert_eq!(root.file("deploy/node.md"), "two");
    assert_eq!(root.names("deploy"), ["node.md"]);
}

#[cfg(unix)]
#[test]
fn a_live_page_has_mode_0400_also_over_a_file_with_another_mode() {
    use std::os::unix::fs::PermissionsExt;

    let root = Root::new();
    root.write("node.md", "one", &mut Steps::accepting(true))
        .unwrap();
    let path = root.path.join("node.md");
    assert_eq!(mode(&path), 0o400);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    root.write("node.md", "two", &mut Steps::accepting(true))
        .unwrap();
    assert_eq!(mode(&path), 0o400);
}

#[test]
fn a_file_that_is_not_accepted_or_too_large_keeps_its_bytes() {
    let root = Root::new();
    fs::write(root.path.join("node.md"), "mine").unwrap();
    let mut steps = Steps::accepting(false);
    let refused = root.write("node.md", "page", &mut steps).unwrap_err();
    assert!(matches!(refused, LiveNotWritten::Refused), "{refused:?}");
    let large = "a".repeat(1025);
    fs::write(root.path.join("node.md"), &large).unwrap();
    let mut steps = Steps::accepting(true);
    let refused = root.write("node.md", "page", &mut steps).unwrap_err();
    assert!(matches!(refused, LiveNotWritten::TooLarge), "{refused:?}");
    assert!(steps.seen.is_empty());
    assert_eq!(root.file("node.md"), large);
    assert_eq!(root.names(""), ["node.md"]);
}

#[test]
fn a_step_that_says_no_leaves_the_file_as_it_is() {
    let root = Root::new();
    fs::write(root.path.join("node.md"), "old").unwrap();
    for at_look in [false, true] {
        let mut steps = Steps::accepting(true);
        let no: Act<'_> = Box::new(|| Err("the step".to_owned()));
        if at_look {
            steps.looked = no;
        } else {
            steps.beside = no;
        }
        let refused = root.write("node.md", "new", &mut steps).unwrap_err();
        assert!(
            matches!(&refused, LiveNotWritten::Stopped(why) if why == "the step"),
            "{refused:?}"
        );
        assert_eq!(root.file("node.md"), "old");
        assert_eq!(root.names(""), ["node.md"]);
    }
}

#[test]
fn a_file_that_changes_between_the_look_and_the_rename_stays() {
    let root = Root::new();
    let path = root.path.join("node.md");
    fs::write(&path, "old").unwrap();
    let mut steps = Steps::accepting(true);
    steps.looked = Box::new(|| {
        fs::write(&path, "edited in between").unwrap();
        Ok(())
    });
    let refused = root.write("node.md", "new", &mut steps).unwrap_err();
    assert!(matches!(refused, LiveNotWritten::Changed), "{refused:?}");
    assert_eq!(root.file("node.md"), "edited in between");
}

#[test]
fn a_file_that_comes_after_the_look_at_a_new_name_stays() {
    let root = Root::new();
    let path = root.path.join("node.md");
    let mut steps = Steps::accepting(true);
    steps.looked = Box::new(|| {
        fs::write(&path, "theirs").unwrap();
        Ok(())
    });
    let refused = root.write("node.md", "new", &mut steps).unwrap_err();
    assert!(matches!(refused, LiveNotWritten::Changed), "{refused:?}");
    assert_eq!(root.file("node.md"), "theirs");
    assert_eq!(root.names(""), ["node.md"]);
}

#[cfg(unix)]
#[test]
fn a_link_a_folder_and_a_page_folder_that_is_a_link_are_never_written_through() {
    use std::os::unix::fs::symlink;

    let root = Root::new();
    let outside = root.path.parent().unwrap().join("private.md");
    fs::write(&outside, "private").unwrap();
    symlink(&outside, root.path.join("node.md")).unwrap();
    let mut steps = Steps::accepting(true);
    let refused = root.write("node.md", "page", &mut steps).unwrap_err();
    assert!(matches!(refused, LiveNotWritten::Link), "{refused:?}");
    assert!(steps.seen.is_empty(), "the file of a link is not read");

    fs::create_dir(root.path.join("dir.md")).unwrap();
    let refused = root
        .write("dir.md", "page", &mut Steps::accepting(true))
        .unwrap_err();
    assert!(matches!(refused, LiveNotWritten::NotAFile), "{refused:?}");

    let elsewhere = root.path.parent().unwrap().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    symlink(&elsewhere, root.path.join("deploy")).unwrap();
    let refused = root
        .write("deploy/node.md", "page", &mut Steps::accepting(true))
        .unwrap_err();
    assert!(matches!(refused, LiveNotWritten::Link), "{refused:?}");
    assert_eq!(fs::read_to_string(&outside).unwrap(), "private");
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[test]
fn a_live_folder_replaced_by_another_one_takes_no_write() {
    let root = Root::new();
    fs::rename(&root.path, root.path.with_extension("old")).unwrap();
    fs::create_dir(&root.path).unwrap();
    let refused = root
        .write("node.md", "page", &mut Steps::accepting(true))
        .unwrap_err();
    assert!(
        matches!(refused, LiveNotWritten::FolderMoved),
        "{refused:?}"
    );
    assert_eq!(root.names(""), [""; 0]);
}
