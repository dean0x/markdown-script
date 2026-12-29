//! One moment for every face: each page of one revision reads the same bytes, a reader
//! sees one revision, and an older revision never comes back.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mds::{compile_virtual_fs, CompileOptions, FileSystem};
use mds_runtime::page::State;
use mds_runtime::refresh::Clock;
use mds_runtime::snapshot::{Files, PageView, Published, Shown, Snapshot, Waited};

mod support;
use support::live::Hands;
use support::World;

/// A folder with two pages that read one data file.
fn two_pages(world: &World) -> PathBuf {
    let root = world.path("docs").canonicalize().unwrap();
    for name in ["a.mds", "b.mds"] {
        fs::write(root.join(name), "---\ndata:\n  d: ./d.json\n---\n{{d.n}}\n").unwrap();
    }
    fs::write(root.join("d.json"), r#"{"n": "one"}"#).unwrap();
    root
}

fn compile(files: &Files, entry: &std::path::Path) -> Result<String, String> {
    let page = files.page(entry).map_err(|error| error.to_string())?;
    let result = compile_virtual_fs(
        page,
        entry.to_str().unwrap(),
        None,
        CompileOptions::default(),
    )
    .map_err(|error| error.to_string())?;
    Ok(result.into_markdown().unwrap().trim().to_owned())
}

// ── The files of one revision ───────────────────────────────────────────────

#[test]
fn two_pages_of_one_revision_read_one_data_file() {
    let world = World::new();
    let root = two_pages(&world);
    let files = Files::new(&root, Hands::new());
    assert_eq!(compile(&files, &root.join("a.mds")).unwrap(), "one");

    fs::write(root.join("d.json"), r#"{"n": "two"}"#).unwrap();

    assert_eq!(compile(&files, &root.join("b.mds")).unwrap(), "one");
    let fresh = Files::new(&root, Hands::new());
    assert_eq!(compile(&fresh, &root.join("b.mds")).unwrap(), "two");
}

#[test]
fn a_change_makes_new_files_and_the_old_ones_stay() {
    let world = World::new();
    let root = two_pages(&world);
    let files = Files::new(&root, Hands::new());
    assert_eq!(compile(&files, &root.join("a.mds")).unwrap(), "one");
    fs::write(root.join("d.json"), r#"{"n": "two"}"#).unwrap();
    fs::write(root.join("a.mds"), "changed, and not told\n").unwrap();

    let next = files.without(&[root.join("d.json")]);

    assert_eq!(compile(&next, &root.join("a.mds")).unwrap(), "two");
    assert_eq!(compile(&files, &root.join("a.mds")).unwrap(), "one");
}

#[test]
fn a_folder_list_and_a_listed_file_are_read_one_time() {
    let world = World::new();
    let root = two_pages(&world);
    fs::create_dir(root.join("items")).unwrap();
    fs::write(root.join("items/x.md"), "first\n").unwrap();
    let entry = root.join("a.mds");
    let files = Files::new(&root, Hands::new());
    let listed = |files: &Files| {
        let page = files.page(&entry).unwrap();
        let key = page.resolve_entry(entry.to_str().unwrap()).unwrap();
        let folder = page
            .normalize_list_dir(&page.parent_dir(&key), "./items")
            .unwrap();
        let mut names: Vec<_> = page
            .list_dir(&folder, 100)
            .unwrap()
            .into_iter()
            .map(|child| child.name.into_string().unwrap())
            .collect();
        names.sort();
        let (_, text) = page.read_listed(&folder, "x.md").unwrap();
        (names, text)
    };
    let first = listed(&files);
    fs::write(root.join("items/y.md"), "new\n").unwrap();
    fs::write(root.join("items/x.md"), "second\n").unwrap();

    assert_eq!(listed(&files), first);
    let next = files.without(&[root.join("items/y.md"), root.join("items/x.md")]);
    assert_eq!(
        listed(&next),
        (
            vec!["x.md".to_owned(), "y.md".to_owned()],
            "second\n".to_owned()
        )
    );
}

#[test]
fn files_know_when_they_first_read_each_file() {
    let world = World::new();
    let root = two_pages(&world);
    let clock = Hands::new();
    let files = Files::new(&root, clock.clone());
    let first = clock.wall();
    compile(&files, &root.join("a.mds")).unwrap();
    clock.pass(60);
    compile(&files, &root.join("b.mds")).unwrap();

    let at = |name: &str| files.read_at(root.join(name).to_str().unwrap());
    assert_eq!(at("d.json"), Some(first));
    assert_eq!(at("b.mds"), Some(clock.wall()));
    assert_eq!(at("other.mds"), None);
}

#[test]
fn a_file_over_the_limit_of_the_kept_bytes_is_refused_before_it_is_read() {
    let world = World::new();
    let root = two_pages(&world);
    // Bytes that are no text: a read would refuse the file for that.
    fs::write(root.join("d.json"), [0xff_u8; 4096]).unwrap();
    let files = Files::with_limit(&root, Hands::new(), 1024);

    let refused = compile(&files, &root.join("a.mds")).unwrap_err();

    assert!(refused.contains("kept"), "{refused}");
}

// ── What a reader sees ──────────────────────────────────────────────────────

fn view(name: &str, text: &str, revision: u64) -> PageView {
    let state = State::NeedsYes;
    PageView {
        name: name.to_owned(),
        shown: Some(Shown {
            text: text.into(),
            version: text.to_owned(),
            end: None,
            state,
            revision,
        }),
        error: None,
    }
}

/// A page with a text that is good until a time.
fn good_until(text: &str, seconds: u64) -> PageView {
    let mut view = view("a", text, 1);
    if let Some(shown) = &mut view.shown {
        let end = std::time::UNIX_EPOCH + Duration::from_secs(seconds);
        shown.end = Some(end);
    }
    view
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(8)
}

fn shortly() -> Instant {
    Instant::now() + Duration::from_millis(100)
}

fn changed(waited: Waited) -> String {
    match waited {
        Waited::Changed(page) => page.shown.as_ref().unwrap().version.clone(),
        other => panic!("no change: {other:?}"),
    }
}

#[test]
fn a_waiter_gets_the_page_when_its_version_is_not_the_seen_one() {
    let published = Arc::new(Published::new());
    let waiter = {
        let published = Arc::clone(&published);
        std::thread::spawn(move || published.wait("a", None, soon()))
    };
    published.switch(Snapshot::new(1, None, [view("a", "v1", 1)]));
    assert_eq!(changed(waiter.join().unwrap()), "v1");

    let waiter = {
        let published = Arc::clone(&published);
        std::thread::spawn(move || published.wait("a", Some("v1"), soon()))
    };
    published.switch(Snapshot::new(2, None, [view("a", "v2", 2)]));
    assert_eq!(changed(waiter.join().unwrap()), "v2");
    assert_eq!(published.snapshot().revision(), 2);
}

#[test]
fn a_waiter_sleeps_while_the_version_stays() {
    let published = Published::new();
    published.switch(Snapshot::new(1, None, [good_until("v1", 100)]));
    published.switch(Snapshot::new(2, None, [good_until("v1", 200)]));

    assert!(matches!(
        published.wait("a", Some("v1"), shortly()),
        Waited::Same
    ));
}

#[test]
fn a_waiter_of_a_page_that_is_not_there_or_after_the_end_does_not_wait() {
    let published = Published::new();
    // Before the first list of pages, no page is known to be gone.
    assert!(matches!(published.wait("a", None, shortly()), Waited::Same));
    published.switch(Snapshot::new(1, None, [view("a", "v1", 1)]));
    assert!(matches!(published.wait("b", None, soon()), Waited::Gone));

    published.end();

    assert!(matches!(
        published.wait("a", Some("v1"), soon()),
        Waited::Ended
    ));
}

#[test]
fn a_page_view_shows_no_text_in_debug() {
    let mut page = view("a", "hidden words", 1);
    if let Some(shown) = &mut page.shown {
        shown.version = "a digest".to_owned();
    }
    let snapshot = Snapshot::new(1, None, [page]);
    let shown = format!("{snapshot:?} {:?}", snapshot.page("a"));

    assert!(!shown.contains("hidden words"), "{shown}");
}
