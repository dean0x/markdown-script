//! The write of a live page: the order of a publish, the record of each page, the stops
//! in the middle and the faults of a disk.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

/// Give the folder a creation time of its own. Windows can give a new folder the creation
/// time of the one that had its name some seconds before, and it tells two folders apart
/// by this time alone.
#[cfg(windows)]
fn created_at_another_time(folder: &Path) {
    use std::os::windows::fs::{FileTimesExt as _, OpenOptionsExt as _};
    use std::time::{Duration, UNIX_EPOCH};

    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    // Without this flag Windows opens no folder.
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let another = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)
        .unwrap()
        .set_times(fs::FileTimes::new().set_created(another))
        .unwrap();
}

#[test]
fn a_live_folder_replaced_by_another_one_takes_no_write() {
    let root = Root::new();
    fs::rename(&root.path, root.path.with_extension("old")).unwrap();
    fs::create_dir(&root.path).unwrap();
    #[cfg(windows)]
    created_at_another_time(&root.path);
    let refused = root
        .write("node.md", "page", &mut Steps::accepting(true))
        .unwrap_err();
    assert!(
        matches!(refused, LiveNotWritten::FolderMoved),
        "{refused:?}"
    );
    assert_eq!(root.names(""), [""; 0]);
}

// ── The record and the order of a publish ───────────────────────────────────

mod support;
use std::time::{Duration, Instant};
use support::pages::{node, put, why, Pages};

use mds_runtime::publisher::Publisher;
use mds_runtime::snapshot::Waited;
use support::site::{pass, settle, shown, Site};
use support::Server;

use mds_runtime::publish::{text_hash, Fault, Point};
use mds_runtime::publisher::PageWriter as _;

const POINTS: [Point; 5] = [
    Point::Beside,
    Point::Intent,
    Point::Looked,
    Point::Renamed,
    Point::Recorded,
];

fn hash(text: &str) -> String {
    text_hash(text.as_bytes())
}

#[test]
fn each_page_has_one_private_record_with_its_template_and_hash() {
    let pages = Pages::new();
    put(&pages.writer(), "node", &node("0"));
    let records = pages.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["page"], "node");
    assert_eq!(records[0]["template"], "_templates/node.mds");
    assert_eq!(records[0]["text"], hash(&node("0")));
    assert!(records[0]["intent"].is_null() && records[0]["list"].is_null());
    #[cfg(unix)]
    assert_eq!(mode(&pages.state_files("pages")[0]), 0o600);
}

#[test]
fn after_a_stop_at_each_point_the_next_start_repairs() {
    for point in POINTS {
        for had_a_page in [false, true] {
            let pages = Pages::new();
            if had_a_page {
                put(&pages.writer(), "node", &node("0"));
            }
            pages.faults.plant(point, "node", Fault::Stop);
            assert!(
                pages.writer().write("node", &node("1")).is_err(),
                "{point:?}"
            );
            assert_eq!(pages.faults.left(), 0, "{point:?}: the stop happened");

            let writer = pages.writer();
            put(&writer, "node", &node("2"));
            assert_eq!(pages.file("node.md"), node("2"), "{point:?} {had_a_page}");
            assert!(
                pages.kept().is_empty(),
                "{point:?} {had_a_page}: our text is ours"
            );
            assert_eq!(pages.records()[0]["text"], hash(&node("2")));
        }
    }
}

#[test]
fn a_start_after_a_stop_sets_the_record_right() {
    for (point, on_disk) in [(Point::Renamed, "1"), (Point::Recorded, "1")] {
        let pages = Pages::new();
        put(&pages.writer(), "node", &node("0"));
        pages.faults.plant(point, "node", Fault::Stop);
        assert!(pages.writer().write("node", &node("1")).is_err());
        let _writer = pages.writer();
        assert_eq!(pages.file("node.md"), node(on_disk));
        assert_eq!(
            pages.records()[0]["text"],
            hash(&node(on_disk)),
            "{point:?}"
        );
        assert!(pages.records()[0]["intent"].is_null(), "{point:?}");
    }
}

