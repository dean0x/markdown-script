//! The files of a live folder: whose file it is, the kept edits, the removal of pages and
//! what differs on disk.

use std::fs;

use mds_runtime::publish::{
    kept_edits, ownership, text_hash, Fault, Hashes, OnDisk, Ownership, Point, MAX_KEPT,
    MAX_KEPT_BYTES,
};
use mds_runtime::publisher::PageWriter as _;

mod support;
use support::pages::{node, put, spec, text, why, Pages};

// ── Whose file it is ────────────────────────────────────────────────────────

#[test]
fn whose_file_it_is_follows_the_hash_the_last_line_and_this_run() {
    use Ownership::{Edit, Ours, Person};

    let record = Hashes {
        text: Some(text_hash(node("last").as_bytes())),
        intent: Some(text_hash(node("next").as_bytes())),
    };
    let none = Hashes::default();
    let page = node("changed by hand");
    let crlf = page.replace('\n', "\r\n");
    let spaced = format!("{page}\n\n");
    let cases: [(&str, String, Option<&Hashes>, bool, Ownership); 17] = [
        ("the last text", node("last"), Some(&record), false, Ours),
        ("the intent", node("next"), Some(&record), false, Ours),
        (
            "an empty file with a record",
            String::new(),
            Some(&record),
            false,
            Ours,
        ),
        (
            "an empty file, a record with no hash",
            String::new(),
            Some(&none),
            false,
            Ours,
        ),
        (
            "an empty file with no record",
            String::new(),
            None,
            false,
            Person,
        ),
        (
            "an empty file that this run made",
            String::new(),
            None,
            true,
            Edit,
        ),
        ("a changed page", page.clone(), Some(&record), false, Edit),
        ("with CRLF", crlf, Some(&record), false, Edit),
        (
            "with empty lines at the end",
            spaced,
            Some(&record),
            false,
            Edit,
        ),
        (
            "a changed page, no record",
            page.clone(),
            None,
            false,
            Person,
        ),
        ("a changed page of this run", page.clone(), None, true, Edit),
        (
            "no last line",
            "mine\n".to_owned(),
            Some(&record),
            false,
            Person,
        ),
        (
            "no last line, this run",
            "mine\n".to_owned(),
            Some(&record),
            true,
            Edit,
        ),
        (
            "text after the last line",
            format!("{page}mine\n"),
            Some(&record),
            false,
            Person,
        ),
        (
            "half of the last line",
            "<!-- live page, made by mds start from x\n".to_owned(),
            Some(&record),
            false,
            Person,
        ),
        (
            "an other comment",
            "<!-- notes -->\n".to_owned(),
            Some(&record),
            false,
            Person,
        ),
        (
            "the last text, no record",
            node("last"),
            None,
            false,
            Person,
        ),
    ];
    for (name, present, record, wrote, expected) in cases {
        assert_eq!(
            ownership(present.as_bytes(), record, wrote),
            expected,
            "{name}"
        );
    }
}

// ── Kept edits ──────────────────────────────────────────────────────────────