#[test]
fn two_stops_in_a_row_do_not_lose_track_of_the_file() {
    let pages = Pages::new();
    put(&pages.writer(), "node", &node("0"));
    let writer = pages.writer();
    pages.faults.plant(Point::Renamed, "node", Fault::Stop);
    assert!(writer.write("node", &node("1")).is_err());
    // The same run writes again, and stops before the rename.
    pages.faults.plant(Point::Intent, "node", Fault::Stop);
    assert!(writer.write("node", &node("2")).is_err());
    put(&pages.writer(), "node", &node("3"));
    assert_eq!(pages.file("node.md"), node("3"));
    assert!(
        pages.kept().is_empty(),
        "no text of ours is taken for an edit"
    );
}

#[test]
fn after_a_stop_a_file_with_a_third_hash_is_kept() {
    for point in [Point::Renamed, Point::Recorded] {
        let pages = Pages::new();
        put(&pages.writer(), "node", &node("0"));
        pages.faults.plant(point, "node", Fault::Stop);
        assert!(pages.writer().write("node", &node("1")).is_err());
        // A change of the page is kept, and then the page is made again.
        pages.edit("node.md", &node("third"));
        put(&pages.writer(), "node", &node("2"));
        assert_eq!(pages.kept(), [node("third")], "{point:?}");

        // Each other file stays.
        pages.faults.plant(point, "node", Fault::Stop);
        assert!(pages.writer().write("node", &node("3")).is_err());
        pages.edit("node.md", "mine\n");
        assert!(pages.writer().write("node", &node("4")).is_err());
        assert_eq!(pages.file("node.md"), "mine\n", "{point:?}");
    }
}

#[test]
fn a_failed_rename_is_no_success_and_a_later_try_completes_both_pages() {
    let full = Fault::Io(std::io::ErrorKind::StorageFull);
    // The rename of the page, and then the rename of the record after it.
    for point in [Point::Looked, Point::Renamed] {
        let pages = Pages::new();
        let writer = pages.writer();
        put(&writer, "one", &node("0"));
        put(&writer, "two", &node("0"));
        pages.faults.plant(point, "two", full);
        put(&writer, "one", &node("1"));
        let why = why(writer.write("two", &node("1")));
        assert!(why.starts_with("two: "), "{why}");
        assert_eq!(pages.file("one.md"), node("1"));
        put(&writer, "two", &node("1"));
        assert_eq!(pages.file("two.md"), node("1"), "{point:?}");
        assert!(pages
            .records()
            .iter()
            .all(|r| r["text"] == hash(&node("1"))));
        assert!(pages.kept().is_empty());
    }
}

#[test]
fn a_write_that_fails_for_a_new_page_leaves_no_record() {
    let pages = Pages::new();
    let writer = pages.writer();
    pages.faults.plant(
        Point::Looked,
        "node",
        Fault::Io(std::io::ErrorKind::StorageFull),
    );
    assert!(writer.write("node", &node("0")).is_err());
    assert!(pages.records().is_empty());
    // So an empty file that a person makes then is theirs.
    pages.edit("node.md", "");
    assert!(writer.write("node", &node("0")).is_err());
    assert!(pages.writer().write("node", &node("0")).is_err());
    assert_eq!(pages.file("node.md"), "");
}

#[test]
fn a_full_disk_leaves_the_old_page_and_the_old_end_time_and_status_says_it() {
    let pages = Pages::new();
    let site = Site::of(&pages);
    let server = Server::start();
    let data = format!("data:\n  v: {{url: '{}', cache: 1m}}", server.url("/v"));
    site.template(
        "node",
        &format!("---\n{data}\n---\nValue: {{{{v.id}}}}\n@if v.id == \"1\":\nopen\n@end\n"),
    );
    site.allow(&["node"]);
    let writer = Arc::new(pages.writer());
    let publisher = site.start_writing(writer.clone(), &["node"]);
    let first = shown(&publisher, "node", "Value: 1");
    let end = first.end.expect("the page has an end time");
    let old = pages.file("node.md");

    let full = Fault::Io(std::io::ErrorKind::StorageFull);
    pages.faults.plant(Point::Beside, "node", full);
    pass(&site, &publisher, 120);
    assert_eq!(pages.faults.left(), 0, "a write was tried");
    assert_eq!(pages.file("node.md"), old);
    let view = publisher
        .published()
        .snapshot()
        .page("node")
        .unwrap()
        .clone();
    assert_eq!(view.shown.as_ref().unwrap().end, Some(end));
    assert_eq!(&*view.shown.as_ref().unwrap().text, old.as_str());
    let error = view.error.clone().expect("status has the fault");
    assert!(
        error.starts_with("the page was not written: node: "),
        "{error}"
    );
    assert_eq!(writer.report().unwrap().refused[0].0, "node");

    pass(&site, &publisher, 10);
    assert_ne!(pages.file("node.md"), old, "the next try writes it");
}

// ── A page that the writer takes later ──────────────────────────────────────

/// A site with the page `a` of a plain template, and its publisher.
fn plain(pages: &Pages) -> Site {
    let site = Site::of(pages);
    site.template("a", "one\n");
    site
}

/// The template `a` says `body` now.
fn change(site: &Site, publisher: &Publisher, body: &str) {
    site.template("a", &format!("{body}\n"));
    publisher.files_changed(vec![site.path("_templates/a.mds")]);
    settle(publisher);
}

#[test]
fn a_later_page_shows_nothing_and_no_error_until_it_is_let_in() {
    let pages = Pages::new();
    let site = plain(&pages);
    site.writer.later("a");
    let publisher = site.start(&["a"]);
    settle(&publisher);
    let view = publisher.published().snapshot();
    let page = view.pages().find(|page| page.name == "a").unwrap();
    assert!(
        page.shown.is_none() && page.error.is_none(),
        "{:?}",
        page.error
    );
    site.writer.let_in(&["a"]);
    assert!(shown(&publisher, "a", "one").text.contains("one"));
    assert_eq!(site.writer.calls("a").len(), 2);
}

#[test]
fn a_later_page_keeps_the_text_that_its_file_has_until_it_is_let_in() {
    let pages = Pages::new();
    let site = plain(&pages);
    let publisher = site.start(&["a"]);
    let first = shown(&publisher, "a", "one");
    site.writer.later("a");
    change(&site, &publisher, "two");
    let now = shown(&publisher, "a", "one");
    assert_eq!(now.version, first.version);
    assert!(site.writer.calls("a").last().unwrap().contains("two"));
    site.writer.let_in(&["a"]);
    assert_ne!(shown(&publisher, "a", "two").version, first.version);
}

#[test]
fn a_later_page_is_tried_again_by_the_clock_with_no_growing_wait() {
    let pages = Pages::new();
    let site = plain(&pages);
    site.writer.later("a");
    let publisher = site.start(&["a"]);
    settle(&publisher);
    // With no word of the writer, each half minute brings one try.
    for calls in 2..5 {
        pass(&site, &publisher, 30);
        assert_eq!(site.writer.calls("a").len(), calls);
    }
    // The next failure waits as the first one does: five seconds.
    site.writer.refuse("a");
    site.writer.let_in(&["a"]);
    settle(&publisher);
    assert_eq!(site.writer.calls("a").len(), 5);
    pass(&site, &publisher, 4);
    assert_eq!(site.writer.calls("a").len(), 5);
    pass(&site, &publisher, 1);
    assert_eq!(site.writer.calls("a").len(), 6);
}

#[test]
fn a_page_is_written_again_with_the_same_version_and_wakes_no_waiter() {
    let pages = Pages::new();
    let site = plain(&pages);
    let publisher = site.start(&["a"]);
    let first = shown(&publisher, "a", "one");
    publisher.write_again(vec!["a".to_owned(), "no such page".to_owned()]);
    settle(&publisher);
    assert_eq!(shown(&publisher, "a", "one").revision, first.revision);
    let calls = site.writer.calls("a");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);
    let soon = Instant::now() + Duration::from_millis(100);
    let waited = publisher.published().wait("a", Some(&first.version), soon);
    assert!(matches!(waited, Waited::Same), "{waited:?}");
}