#[test]
fn an_edited_page_is_kept_and_made_again_and_the_eleventh_edit_drops_the_oldest() {
    let pages = Pages::new();
    let writer = pages.writer();
    put(&writer, "node", &node("0"));
    for round in 1..=MAX_KEPT + 1 {
        pages.edit("node.md", &node(&format!("edit {round}")));
        put(&writer, "node", &node(&round.to_string()));
        assert_eq!(pages.file("node.md"), node(&round.to_string()));
    }
    let expected: Vec<String> = (2..=MAX_KEPT + 1)
        .map(|round| node(&format!("edit {round}")))
        .collect();
    assert_eq!(pages.kept(), expected);
    let report = writer.report().unwrap();
    assert_eq!(report.kept.len(), MAX_KEPT);
    assert!(report.refused.is_empty());
    for kept in &report.kept {
        assert_eq!(kept.page, "node");
        assert_eq!(fs::metadata(&kept.file).unwrap().len(), kept.bytes);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&kept.file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
    // Also a program that only reads the state folder sees them.
    assert_eq!(kept_edits(&pages.folder).unwrap().len(), MAX_KEPT);
}

#[test]
fn the_same_edit_is_not_kept_two_times() {
    let pages = Pages::new();
    let writer = pages.writer();
    put(&writer, "node", &node("0"));
    for round in ["1", "2", "3"] {
        pages.edit("node.md", &node("the same"));
        put(&writer, "node", &node(round));
    }
    assert_eq!(pages.kept(), [node("the same")]);
}

#[test]
fn an_edit_that_is_too_large_to_keep_is_not_written_over() {
    let pages = Pages::new();
    let writer = pages.writer();
    put(&writer, "node", &node("0"));
    let large = node(&"a".repeat(usize::try_from(MAX_KEPT_BYTES).unwrap()));
    pages.edit("node.md", &large);
    let why = why(writer.write("node", &node("1")));
    assert!(why.starts_with("node: "), "{why}");
    assert!(why.contains("larger than 10 MiB"), "{why}");
    assert!(pages.file("node.md") == large, "the edit stays");
    assert!(pages.kept().is_empty());
}

#[test]
fn a_full_disk_at_the_kept_edit_leaves_the_edited_page() {
    let pages = Pages::new();
    let writer = pages.writer();
    put(&writer, "node", &node("0"));
    pages.edit("node.md", &node("mine"));
    pages.faults.plant(
        Point::Keep,
        "node",
        Fault::Io(std::io::ErrorKind::StorageFull),
    );
    let why = why(writer.write("node", &node("1")));
    assert!(why.contains("the edited text is not kept"), "{why}");
    assert!(!why.contains("mine"), "{why}");
    assert_eq!(pages.file("node.md"), node("mine"));
    assert_eq!(writer.report().unwrap().refused.len(), 1);
    put(&writer, "node", &node("1"));
    assert_eq!(pages.kept(), [node("mine")]);
    assert!(writer.report().unwrap().refused.is_empty());
}

#[cfg(unix)]
#[test]
fn a_place_for_kept_edits_that_can_not_be_written_leaves_the_edited_page() {
    use std::os::unix::fs::PermissionsExt;

    let pages = Pages::new();
    let writer = pages.writer();
    put(&writer, "node", &node("0"));
    pages.edit("node.md", &node("first"));
    put(&writer, "node", &node("1"));
    let edits = pages.state_files("edits")[0].parent().unwrap().to_owned();
    fs::set_permissions(&edits, fs::Permissions::from_mode(0o500)).unwrap();
    pages.edit("node.md", &node("mine"));
    let result = writer.write("node", &node("2"));
    fs::set_permissions(&edits, fs::Permissions::from_mode(0o700)).unwrap();
    let why = why(result);
    assert!(
        why.starts_with("node: the edited text is not kept: "),
        "{why}"
    );
    assert_eq!(pages.file("node.md"), node("mine"));
    let report = writer.report().unwrap();
    assert_eq!(report.refused.len(), 1);
    assert_eq!(report.refused[0].0, "node");
}

// ── Files that are not ours ─────────────────────────────────────────────────

#[cfg(unix)]
#[test]
fn a_page_that_became_a_link_to_a_private_file_is_not_read_and_not_replaced() {
    let pages = Pages::new();
    let writer = pages.writer();
    put(&writer, "node", &node("0"));
    let private = pages.world.path("private").join("secret.md");
    fs::write(&private, node("private")).unwrap();
    fs::remove_file(pages.path("node.md")).unwrap();
    std::os::unix::fs::symlink(&private, pages.path("node.md")).unwrap();

    let why = why(writer.write("node", &node("1")));
    assert!(why.contains("a link is at the name"), "{why}");
    assert_eq!(fs::read_to_string(&private).unwrap(), node("private"));
    assert!(pages
        .path("node.md")
        .symlink_metadata()
        .unwrap()
        .is_symlink());
    assert!(pages.kept().is_empty(), "the file of the link is not read");
    assert_eq!(writer.report().unwrap().refused[0].0, "node");
}

#[test]
fn a_file_of_a_person_stays_also_after_a_restart() {
    let pages = Pages::new();
    pages.edit("node.md", "my notes\n");
    let writer = pages.writer();
    let why = why(writer.write("node", &node("0")));
    assert!(why.contains("a file that mds did not write"), "{why}");
    assert_eq!(pages.file("node.md"), "my notes\n");
    assert!(pages.records().is_empty(), "no record is made for it");
    assert!(!writer.holds("node"));
    let again = pages.writer();
    assert!(again.write("node", &node("0")).is_err());
    assert_eq!(pages.file("node.md"), "my notes\n");

    // Also a file with the last line of a page, when no record says it is ours.
    pages.edit("node.md", &node("a copy that I made"));
    assert!(again.write("node", &node("0")).is_err());
    assert_eq!(pages.file("node.md"), node("a copy that I made"));
}

#[test]
fn a_hand_written_file_at_the_name_of_a_page_stays_after_a_restart() {
    let pages = Pages::new();
    put(&pages.writer(), "node", &node("0"));
    pages.edit("node.md", "my own page\n");
    let writer = pages.writer();
    assert!(writer.write("node", &node("1")).is_err());
    assert_eq!(pages.file("node.md"), "my own page\n");
    assert!(pages.kept().is_empty());
}

#[test]
fn an_empty_file_with_a_record_is_written_again() {
    let pages = Pages::new();
    put(&pages.writer(), "node", &node("0"));
    pages.edit("node.md", "");
    put(&pages.writer(), "node", &node("1"));
    assert_eq!(pages.file("node.md"), node("1"));
}

#[test]
fn a_record_that_can_not_be_read_loses_no_text() {
    let pages = Pages::new();
    put(&pages.writer(), "node", &node("0"));
    for damaged in ["not a record", "{\"version\":1}", ""] {
        let record = pages.state_files("pages").remove(0);
        fs::write(&record, damaged).unwrap();
        // The run that reads it does not know the page any more.
        let writer = pages.writer();
        assert!(!writer.holds("node"), "{damaged:?}");
        assert!(writer.write("node", &node("1")).is_err(), "{damaged:?}");
        assert_eq!(pages.file("node.md"), node("0"));
        // A removed file makes the name free, and the page has a record again.
        fs::remove_file(pages.path("node.md")).unwrap();
        put(&writer, "node", &node("0"));
    }
}

#[test]
fn a_name_that_is_not_a_file_below_the_folder_is_refused() {
    let pages = Pages::new();
    let writer = pages.writer();
    for name in [
        "",
        "../node",
        "a/../node",
        "/node",
        "a//node",
        ".git/node",
        "a\\node",
        "a\nb",
    ] {
        let why = why(writer.write(name, &node("0")));
        assert!(why.contains("not a file name"), "{name:?}: {why}");
    }
    assert_eq!(fs::read_dir(pages.folder.path()).unwrap().count(), 0);
}

// ── Removal ─────────────────────────────────────────────────────────────────

#[test]
fn a_removal_takes_our_file_and_keeps_an_edit_first() {
    let pages = Pages::new();
    let writer = pages.writer();
    put(&writer, "node", &node("0"));
    writer.remove("node").unwrap();
    assert!(!pages.path("node.md").exists());
    assert!(pages.records().is_empty());
    assert!(pages.kept().is_empty());

    put(&writer, "node", &node("0"));
    pages.edit("node.md", &node("mine"));
    writer.remove("node").unwrap();
    assert!(!pages.path("node.md").exists());
    assert_eq!(pages.kept(), [node("mine")]);
    assert!(pages.records().is_empty());
}

#[test]
fn a_removal_leaves_each_file_that_is_not_ours() {
    let pages = Pages::new();
    pages.edit("other.md", "mine\n");
    let writer = pages.writer();
    writer.remove("other").unwrap();
    assert_eq!(pages.file("other.md"), "mine\n");

    put(&writer, "node", &node("0"));
    pages.edit("node.md", "mine\n");
    pages.writer().remove("node").unwrap();
    assert_eq!(pages.file("node.md"), "mine\n");
    assert!(pages.records().is_empty(), "the page is not ours any more");
}

#[test]
fn a_removal_that_failed_is_tried_again() {
    let pages = Pages::new();
    let writer = pages.writer();
    put(&writer, "node", &node("0"));
    pages.edit("node.md", &node("mine"));
    pages.faults.plant(
        Point::Keep,
        "node",
        Fault::Io(std::io::ErrorKind::StorageFull),
    );
    assert!(writer.remove("node").is_err());
    assert_eq!(pages.file("node.md"), node("mine"));
    assert_eq!(pages.records().len(), 1);
    writer.retry_removals();
    assert!(!pages.path("node.md").exists());
    assert_eq!(pages.kept(), [node("mine")]);
    assert!(pages.records().is_empty());
}

#[test]
fn a_page_that_is_wanted_again_is_not_removed_later() {
    let pages = Pages::new();
    let writer = pages.writer();
    put(&writer, "node", &node("0"));
    pages.edit("node.md", &node("mine"));
    pages.faults.plant(
        Point::Keep,
        "node",
        Fault::Io(std::io::ErrorKind::StorageFull),
    );
    assert!(writer.remove("node").is_err());
    put(&writer, "node", &node("1"));
    writer.retry_removals();
    assert_eq!(pages.file("node.md"), node("1"));
}

// ── Answer pages ────────────────────────────────────────────────────────────

#[test]
fn the_answer_pages_of_a_list_come_from_the_records() {
    let pages = Pages::new();
    let writer = pages.writer();
    writer.set_pages(&[
        spec("deploy", "deploy"),
        spec("deploy/service-old", "deploy/service-old"),
    ]);
    let list = text("deploy", "list");
    put(&writer, "deploy/service-billing", &list);
    put(&writer, "deploy/service-api", &list);
    // A page with its own template, whose name only looks like an answer page.
    put(
        &writer,
        "deploy/service-old",
        &text("deploy/service-old", "own"),
    );
    // A page below another one that the list did not make.
    put(&writer, "deploy/notes", &list);
    put(&writer, "deploy", &list);

    let answers = |writer: &mds_runtime::publish::Writer| {
        let mut answers = writer.answers_of("deploy");
        answers.sort();
        answers
    };
    let expected = ["deploy/service-api", "deploy/service-billing"];
    assert_eq!(answers(&writer), expected);
    assert_eq!(answers(&pages.writer()), expected, "also in the next run");
    assert_eq!(pages.writer().recorded().len(), 5);
}

// ── What differs on disk ────────────────────────────────────────────────────

#[test]
fn a_page_that_is_gone_edited_or_of_another_kind_is_named() {
    let pages = Pages::new();
    let writer = pages.writer();
    for name in ["gone", "edited", "kind", "same", "touched", "deploy/a"] {
        put(&writer, name, &node(name));
    }
    assert!(writer.not_on_disk().is_empty());

    fs::remove_file(pages.path("gone.md")).unwrap();
    pages.edit("edited.md", &node("EDITED"));
    fs::remove_file(pages.path("kind.md")).unwrap();
    fs::create_dir(pages.path("kind.md")).unwrap();
    // The same bytes in a new file are no change.
    pages.edit("touched.md", &node("touched"));
    #[cfg(unix)]
    {
        let moved = pages.world.path("moved");
        fs::rename(pages.path("deploy"), moved.join("deploy")).unwrap();
        std::os::unix::fs::symlink(moved.join("deploy"), pages.path("deploy")).unwrap();
    }
    let mut expected = vec![
        ("edited".to_owned(), OnDisk::Edited),
        ("gone".to_owned(), OnDisk::Gone),
        ("kind".to_owned(), OnDisk::Other),
    ];
    if cfg!(unix) {
        expected.insert(0, ("deploy/a".to_owned(), OnDisk::Link));
    }
    assert_eq!(writer.not_on_disk(), expected);
    assert_eq!(
        writer.not_on_disk(),
        expected,
        "it is said until it is repaired"
    );
}