#[test]
fn a_stop_waits_one_time_for_the_later_pages() {
    for admitted in [true, false] {
        let pages = Pages::new();
        let site = plain(&pages);
        site.template("new", "new\n");
        site.writer.later("new");
        let publisher = site.start(&["a", "new"]);
        shown(&publisher, "a", "one");
        site.writer.later("a");
        if admitted {
            site.writer.let_in_at_stop(&["a"]);
        }
        let failed = publisher.stop();
        // A page that was never admitted has no file, and it is no failure.
        assert_eq!(site.writer.file("new"), None);
        assert_eq!(site.writer.waited(), [vec!["a".to_owned()]]);
        let text = site.writer.file("a").unwrap();
        assert_eq!(text.contains("stopped"), admitted, "{text}");
        assert_eq!(failed.is_empty(), admitted, "{failed:?}");
        assert_eq!(publisher.told_a_page(), admitted);
    }
}

#[test]
fn a_stop_of_a_paused_folder_waits_for_no_page() {
    let pages = Pages::new();
    let site = plain(&pages);
    let publisher = site.start(&["a"]);
    shown(&publisher, "a", "one");
    site.writer.later("a");
    change(&site, &publisher, "two");

    publisher.pause(true);

    assert_eq!(publisher.stop(), ["a"]);
    assert!(
        site.writer.waited().is_empty(),
        "{:?}",
        site.writer.waited()
    );
    assert!(!publisher.told_a_page());
}

#[test]
fn a_list_page_and_its_answer_pages_appear_when_they_are_let_in() {
    let pages = Pages::new();
    let site = Site::of(&pages);
    site.template(
        "d",
        "---\nask:\n  service: [billing, search]\n---\n# {{ask.service}}\n",
    );
    let names = ["d", "d/service-billing", "d/service-search"];
    for name in names {
        site.writer.later(name);
    }
    let publisher = site.start(&["d"]);
    settle(&publisher);
    for name in names {
        assert_eq!(site.writer.file(name), None, "{name}");
    }
    site.writer.let_in(&names);
    let list = shown(&publisher, "d", "service-search.md");
    assert!(list.text.contains("service-billing.md"), "{}", list.text);
    for name in &names[1..] {
        assert!(site.writer.file(name).is_some(), "{name}");
    }
}

// ── The kept text ───────────────────────────────────────────────────────────

/// A kept text has no sync, so a crash can leave it cut, empty or with zeros where its
/// bytes were. Such a file is no kept text, and never a part of one.
#[test]
fn a_cut_or_zeroed_kept_text_is_no_text() {
    let pages = Pages::new();
    let writer = pages.writer();
    put(&writer, "node", &node("0"));
    let from = std::time::UNIX_EPOCH + Duration::from_secs(1_900_000_000);
    let text = "first line\nlast \u{e9} line\n";
    writer.set_last_text("node", Some((text, from)));
    let files = pages.state_files("texts");
    let [file] = files.as_slice() else {
        panic!("one kept text, not {files:?}");
    };
    let whole = fs::read(file).unwrap();
    let read = |bytes: &[u8]| {
        fs::write(file, bytes).unwrap();
        writer.last_text("node")
    };
    assert_eq!(read(&whole), Some((text.to_owned(), from)), "control");
    for length in 0..whole.len() {
        assert_eq!(read(&whole[..length]), None, "cut at {length}");
    }
    for at in 0..whole.len() {
        let mut zeroed = whole.clone();
        zeroed[at] = 0;
        assert_eq!(read(&zeroed), None, "a zero at {at}");
    }
    assert_eq!(read(&vec![0; whole.len()]), None, "only zeros");
}
