//! The files of a live folder: whose file it is, the kept edits, the removal of pages and
//! what differs on disk.

use std::fs;
use std::sync::Arc;

use mds_runtime::publish::{
    kept_edits, ownership, text_hash, Fault, Faults, Hashes, OnDisk, Options, Ownership, Point,
    Writer, MAX_KEPT, MAX_KEPT_BYTES,
};
use mds_runtime::publisher::PageWriter as _;

mod support;
use std::collections::BTreeSet;
use support::pages::{node, put, spec, text, why, Pages};

use mds_runtime::folder::{scan, select, FolderError, Running, MAX_DEPTH};
use mds_runtime::state::StateError;

use support::live::{Hands, Live};
use support::running::{until, Folder};
use support::{reply, Server, World};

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
fn an_edit_that_is_saved_again_is_the_newest_one() {
    let pages = Pages::new();
    let writer = pages.writer();
    let edit = |round: usize| node(&format!("edit {round}"));
    let save = |text: &str| {
        pages.edit("node.md", text);
        put(&writer, "node", &node("page"));
    };
    put(&writer, "node", &node("page"));
    for round in 1..=MAX_KEPT {
        save(&edit(round));
    }
    save(&edit(1));
    let listed = writer.report().unwrap().kept;
    assert_eq!(listed.len(), MAX_KEPT);
    let last = &listed.last().unwrap().file;
    assert_eq!(fs::read_to_string(last).unwrap(), edit(1), "by its time");
    // The newest one saved again changes nothing.
    let files = pages.state_files("edits");
    save(&edit(1));
    assert_eq!(pages.state_files("edits"), files);

    save(&edit(MAX_KEPT + 1));
    let mut expected: Vec<String> = (3..=MAX_KEPT).map(edit).collect();
    expected.extend([edit(1), edit(MAX_KEPT + 1)]);
    assert_eq!(pages.kept(), expected);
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
    // A record under the name of another file counts as none.
    let record = pages.state_files("pages").remove(0);
    fs::rename(&record, record.with_file_name(format!("{:064}.json", 0))).unwrap();
    assert!(!pages.writer().holds("node"));
}

#[test]
fn a_live_folder_that_was_replaced_has_no_writer() {
    let pages = Pages::new();
    let path = pages.folder.path().to_owned();
    fs::rename(&path, path.with_extension("old")).unwrap();
    fs::create_dir(&path).unwrap();
    let opened = Writer::open(Arc::clone(&pages.folder), pages.options());
    assert!(opened.is_err());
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

// ── What Git says ───────────────────────────────────────────────────────────

use std::path::{Path, PathBuf};
use std::time::Duration;

use mds_runtime::exclude;
use mds_runtime::repo::{ask, in_repository, Answers, Question};
use support::git::{git, init, program, settings, status};

/// A repository with the live folder `below` it.
struct Repo {
    temp: tempfile::TempDir,
    top: PathBuf,
    folder: PathBuf,
}

impl Repo {
    fn with(below: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let top = init(temp.path(), &temp.path().join("repo"));
        let folder = top.join(below);
        fs::create_dir_all(&folder).unwrap();
        Self { temp, top, folder }
    }

    fn home(&self) -> &Path {
        self.temp.path()
    }

    fn git(&self, args: &[&str]) -> String {
        git(self.home(), &self.top, args)
    }

    fn exclude_file(&self) -> PathBuf {
        self.top.join(".git/info/exclude")
    }

    fn block(&self) -> String {
        fs::read_to_string(self.exclude_file()).unwrap()
    }

    fn ask_in(&self, folder: &Path, id: &str, pages: &[&str]) -> Answers {
        ask_for(self.home(), folder, id, pages)
    }

    fn ask(&self, pages: &[&str]) -> Answers {
        self.ask_in(&self.folder, "a1", pages)
    }

    /// Ask, and give the reason for each page that Git does not admit.
    fn refused(&self, pages: &[&str]) -> Vec<(String, String)> {
        let answers = self.ask(pages);
        let mut refused: Vec<(String, String)> = pages
            .iter()
            .filter_map(|page| {
                let why = answers.pages[*page].answer.clone().err()?;
                Some(((*page).to_owned(), why))
            })
            .collect();
        refused.sort();
        refused
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.top.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn commit(&self, rel: &str) {
        self.git(&["add", "-f", rel]);
        self.git(&["commit", "-qm", "a file"]);
    }
}

/// Ask about `pages` of `folder`, each of which also goes into the block.
fn ask_for(home: &Path, folder: &Path, id: &str, pages: &[&str]) -> Answers {
    let pages: BTreeSet<String> = pages.iter().map(|page| (*page).to_owned()).collect();
    ask(
        &program(home),
        &Question {
            folder,
            id,
            pages: &pages,
            block: &pages,
            during: &|| {},
        },
    )
}

#[test]
fn git_admits_a_page_that_the_block_names_and_reports_no_page() {
    let repo = Repo::with("notes");
    assert!(repo.refused(&["node", "deploy/service-a"]).is_empty());
    let block = repo.block();
    for line in [
        "/notes/.ignore",
        "/notes/.mds-tmp-*.tmp",
        "/notes/deploy/.mds-tmp-*.tmp",
        "/notes/deploy/service-a.md",
        "/notes/node.md",
    ] {
        assert!(block.lines().any(|found| found == line), "{line}: {block}");
    }
    for file in [
        "notes/node.md",
        "notes/deploy/service-a.md",
        "notes/.ignore",
        "notes/.mds-tmp-0123456789abcdef.tmp",
        "notes/deploy/.mds-tmp-0123456789abcdef.tmp",
    ] {
        repo.write(file, "a file");
    }
    repo.write("notes/_templates/node.mds", "a template");
    assert_eq!(
        status(repo.home(), &repo.top),
        ["?? notes/_templates/node.mds"]
    );
}

#[test]
fn a_negated_rule_a_tracked_name_and_a_nested_repository_refuse_a_page() {
    let repo = Repo::with("notes");
    repo.write("notes/.gitignore", "!negated.md\n");
    repo.write("notes/Tracked.md", "a tracked page");
    repo.commit("notes/Tracked.md");
    init(repo.home(), &repo.folder.join("sub/inner"));
    let refused = repo.refused(&["negated", "tracked", "sub/inner/page", "sub/page", "node"]);
    let names: Vec<&str> = refused.iter().map(|(page, _)| page.as_str()).collect();
    assert_eq!(names, ["negated", "sub/inner/page", "tracked"]);
    assert!(refused[0].1.contains("does not ignore"), "{refused:?}");
    assert!(refused[1].1.contains("repository is inside"), "{refused:?}");
    assert!(refused[2].1.contains("Git tracks"), "{refused:?}");
}

#[test]
fn a_tracked_name_of_a_folder_with_other_capitals_refuses_the_page() {
    let repo = Repo::with("notes");
    repo.write("Notes2/x", "x");
    repo.write("notes/Deploy/Node.md", "a tracked page");
    repo.commit("notes/Deploy/Node.md");
    let refused = repo.refused(&["deploy/node"]);
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert_eq!(repo.refused(&["Deploy/NODE"]).len(), 1);
    // The live folder itself has other capitals in the index.
    repo.write("seed", "x");
    let blob = repo.git(&["hash-object", "-w", "seed"]);
    let entry = format!("100644,{},NOTES/other.md", blob.trim());
    repo.git(&["update-index", "--add", "--cacheinfo", &entry]);
    let refused = repo.refused(&["other"]);
    assert!(refused[0].1.contains("Git tracks"), "{refused:?}");
}

#[test]
fn a_git_program_that_fails_refuses_each_page() {
    let repo = Repo::with("notes");
    let pages: BTreeSet<String> = ["node".to_owned()].into();
    for program in [
        mds_runtime::repo::GitProgram::new(repo.home().join("no-git")),
        // The repository is broken.
        {
            fs::write(repo.top.join(".git/HEAD"), "not a repository").unwrap();
            program(repo.home())
        },
    ] {
        let answers = ask(
            &program,
            &Question {
                folder: &repo.folder,
                id: "a1",
                pages: &pages,
                block: &pages,
                during: &|| {},
            },
        );
        assert!(answers.pages["node"].answer.is_err());
    }
}

#[test]
fn a_repository_is_found_in_the_folder_and_in_each_folder_above_it() {
    let temp = tempfile::tempdir().unwrap();
    let outside = fs::canonicalize(temp.path()).unwrap();
    assert!(
        !in_repository(&outside),
        "the temporary folder is in no repository"
    );
    let repo = Repo::with("a/b");
    assert!(in_repository(&repo.folder));
    assert!(in_repository(&repo.top));
    // A linked worktree has a file, not a folder.
    fs::write(outside.join(".git"), "gitdir: elsewhere\n").unwrap();
    assert!(in_repository(&outside));
}

#[test]
fn a_folder_path_with_the_signs_of_the_pattern_language_is_named_exactly() {
    let repo = Repo::with("my notes [1] !#/live");
    assert!(repo.refused(&["node"]).is_empty());
    repo.write("my notes [1] !#/live/node.md", "a page");
    repo.write("my notes 1 !#/live/node.md", "of another folder");
    assert_eq!(
        status(repo.home(), &repo.top),
        ["?? \"my notes 1 !#/live/node.md\""]
    );
}

#[cfg(unix)]
#[test]
fn a_folder_path_with_a_line_break_is_refused_with_a_clear_text() {
    let repo = Repo::with("two\nlines");
    let refused = repo.refused(&["node"]);
    assert!(refused[0].1.contains("line break"), "{refused:?}");
}

#[test]
fn all_text_outside_the_block_stays_byte_for_byte() {
    let other = "# >>> mds live folder b2 >>>\n/other/node.md\n# <<< mds live folder b2 <<<\n";
    for before in [
        String::new(),
        "*.log\n".to_owned(),
        "*.log".to_owned(),
        "*.log\r\n!keep.log\r\n".to_owned(),
        format!("*.log\n{other}# after\r\n"),
        "# >>> mds live folder a1 >>>\n/broken\n".to_owned(),
    ] {
        let repo = Repo::with("notes");
        fs::write(repo.exclude_file(), &before).unwrap();
        repo.ask(&["node"]);
        let after = repo.block();
        assert!(after.starts_with(&before), "{before:?}: {after:?}");
        // A second question changes only our block.
        repo.ask(&["node", "more"]);
        let again = repo.block();
        assert!(again.starts_with(&before), "{before:?}: {again:?}");
        assert_eq!(
            again.matches("# <<< mds live folder a1 <<<").count(),
            1,
            "{again:?}"
        );
        assert!(again.contains("/notes/more.md\n"), "{again:?}");
    }
    // A block in the middle of the file is replaced there.
    let repo = Repo::with("notes");
    let block = "# >>> mds live folder a1 >>>\r\n/notes/old.md\r\n# <<< mds live folder a1 <<<\r\n";
    fs::write(repo.exclude_file(), format!("top\r\n{block}end")).unwrap();
    repo.ask(&["node"]);
    let after = repo.block();
    assert!(after.starts_with("top\r\n# >>> mds"), "{after:?}");
    assert!(after.ends_with("<<<\nend"), "{after:?}");
}

#[test]
fn a_name_leaves_the_block_only_after_its_file_is_gone() {
    let repo = Repo::with("notes");
    repo.ask(&["kept", "gone", "node"]);
    repo.write("notes/kept.md", &node("a page"));
    repo.ask(&["node"]);
    let block = repo.block();
    assert!(block.contains("/notes/kept.md\n"), "{block}");
    assert!(!block.contains("/notes/gone.md"), "{block}");
    fs::remove_file(repo.folder.join("kept.md")).unwrap();
    repo.ask(&["node"]);
    assert!(!repo.block().contains("/notes/kept.md"));
}

#[test]
fn two_live_folders_of_two_worktrees_share_one_exclude_file() {
    let repo = Repo::with("notes");
    repo.write("seed", "x");
    repo.commit("seed");
    let second = repo.home().join("second");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "other",
        second.to_str().unwrap(),
    ]);
    let second = fs::canonicalize(second).unwrap().join("live");
    fs::create_dir_all(&second).unwrap();

    assert!(repo.refused(&["node"]).is_empty());
    let answers = repo.ask_in(&second, "b2", &["page"]);
    assert_eq!(answers.pages["page"].answer, Ok(()));
    let block = repo.block();
    assert!(block.contains("/notes/node.md\n"), "{block}");
    assert!(block.contains("/live/page.md\n"), "{block}");
    assert!(repo.refused(&["node"]).is_empty());
    assert!(repo.block().contains("/live/page.md\n"));
}

#[test]
fn two_writers_of_the_exclude_file_lose_no_block() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("info/exclude");
    let pages: BTreeSet<String> = ["node".to_owned()].into();
    let update = |id: &str, between: &mut dyn FnMut()| {
        exclude::write_block(temp.path(), id, "", &pages, &|_| true, between)
    };
    for there in [false, true] {
        if there {
            fs::remove_file(&file).unwrap();
            fs::write(&file, "mine\n").unwrap();
        }
        let mut once = true;
        update("a1", &mut || {
            if std::mem::take(&mut once) {
                update("b2", &mut || {}).unwrap();
            }
        })
        .unwrap();
        let text = fs::read_to_string(&file).unwrap();
        assert!(
            text.contains("folder a1 >>>") && text.contains("folder b2 >>>"),
            "{text}"
        );
    }
    // A file that changes at each try is not written for ever.
    fs::write(&file, "0\n").unwrap();
    let mut tries = 0;
    let failed = update("a1", &mut || {
        tries += 1;
        fs::write(&file, format!("{tries}\n")).unwrap();
    });
    assert!(failed.is_err());
    assert_eq!(tries, exclude::MAX_TRIES);
}

#[cfg(unix)]
#[test]
fn an_exclude_file_that_is_a_link_is_not_written() {
    let repo = Repo::with("notes");
    let target = repo.home().join("shared-exclude");
    fs::write(&target, "mine\n").unwrap();
    fs::remove_file(repo.exclude_file()).unwrap();
    std::os::unix::fs::symlink(&target, repo.exclude_file()).unwrap();
    let refused = repo.refused(&["node"]);
    assert!(refused[0].1.contains("exclude"), "{refused:?}");
    assert_eq!(fs::read_to_string(&target).unwrap(), "mine\n");
}

/// How each reason starts when `mds` does not write the exclude file.
const NO_EXCLUDE: &str = "the exclude file of Git can not be written";

/// Ask about one page of `folder`: it is not admitted, and `exclude` keeps its bytes.
#[track_caller]
fn refused_and_unchanged(home: &Path, folder: &Path, exclude: &Path) {
    let before = fs::read(exclude).unwrap();
    let answers = ask_for(home, folder, "a1", &["node"]);
    let why = answers.pages["node"].answer.clone().unwrap_err();
    assert!(why.starts_with(NO_EXCLUDE), "{why}");
    assert_eq!(answers.failed, Some(why));
    assert_eq!(fs::read(exclude).unwrap(), before);
}

/// A repository with one commit at `<home>/<name>`, to add to another one.
fn library(home: &Path, name: &str) -> PathBuf {
    let library = init(home, &home.join(name));
    fs::write(library.join("seed"), "x").unwrap();
    git(home, &library, &["add", "seed"]);
    git(home, &library, &["commit", "-qm", "a file"]);
    library
}

/// A repository with a linked worktree `second` and a submodule `sub`.
fn repository_with_a_worktree_and_a_submodule() -> Repo {
    let repo = Repo::with("notes");
    repo.write("seed", "x");
    repo.commit("seed");
    repo.git(&["worktree", "add", "-q", "-b", "other", "../second"]);
    library(repo.home(), "lib");
    repo.git(&["submodule", "--quiet", "add", "../lib", "sub"]);
    repo
}

/// A new folder `<home>/<name>` whose `.git` file names the folder `gitdir`.
fn folder_with_a_git_file(home: &Path, name: &str, gitdir: &str) -> PathBuf {
    let folder = home.join(name);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join(".git"), format!("gitdir: {gitdir}\n")).unwrap();
    folder
}

/// The way out of the documents for a Git folder that is outside the project: the
/// repository then names the project as its work tree.
#[test]
fn a_git_folder_outside_the_project_is_accepted_once_it_names_the_work_tree() {
    let temp = tempfile::tempdir().unwrap();
    let home = fs::canonicalize(temp.path()).unwrap();
    let trees: &[&str] = if cfg!(unix) {
        &["separate", "linked"]
    } else {
        &["separate"]
    };
    git(
        &home,
        &home,
        &[
            "init",
            "-q",
            "--separate-git-dir",
            "separate.git",
            "separate",
        ],
    );
    #[cfg(unix)]
    {
        let tree = init(&home, &home.join("linked"));
        fs::rename(tree.join(".git"), home.join("linked.git")).unwrap();
        std::os::unix::fs::symlink(home.join("linked.git"), tree.join(".git")).unwrap();
    }
    for name in trees {
        let tree = home.join(name);
        let exclude = home.join(format!("{name}.git/info/exclude"));
        refused_and_unchanged(&home, &tree, &exclude);
        // As a person types it: Git takes no `\\?\` of Windows there.
        let typed = tree.to_str().unwrap().trim_start_matches(r"\\?\");
        git(&home, &tree, &["config", "core.worktree", typed]);
        let answers = ask_for(&home, &tree, "a1", &["node"]);
        assert_eq!(answers.pages["node"].answer, Ok(()), "{name}");
    }
}

#[test]
fn a_git_file_that_names_another_repository_writes_nothing_there() {
    let other = repository_with_a_worktree_and_a_submodule();
    let data = other.top.join(".git");
    for (name, gitdir, exclude) in [
        ("main", "../repo/.git", "info/exclude"),
        ("worktree", "../repo/.git/worktrees/second", "info/exclude"),
        (
            "submodule",
            "../repo/.git/modules/sub",
            "modules/sub/info/exclude",
        ),
    ] {
        let folder = folder_with_a_git_file(other.home(), name, gitdir);
        refused_and_unchanged(other.home(), &folder, &data.join(exclude));
    }
}

#[test]
fn a_commondir_file_that_names_another_repository_writes_nothing_there() {
    let other = repository_with_a_worktree_and_a_submodule();
    let data = other.top.join(".git");
    for (name, common) in [("main", ""), ("submodule", "modules/sub")] {
        let folder = init(other.home(), &other.home().join(name));
        fs::write(
            folder.join(".git/commondir"),
            format!("../../repo/.git/{common}\n"),
        )
        .unwrap();
        let exclude = data.join(common).join("info/exclude");
        refused_and_unchanged(other.home(), &folder, &exclude);
    }
}

#[test]
fn a_data_folder_that_says_it_is_a_linked_worktree_writes_nothing_there() {
    // Its `gitdir` file names this work tree, but it is not a folder of the repository.
    let other = repository_with_a_worktree_and_a_submodule();
    let folder = folder_with_a_git_file(other.home(), "unpacked", "data");
    fs::create_dir(folder.join("data")).unwrap();
    for (file, text) in [
        ("HEAD", "ref: refs/heads/main\n"),
        ("commondir", "../../repo/.git\n"),
        ("gitdir", "../.git\n"),
    ] {
        fs::write(folder.join("data").join(file), text).unwrap();
    }
    refused_and_unchanged(other.home(), &folder, &other.exclude_file());
}

#[test]
fn a_git_folder_that_names_itself_is_no_linked_worktree() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let outer = home.join("outer");
    git(home, home, &["init", "-q", "--bare", "outer"]);
    let folder = init(home, &outer.join("worktrees"));
    fs::write(folder.join(".git/commondir"), "../..\n").unwrap();
    fs::write(folder.join(".git/gitdir"), ".\n").unwrap();
    refused_and_unchanged(home, &folder, &outer.join("info/exclude"));
}

#[cfg(unix)]
#[test]
fn a_git_link_to_another_repository_writes_nothing_there() {
    let other = Repo::with("notes");
    let folder = other.home().join("unpacked");
    fs::create_dir(&folder).unwrap();
    std::os::unix::fs::symlink(other.top.join(".git"), folder.join(".git")).unwrap();
    refused_and_unchanged(other.home(), &folder, &other.exclude_file());
}

#[cfg(unix)]
#[test]
fn an_info_folder_that_is_a_link_is_not_written_through() {
    let repo = Repo::with("notes");
    let outside = repo.home().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::remove_dir_all(repo.top.join(".git/info")).unwrap();
    std::os::unix::fs::symlink(&outside, repo.top.join(".git/info")).unwrap();
    let refused = repo.refused(&["node"]);
    assert!(refused[0].1.starts_with(NO_EXCLUDE), "{refused:?}");
    assert!(refused[0].1.contains("info"), "{refused:?}");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn each_repository_of_the_folder_itself_ignores_its_pages() {
    let repo = repository_with_a_worktree_and_a_submodule();
    let home = repo.home().to_path_buf();
    let bare_info = Repo::with("notes");
    fs::remove_dir_all(bare_info.top.join(".git/info")).unwrap();
    git(
        &home,
        &repo.top.join("sub"),
        &["worktree", "add", "-q", "-b", "other", "../../sub-second"],
    );
    for (kind, home, tree) in [
        ("a repository", home.as_path(), repo.top.clone()),
        ("no info folder", bare_info.home(), bare_info.top.clone()),
        ("a linked worktree", &home, home.join("second")),
        ("a submodule", &home, repo.top.join("sub")),
        ("a worktree of a submodule", &home, home.join("sub-second")),
    ] {
        let folder = tree.join("notes");
        fs::create_dir_all(&folder).unwrap();
        let answers = ask_for(home, &folder, "a1", &["node"]);
        assert_eq!(answers.pages["node"].answer, Ok(()), "{kind}");
        fs::write(folder.join("node.md"), "a page").unwrap();
        let new = status(home, &tree);
        assert!(
            !new.iter().any(|line| line.contains("node.md")),
            "{kind}: {new:?}"
        );
    }
}

#[test]
fn a_file_of_a_repository_over_its_size_limit_is_not_read() {
    let repo = repository_with_a_worktree_and_a_submodule();
    for (file, bytes, tree) in [
        ("modules/sub/config", 1024 * 1024, repo.top.join("sub")),
        (
            "worktrees/second/gitdir",
            64 * 1024,
            repo.home().join("second"),
        ),
    ] {
        let file = repo.top.join(".git").join(file);
        let mut text = fs::read(&file).unwrap();
        // Empty lines change nothing for Git.
        text.resize(text.len() + bytes, b'\n');
        fs::write(&file, text).unwrap();
        let answers = ask_for(repo.home(), &tree, "a1", &["node"]);
        let why = answers.pages["node"].answer.clone().unwrap_err();
        assert!(why.starts_with(NO_EXCLUDE), "{why}");
    }
}

#[cfg(unix)]
#[test]
fn each_command_of_git_gets_an_empty_list_of_protocols() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::{Command, Stdio};

    use mds_runtime::repo::GitProcess;

    let repo = Repo::with("notes");
    let (seen, shim) = (repo.home().join("seen"), repo.home().join("shim"));
    // One line for each command, `[]` only for a variable that is set and empty. A read
    // of revision trees ends here, so that the age of the Git of this computer is free.
    let script = format!(
        "#!/bin/sh\necho \"[${{GIT_ALLOW_PROTOCOL-unset}}]\" >>'{}'\n\
         [ \"$1\" = --no-lazy-fetch ] && exit 0\nexec git \"$@\"\n",
        seen.display()
    );
    fs::write(&shim, script).unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let home = repo.home().to_path_buf();
    // The list that a host names is replaced.
    let setup = move |command: &mut Command| {
        settings(command, &home);
        command.env("GIT_ALLOW_PROTOCOL", "file");
    };
    let lines = || fs::read_to_string(&seen).unwrap();

    let pages: BTreeSet<String> = ["node".to_owned()].into();
    let answers = ask(
        &GitProgram::new(&shim).set_up(setup.clone()),
        &Question {
            folder: &repo.folder,
            id: "a1",
            pages: &pages,
            block: &pages,
            during: &|| {},
        },
    );
    assert_eq!(answers.pages["node"].answer, Ok(()));
    let of_a_folder = lines().lines().count();
    assert!(of_a_folder >= 3, "{}", lines());

    let mut revisions = GitProcess::new(&shim, LIMIT);
    revisions.set_up(setup);
    revisions
        .run_git(None, &["version"], Stdio::null(), "failed", |_, _| Ok(()))
        .unwrap();
    assert_eq!(lines().lines().count(), of_a_folder + 1);
    assert!(lines().lines().all(|line| line == "[]"), "{}", lines());
}

#[test]
fn an_index_that_changes_during_the_question_is_asked_again_a_fixed_number_of_times() {
    let repo = Repo::with("notes");
    repo.write("seed", "x");
    let pages: BTreeSet<String> = ["node".to_owned()].into();
    for changes in [1, 100] {
        let asked = std::cell::Cell::new(0);
        let answers = ask(
            &program(repo.home()),
            &Question {
                folder: &repo.folder,
                id: "a1",
                pages: &pages,
                block: &pages,
                during: &|| {
                    asked.set(asked.get() + 1);
                    if asked.get() <= changes {
                        repo.write(&format!("seed{changes}-{}", asked.get()), "x");
                        repo.git(&["add", "-A"]);
                    }
                },
            },
        );
        let answer = &answers.pages["node"].answer;
        if changes == 1 {
            assert_eq!(answer, &Ok(()));
            assert_eq!(asked.get(), 2);
        } else {
            assert!(
                answer.as_ref().is_err_and(|why| why.contains("changed")),
                "{answer:?}"
            );
            assert_eq!(asked.get(), 3);
        }
    }
}

#[test]
fn an_answer_holds_until_the_index_the_exclude_file_or_an_ignore_file_changes() {
    let repo = Repo::with("notes");
    let holds = |answers: &Answers| answers.pages["deploy/node"].holds();
    let changes: [(&str, &dyn Fn()); 5] = [
        ("index", &|| {
            repo.write("x", "x");
            repo.commit("x");
        }),
        ("exclude", &|| {
            let text = repo.block();
            fs::write(repo.exclude_file(), format!("{text}# more\n")).unwrap();
        }),
        ("the top ignore file", &|| repo.write(".gitignore", "a\n")),
        ("the folder ignore file", &|| {
            repo.write("notes/.gitignore", "b\n")
        }),
        ("the page folder ignore file", &|| {
            repo.write("notes/deploy/.gitignore", "c\n")
        }),
    ];
    for (name, change) in changes {
        let answers = repo.ask(&["deploy/node"]);
        assert!(holds(&answers), "{name}");
        std::thread::sleep(Duration::from_millis(5));
        change();
        assert!(!holds(&answers), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn a_page_below_a_link_refuses_that_page_alone() {
    let repo = Repo::with("notes");
    let elsewhere = repo.home().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, repo.folder.join("linked")).unwrap();
    let refused = repo.refused(&["linked/page", "node"]);
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].1.contains("is a link"), "{refused:?}");
}

/// Runs in a process of its own, whose environment points Git at another repository.
#[test]
#[ignore = "run by variables_that_point_git_elsewhere_are_not_used"]
fn asks_with_variables_that_point_elsewhere() {
    let home = PathBuf::from(std::env::var_os("MDS_TEST_HOME").unwrap());
    let folder = PathBuf::from(std::env::var_os("MDS_TEST_FOLDER").unwrap());
    // Only the settings of a test: no variable of the parent is taken away here.
    let program = mds_runtime::repo::GitProgram::default().set_up(move |command| {
        command
            .env("HOME", &home)
            .env("GIT_CONFIG_GLOBAL", home.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1");
    });
    let pages: BTreeSet<String> = ["node".to_owned()].into();
    let answers = ask(
        &program,
        &Question {
            folder: &folder,
            id: "a1",
            pages: &pages,
            block: &pages,
            during: &|| {},
        },
    );
    assert_eq!(answers.pages["node"].answer, Ok(()));
}

#[test]
fn variables_that_point_git_elsewhere_are_not_used() {
    let repo = Repo::with("notes");
    let other = Repo::with("notes");
    other.write("notes/node.md", "a tracked page");
    other.commit("notes/node.md");
    let run = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "asks_with_variables_that_point_elsewhere",
        ])
        .env("MDS_TEST_HOME", repo.home())
        .env("MDS_TEST_FOLDER", &repo.folder)
        .env("GIT_DIR", other.top.join(".git"))
        .env("GIT_WORK_TREE", &other.top)
        .env("GIT_INDEX_FILE", other.top.join(".git/index"))
        .env("GIT_COMMON_DIR", other.top.join(".git"))
        .env("GIT_OBJECT_DIRECTORY", other.top.join(".git/objects"))
        .env("GIT_NAMESPACE", "other")
        .env("GIT_CEILING_DIRECTORIES", &repo.top)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "core.bare")
        .env("GIT_CONFIG_VALUE_0", "true")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&run.stdout).into_owned();
    assert!(run.status.success() && said.contains("1 passed"), "{said}");
    assert!(repo.block().contains("/notes/node.md\n"));
    assert!(!other.block().contains("mds live folder"));
}

// ── The writer in a repository ──────────────────────────────────────────────

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Mutex;
use std::time::Instant;

use mds_runtime::publisher::WriteRefused;
use mds_runtime::repo::GitProgram;
use support::site::{shown, Site, LIMIT};

/// A live folder that is the top of a repository.
struct InGit {
    pages: Pages,
    home: tempfile::TempDir,
}

/// A writer, and the pages that it says it can take.
struct Asking {
    writer: Writer,
    ready: Receiver<Vec<String>>,
}

impl InGit {
    fn new() -> Self {
        let pages = Pages::new();
        let home = tempfile::tempdir().unwrap();
        init(home.path(), pages.folder.path());
        Self { pages, home }
    }

    fn git(&self, args: &[&str]) -> String {
        git(self.home.path(), self.pages.folder.path(), args)
    }

    fn status(&self) -> Vec<String> {
        status(self.home.path(), self.pages.folder.path())
    }

    /// Wait until Git reports exactly `lines`.
    #[track_caller]
    fn until_status(&self, lines: &[&str]) {
        let end = Instant::now() + LIMIT;
        while self.status() != lines {
            assert!(Instant::now() < end, "{:?}", self.status());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn asking(&self) -> Asking {
        self.asking_with(program(self.home.path()), LIMIT)
    }

    fn asking_with(&self, git: GitProgram, lock_wait: Duration) -> Asking {
        asking(&self.pages, git, lock_wait)
    }
}

fn asking(pages: &Pages, git: GitProgram, lock_wait: Duration) -> Asking {
    let options = Options {
        git,
        lock_wait,
        ..pages.options()
    };
    let writer = Writer::open(Arc::clone(&pages.folder), options).unwrap();
    let (send, ready) = channel();
    writer.on_ready(Box::new(move |names| {
        // A test that ended hears nothing.
        let _ = send.send(names);
    }));
    Asking { writer, ready }
}

impl Asking {
    /// Wait for the writer to say that it asked.
    #[track_caller]
    fn answered(&self) -> Vec<String> {
        self.ready
            .recv_timeout(LIMIT)
            .expect("no answer of Git in time")
    }

    /// Run `step` until the writer does not answer "later".
    #[track_caller]
    fn until_asked(&self, step: impl Fn() -> Result<(), WriteRefused>) -> Result<(), String> {
        for _ in 0..5 {
            match step() {
                Ok(()) => return Ok(()),
                Err(WriteRefused::Failed(why)) => return Err(why),
                Err(WriteRefused::Later) => drop(self.answered()),
            }
        }
        panic!("the writer answers later each time");
    }

    #[track_caller]
    fn put(&self, page: &str, text: &str) -> Result<(), String> {
        self.until_asked(|| self.writer.write(page, text))
    }
}

#[test]
fn a_page_of_a_repository_waits_for_git_and_is_no_change_of_it() {
    let live = InGit::new();
    let asking = live.asking();
    let text = node("one");
    assert_eq!(asking.writer.write("node", &text), Err(WriteRefused::Later));
    assert!(!live.pages.path("node.md").exists());
    assert_eq!(asking.answered(), ["node"]);
    asking.writer.write("node", &text).unwrap();
    assert_eq!(live.pages.file("node.md"), text);
    assert!(live.status().is_empty(), "{:?}", live.status());
}

#[test]
fn the_caller_of_a_write_never_waits_for_git() {
    let live = InGit::new();
    let (release, held) = channel::<()>();
    let held = Mutex::new(held);
    let home = live.home.path().to_path_buf();
    let slow = GitProgram::default().set_up(move |command| {
        settings(command, &home);
        // Each command of Git waits until the test lets it go.
        let _ = held.lock().unwrap().recv_timeout(LIMIT);
    });
    let asking = live.asking_with(slow, LIMIT);
    let began = Instant::now();
    let answer = asking.writer.write("node", &node("one"));
    assert_eq!(answer, Err(WriteRefused::Later));
    assert!(began.elapsed() < LIMIT / 2);
    drop(release);
    assert!(asking.put("node", &node("one")).is_ok());
}

#[test]
fn a_tracked_page_is_refused_also_after_a_branch_switch_and_keeps_its_bytes() {
    let live = InGit::new();
    let pages = &live.pages;
    fs::write(pages.path("seed"), "x").unwrap();
    live.git(&["add", "seed"]);
    live.git(&["commit", "-qm", "seed"]);
    live.git(&["checkout", "-qb", "other"]);
    let theirs = node("theirs");
    fs::write(pages.path("node.md"), &theirs).unwrap();
    live.git(&["add", "-f", "node.md"]);
    live.git(&["commit", "-qm", "a page"]);
    live.git(&["checkout", "-q", "main"]);

    let asking = live.asking();
    asking.put("node", &node("ours")).unwrap();
    live.git(&["checkout", "-q", "other"]);
    let why = asking.put("node", &node("newer")).unwrap_err();
    assert!(why.contains("Git tracks"), "{why}");
    assert_eq!(pages.file("node.md"), theirs);
    assert!(pages.kept().is_empty());
    assert_eq!(asking.writer.report().unwrap().refused.len(), 1);
    assert!(live.status().is_empty(), "{:?}", live.status());
}

#[test]
fn a_negated_rule_stops_the_page_until_it_is_gone() {
    let live = InGit::new();
    let pages = &live.pages;
    fs::write(pages.path(".gitignore"), "!node.md\n").unwrap();
    live.git(&["add", ".gitignore"]);
    live.git(&["commit", "-qm", "rules"]);
    let asking = live.asking();
    let why = asking.put("node", &node("one")).unwrap_err();
    assert!(why.contains("does not ignore"), "{why}");
    assert!(!pages.path("node.md").exists());
    fs::write(pages.path(".gitignore"), "\n").unwrap();
    asking.put("node", &node("one")).unwrap();
    // A rule that comes later stops the next text, and the file keeps the last one.
    fs::write(pages.path(".gitignore"), "!*.md\n").unwrap();
    assert!(asking.put("node", &node("two")).is_err());
    assert_eq!(pages.file("node.md"), node("one"));
}

#[test]
fn a_page_that_git_refused_is_asked_about_again_at_the_next_try() {
    let live = InGit::new();
    let broken = Arc::new(AtomicBool::new(true));
    let (home, fails) = (live.home.path().to_path_buf(), Arc::clone(&broken));
    let git = GitProgram::default().set_up(move |command| {
        settings(command, &home);
        if fails.load(Ordering::SeqCst) {
            command.env("GIT_DIR", home.join("no-repository"));
        }
    });
    let asking = live.asking_with(git, LIMIT);
    assert!(asking.put("node", &node("one")).is_err());
    // No file of the repository changes, and the page is still asked about again.
    broken.store(false, Ordering::SeqCst);
    asking.put("node", &node("one")).unwrap();
}

#[test]
fn a_git_program_that_fails_stops_the_page() {
    let live = InGit::new();
    let asking = live.asking_with(GitProgram::new(live.home.path().join("no-git")), LIMIT);
    let why = asking.put("node", &node("one")).unwrap_err();
    assert!(why.contains("git executable not found"), "{why}");
    assert!(!live.pages.path("node.md").exists());
}

#[test]
fn a_folder_outside_git_needs_no_git_program() {
    let pages = Pages::new();
    let missing = GitProgram::new(pages.path("no-git"));
    let asking = asking(&pages, missing, LIMIT);
    asking.writer.prepare().unwrap();
    asking.writer.write("node", &node("one")).unwrap();
    // A repository below the folder still refuses the pages inside it.
    fs::create_dir_all(pages.path("sub/.git")).unwrap();
    let why = why(asking.writer.write("sub/page", &node("two")));
    assert!(why.contains("repository is inside"), "{why}");
    assert!(!pages.path("sub/page.md").exists());
}

#[test]
fn a_file_of_a_person_stays_in_what_git_reports() {
    let live = InGit::new();
    // One file is there at the start, and one comes after it.
    fs::write(live.pages.path("more.md"), "my own list\n").unwrap();
    let asking = live.asking();
    asking.writer.set_pages(&[
        spec("more", "more"),
        spec("node", "node"),
        spec("other", "other"),
    ]);
    fs::write(live.pages.path("node.md"), "my own notes\n").unwrap();
    let why = why(asking.writer.write("node", &node("one")));
    assert!(why.contains("did not write"), "{why}");
    asking.put("other", &node("two")).unwrap();
    assert_eq!(live.status(), ["?? more.md", "?? node.md"]);
}

#[test]
fn a_file_of_a_person_at_the_name_of_an_old_page_is_reported_by_git_again() {
    let live = InGit::new();
    let pages = &live.pages;
    let asking = live.asking();
    asking.put("node", &node("one")).unwrap();
    asking.until_asked(|| asking.writer.remove("node")).unwrap();
    // The page is an ordinary one now, and its text belongs into Git.
    fs::write(pages.path("node.md"), "a text of a person\n").unwrap();
    live.until_status(&["?? node.md"]);
    drop(asking);
    // Also with a block of an earlier run that names the page.
    let exclude = pages.path(".git/info/exclude");
    let block = fs::read_to_string(&exclude).unwrap();
    let named = block.replace("# <<< mds", "/node.md\n# <<< mds");
    assert_ne!(named, block);
    fs::write(&exclude, named).unwrap();
    assert_eq!(live.status(), [""; 0]);
    live.asking().writer.prepare().unwrap();
    assert_eq!(live.status(), ["?? node.md"]);
}

#[test]
fn a_record_of_a_page_that_a_person_replaced_does_not_hide_the_file() {
    let live = InGit::new();
    let asking = live.asking();
    asking.put("node", &node("one")).unwrap();
    asking.put("other", &node("two")).unwrap();
    drop(asking);
    live.pages.edit("node.md", "a text of a person\n");
    let writer = live.asking().writer;
    writer.prepare().unwrap();
    // The other page is ours, with no template now, and stays hidden.
    assert_eq!(live.status(), ["?? node.md"]);
}

#[test]
fn a_page_that_git_refused_is_named_when_the_files_of_git_changed() {
    let live = InGit::new();
    let asking = live.asking();
    fs::write(live.pages.path(".gitignore"), "!node.md\n").unwrap();
    asking.put("other", &node("one")).unwrap();
    assert!(asking.put("node", &node("one")).is_err());
    assert_eq!(asking.writer.to_try_again(), [""; 0]);
    fs::write(live.pages.path(".gitignore"), "# no rule\n").unwrap();
    assert_eq!(asking.writer.to_try_again(), ["node"]);
    asking.put("node", &node("one")).unwrap();
    assert_eq!(asking.writer.to_try_again(), [""; 0]);
}

/// A person writes `text` at `path` when a publish reaches the point `at`.
struct Meddling {
    at: Point,
    path: PathBuf,
    text: Mutex<Option<String>>,
}

impl Faults for Meddling {
    fn at(&self, point: Point, _: &str) -> Option<Fault> {
        if point == self.at {
            if let Some(text) = self.text.lock().unwrap().take() {
                fs::remove_file(&self.path).unwrap();
                fs::write(&self.path, text).unwrap();
            }
        }
        None
    }
}

#[test]
fn a_text_that_a_person_writes_during_a_publish_is_not_lost() {
    for (theirs, ours) in [
        ("my own notes\n".to_owned(), false),
        (node("edited by hand"), true),
    ] {
        let pages = Pages::new();
        put(&pages.writer(), "node", &node("one"));
        let faults = Arc::new(Meddling {
            at: Point::Intent,
            path: pages.path("node.md"),
            text: Mutex::new(Some(theirs.clone())),
        });
        let options = Options {
            faults,
            ..pages.options()
        };
        let writer = Writer::open(Arc::clone(&pages.folder), options).unwrap();
        let written = writer.write("node", &node("two"));
        if ours {
            // An edit of our page is kept, and the page is made again.
            written.unwrap();
            assert_eq!(pages.kept(), [theirs]);
            assert_eq!(pages.file("node.md"), node("two"));
        } else {
            assert!(why(written).contains("did not write"));
            assert_eq!(pages.file("node.md"), theirs);
        }
    }
}

#[cfg(unix)]
#[test]
fn an_exclude_file_that_can_not_be_written_stops_the_start() {
    use std::os::unix::fs::PermissionsExt as _;

    let live = InGit::new();
    let info = live.pages.path(".git/info");
    let rights = |mode| fs::set_permissions(&info, fs::Permissions::from_mode(mode)).unwrap();
    rights(0o500);
    let asking = live.asking();
    asking.writer.set_pages(&[spec("node", "node")]);
    let why = asking.writer.prepare().unwrap_err();
    assert!(why.contains("exclude file"), "{why}");
    assert!(asking.put("node", &node("one")).is_err());
    assert!(!live.pages.path("node.md").exists());
    rights(0o700);
    asking.writer.prepare().unwrap();
    // Git was asked at the start, so the first write does not wait.
    asking.writer.write("node", &node("one")).unwrap();
}

#[test]
fn an_index_lock_that_goes_lets_the_write_go_on() {
    let live = InGit::new();
    let lock = live.pages.path(".git/index.lock");
    fs::write(&lock, "").unwrap();
    let asking = live.asking();
    assert_eq!(
        asking.writer.write("node", &node("one")),
        Err(WriteRefused::Later)
    );
    // No answer while the lock is there.
    let early = asking.ready.recv_timeout(Duration::from_millis(300));
    assert!(early.is_err(), "{early:?}");
    fs::remove_file(&lock).unwrap();
    asking.put("node", &node("one")).unwrap();
}

#[test]
fn an_index_lock_that_stays_is_waited_for_and_then_git_decides() {
    let live = InGit::new();
    let wait = Duration::from_millis(400);
    let asking = live.asking_with(program(live.home.path()), wait);
    asking.put("node", &node("one")).unwrap();
    fs::write(live.pages.path(".git/index.lock"), "").unwrap();
    let began = Instant::now();
    assert_eq!(
        asking.writer.write("node", &node("two")),
        Err(WriteRefused::Later)
    );
    asking.put("node", &node("two")).unwrap();
    assert!(began.elapsed() >= wait, "{:?}", began.elapsed());
    // The same lock is not waited for two times.
    asking.writer.write("node", &node("three")).unwrap();
}

#[test]
fn a_stop_can_wait_for_the_answer_of_git_for_a_fixed_time() {
    let live = InGit::new();
    let lock = live.pages.path(".git/index.lock");
    fs::write(&lock, "").unwrap();
    let asking = live.asking();
    let text = node("one");
    assert_eq!(asking.writer.write("node", &text), Err(WriteRefused::Later));
    let pages = ["node".to_owned()];
    let began = Instant::now();
    asking
        .writer
        .await_later(&pages, Duration::from_millis(200));
    assert!(began.elapsed() >= Duration::from_millis(200));
    assert!(began.elapsed() < LIMIT / 2);
    fs::remove_file(&lock).unwrap();
    asking.writer.await_later(&pages, LIMIT);
    asking.writer.write("node", &text).unwrap();
}

#[test]
fn a_tracked_page_is_not_removed() {
    let live = InGit::new();
    let asking = live.asking();
    asking.put("node", &node("one")).unwrap();
    live.git(&["add", "-f", "node.md"]);
    live.git(&["commit", "-qm", "a page"]);
    let why = asking
        .until_asked(|| asking.writer.remove("node"))
        .unwrap_err();
    assert!(why.contains("Git tracks"), "{why}");
    assert_eq!(live.pages.file("node.md"), node("one"));
    live.git(&["rm", "-q", "--cached", "node.md"]);
    asking.writer.retry_removals();
    asking.answered();
    asking.writer.retry_removals();
    assert!(!live.pages.path("node.md").exists());
}

#[test]
fn a_publisher_writes_the_page_of_a_repository_when_git_said_yes() {
    let live = InGit::new();
    let site = Site::of(&live.pages);
    site.template("a", "one\n");
    let options = Options {
        git: program(live.home.path()),
        ..live.pages.options()
    };
    let writer = Writer::open(Arc::clone(&live.pages.folder), options).unwrap();
    let publisher = site.start_writing(Arc::new(writer), &["a"]);
    assert!(shown(&publisher, "a", "one").text.contains("one"));
    assert!(live.pages.file("a.md").contains("one"));
    assert_eq!(live.status(), ["?? _templates/a.mds"]);
    assert!(publisher.stop().is_empty());
    assert!(live.pages.file("a.md").contains("stopped"));
}

#[test]
fn a_page_whose_file_a_person_deleted_leaves_no_record_when_its_template_goes() {
    let pages = Pages::new();
    let site = Site::of(&pages);
    site.template("a", "one\n");
    let writer = Arc::new(pages.writer());
    let publisher = site.start_writing(writer.clone(), &["a"]);
    shown(&publisher, "a", "one");
    assert_eq!(writer.recorded().len(), 1);
    fs::remove_file(pages.path("a.md")).unwrap();
    publisher.set_pages(Vec::new());
    let end = Instant::now() + LIMIT;
    while !writer.recorded().is_empty() {
        assert!(Instant::now() < end, "the record stays");
        std::thread::sleep(Duration::from_millis(10));
    }
    publisher.stop();
}

// ── A folder that runs: its start, the scan and its stop ────────────────────

/// The names of a list, as `select` takes them.
fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

/// The error of the page `page` of a folder that runs.
#[track_caller]
fn error_of(running: &Running, page: &str, part: &str) -> String {
    until(&format!("{page} never had the error {part:?}"), || {
        let snapshot = running.published().snapshot();
        let error = snapshot.page(page)?.error.clone()?;
        error.contains(part).then_some(error)
    })
}

#[test]
fn a_start_writes_each_page_and_the_two_files_beside_them() {
    let live = Folder::new();
    live.template("node", "@import \"./_part.mds\"\n\n{{word()}}\n");
    live.template(
        "_part",
        "@define word():\nfrom a part\n@end\n\n@export word\n",
    );
    live.template("ops/deploy", "deploy\n");
    let running = live.start();
    let node = live.holds("node.md", "from a part");
    assert!(node.ends_with("from _templates/node.mds -->\n"), "{node}");
    live.holds("ops/deploy.md", "deploy");
    assert!(!live.exists("_part.md"), "a part has no page");
    assert_eq!(
        live.read(".ignore").unwrap(),
        "!/node.md\n!/ops/deploy.md\n/_templates/\n"
    );
    let guide = live.read("LIVE.md").unwrap();
    assert!(guide.lines().count() <= 60, "{}", guide.lines().count());
    for part in [
        "until when it is good, on which day it was confirmed",
        "npx @mdscript/mds start",
        "Node.js 22.12 or later",
        "cargo install mds-cli",
        "_templates/node.mds",
        "cache:",
        "ask:",
        "@if",
        "mv team.md _templates/team.mds",
        "git rm --cached team.md",
        "A person gives the yes, not you.",
    ] {
        assert!(guide.contains(part), "{part}");
    }
    let listed: Vec<String> = running.status().pages.into_iter().map(|p| p.name).collect();
    assert_eq!(listed, ["node", "ops/deploy"]);

    assert!(running.stop().is_empty());
    assert!(!live.exists(".ignore"), "our file goes at a stop");
    assert_eq!(live.read("LIVE.md").unwrap(), guide);
    let stopped = live.read("node.md").unwrap();
    assert!(stopped.contains("NOT LIVE since"), "{stopped}");
}

#[test]
fn a_stop_names_each_page_that_got_no_stop_text() {
    let live = Folder::new();
    live.template("a", "one\n");
    live.template("b", "two\n");
    let running = live.start();
    live.holds("a.md", "one");
    live.holds("b.md", "two");
    live.faults.plant(
        Point::Beside,
        "b",
        Fault::Io(std::io::ErrorKind::StorageFull),
    );
    assert_eq!(running.stop(), ["b"]);
    assert!(live.read("a.md").unwrap().contains("NOT LIVE since"));
    assert_eq!(running.stop(), ["b"], "a second stop changes nothing");
    assert!(running.told_a_page(), "a got its stop text");
}

#[test]
fn a_drop_after_a_stop_writes_nothing_again() {
    let live = Folder::new();
    live.template("a", "one\n");
    let running = live.start();
    live.holds("a.md", "one");
    running.stop();
    let stopped = live.read("a.md").unwrap();
    live.clock.pass(60);

    drop(running);

    assert_eq!(live.read("a.md").unwrap(), stopped);
}

// Windows does not move a folder that a program watches.
#[cfg(unix)]
#[test]
fn a_stop_of_a_moved_folder_names_the_pages_that_got_no_stop_text() {
    let live = Folder::new();
    live.template("a", "one\n");
    live.template("b", "two\n");
    let running = live.start();
    live.holds("a.md", "one");
    live.holds("b.md", "two");
    let old = live.folder.path().to_owned();
    let moved = old.with_file_name("moved");
    fs::rename(&old, &moved).unwrap();
    assert!(running.look_now(LIMIT));

    assert_eq!(running.stop(), ["a", "b"]);
    assert!(!running.told_a_page());
    assert!(!fs::read_to_string(moved.join("a.md"))
        .unwrap()
        .contains("NOT LIVE"));
}

#[test]
fn a_stop_names_an_old_page_with_no_record_and_no_file_of_a_person() {
    let live = Folder::new();
    live.template("a", "page a\n");
    live.template("team", "page team\n");
    let running = live.start();
    live.holds("a.md", "page a");
    live.holds("team.md", "page team");
    running.stop();
    drop(running);
    let Folder { world, folder, .. } = live;
    let old = folder.path().to_owned();
    drop(folder);
    fs::rename(&old, old.with_file_name("moved")).unwrap();
    let live = Folder::at(world, "moved");
    // A page is read-only, so the person puts a new file in its place.
    fs::remove_file(live.path("team.md")).unwrap();
    live.put("team.md", "my own notes\n");

    let running = live.start();
    until("not each page is refused", || {
        (running.status().refused.len() == 2).then_some(())
    });

    assert_eq!(running.stop(), ["a"]);
    assert!(!running.told_a_page(), "no page got the stop text");
}

/// A record says that `mds` once wrote the page. The file of a person at its name never
/// said that it is current.
#[test]
fn a_stop_does_not_name_a_file_of_a_person_at_the_name_of_a_recorded_page() {
    let live = Folder::new();
    live.template("team", "page team\n");
    let running = live.start();
    live.holds("team.md", "page team");
    running.stop();
    drop(running);
    // A page is read-only, so the person puts a new file in its place.
    fs::remove_file(live.path("team.md")).unwrap();
    live.put("team.md", "my own notes\n");

    let running = live.start();
    until("the page is not refused", || {
        (running.status().refused.len() == 1).then_some(())
    });

    assert_eq!(running.stop(), Vec::<String>::new());
    assert!(!running.told_a_page());
}

#[test]
fn a_name_that_can_not_be_a_page_is_refused_with_its_reason() {
    let good = ["a b", "ops/LIVE", "x.y_z-1", "ünï", "console", "lpt"];
    let bad = [
        ("a:b", "letters, digits"),
        ("a\tb", "letters, digits"),
        (".hidden", "begins with `.`"),
        ("ops/.hidden", "begins with `.`"),
        ("trail ", "ends with a space"),
        ("dot./x", "ends with a space"),
        ("CON", "device"),
        ("com1.old", "device"),
        ("ops/nul /x", "ends with a space"),
        ("aux .x", "device"),
        ("LIVE", "for the page `LIVE.md`"),
        ("live", "for the page `LIVE.md`"),
        ("_templates/x", "folder of the templates"),
        ("Node", "only in capitals"),
        ("node", "only in capitals"),
    ];
    let all: Vec<&str> = good
        .iter()
        .copied()
        .chain(bad.map(|(name, _)| name))
        .collect();
    let (pages, refused) = select(names(&all), &BTreeSet::new());
    let mut want = names(&good);
    want.sort();
    assert_eq!(pages, want);
    for (name, why) in bad {
        let found = refused.iter().find(|(refused, _)| refused == name);
        assert!(
            found.is_some_and(|(_, said)| said.contains(why)),
            "{name}: {found:?}"
        );
    }
    assert_eq!(refused.len(), bad.len());
}

#[test]
fn over_the_limit_of_pages_the_known_pages_stay_and_each_other_one_is_named() {
    let all: Vec<String> = (0..2001).map(|n| format!("p{n:05}")).collect();
    let known = BTreeSet::from(["p02000".to_owned()]);
    let (pages, refused) = select(all, &known);
    assert_eq!(pages.len(), 2000);
    assert!(pages.contains(&"p02000".to_owned()));
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].0, "p01999");
    assert!(refused[0].1.contains("more templates"), "{}", refused[0].1);
}

#[cfg(unix)]
#[test]
fn a_link_below_the_templates_is_named_and_not_followed() {
    use std::os::unix::fs::symlink;

    let live = Folder::new();
    live.template("a", "one\n");
    let outside = live.world.path("outside");
    fs::write(outside.join("secret.mds"), "secret\n").unwrap();
    symlink(&outside, live.path("_templates/linked")).unwrap();
    symlink(outside.join("secret.mds"), live.path("_templates/s.mds")).unwrap();
    let running = live.start();
    live.holds("a.md", "one");
    assert!(running.settle(LIMIT));
    let status = running.status();
    assert_eq!(status.pages.len(), 1);
    let refused: Vec<&str> = status
        .refused
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(refused, ["linked", "s.mds"]);
    assert!(status.refused.iter().all(|(_, why)| why.contains("link")));
    assert!(!live.exists("s.md") && !live.exists("linked"));
}

#[test]
fn a_folder_of_templates_that_is_too_deep_is_named_and_no_known_page_goes() {
    let live = Folder::new();
    let folders = |count: usize| "d/".repeat(count);
    let (inside, over) = (folders(MAX_DEPTH), folders(MAX_DEPTH + 1));
    live.template(&format!("{inside}a"), "inside\n");
    live.template(&format!("{over}b"), "over\n");
    let known = BTreeSet::from([format!("{over}b"), "gone".to_owned()]);
    let found = scan(live.folder.path(), &known);
    let pages: Vec<&str> = found.pages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(pages, [format!("{inside}a"), format!("{over}b")]);
    assert!(!found.complete);
    assert!(found.limit.unwrap().contains("too deep"));
}

#[test]
fn an_ignore_file_of_a_person_stays_and_status_names_the_lines_to_add() {
    let live = Folder::new();
    live.template("a", "one\n");
    live.put(".ignore", "!/a.md\n*.log\n");
    let running = live.start();
    live.holds("a.md", "one");
    assert_eq!(running.status().add_to_ignore, ["/_templates/"]);
    running.stop();
    assert_eq!(live.read(".ignore").unwrap(), "!/a.md\n*.log\n");
}

#[test]
fn an_ignore_file_that_we_wrote_and_a_person_changed_is_theirs() {
    let live = Folder::new();
    live.template("a", "one\n");
    let running = live.start();
    live.holds("a.md", "one");
    live.put(".ignore", "mine\n");
    running.stop();
    assert_eq!(live.read(".ignore").unwrap(), "mine\n");
}

#[test]
fn live_md_is_written_one_time() {
    let live = Folder::new();
    live.template("a", "one\n");
    live.start().stop();
    assert!(live.exists("LIVE.md"));
    live.put("LIVE.md", "my own words\n");
    live.start().stop();
    assert_eq!(live.read("LIVE.md").unwrap(), "my own words\n");
    fs::remove_file(live.path("LIVE.md")).unwrap();
    live.start().stop();
    assert!(
        !live.exists("LIVE.md"),
        "a deleted LIVE.md is not made again"
    );

    let other = Folder::new();
    other.put("LIVE.md", "there before\n");
    other.start().stop();
    assert_eq!(other.read("LIVE.md").unwrap(), "there before\n");
}

#[test]
fn a_folder_that_is_made_again_gets_its_live_md() {
    let live = Folder::new();
    live.template("a", "one\n");
    live.start().stop();
    assert!(live.exists("LIVE.md"));
    let Folder { world, folder, .. } = live;
    fs::remove_dir_all(folder.path()).unwrap();
    drop(folder);

    let live = Folder::at(world, "notes");
    live.template("a", "one\n");
    live.start().stop();
    assert!(live.exists("LIVE.md"), "the new folder has no LIVE.md");
}

#[test]
fn a_second_start_of_a_folder_is_refused_and_changes_nothing() {
    let live = Folder::new();
    live.template("a", "one\n");
    let running = live.start();
    let page = live.holds("a.md", "one");
    let second = live.try_start(live.setup());
    assert!(
        matches!(second, Err(FolderError::State(StateError::Held { .. }))),
        "{second:?}"
    );
    drop(second);
    assert_eq!(live.read("a.md").unwrap(), page);
    assert!(live.exists(".ignore"), "the refused start removes nothing");
    running.stop();
    drop(running);
    live.start().stop();
}

#[test]
fn an_exclude_file_that_can_not_be_written_stops_the_start_and_no_page_exists() {
    let live = Folder::in_repository();
    live.template("a", "one\n");
    let exclude = live.world.temp.path().join("repo/.git/info/exclude");
    fs::remove_file(&exclude).unwrap();
    fs::create_dir(&exclude).unwrap();
    let refused = live.try_start(live.setup());
    assert!(matches!(refused, Err(FolderError::Git(_))), "{refused:?}");
    for file in ["a.md", ".ignore", "LIVE.md"] {
        assert!(!live.exists(file), "{file}");
    }
    fs::remove_dir(&exclude).unwrap();
    let running = live.start();
    live.holds("a.md", "one");
    running.stop();
}

#[test]
fn git_reports_only_live_md_and_the_templates_during_a_run_and_after_the_stop() {
    let live = Folder::in_repository();
    live.template("a", "one\n");
    live.template("ops/b", "two\n");
    let repo = live.world.temp.path().join("repo");
    let new = [
        "?? notes/LIVE.md",
        "?? notes/_templates/a.mds",
        "?? notes/_templates/ops/b.mds",
    ];
    let running = live.start();
    live.holds("a.md", "one");
    live.holds("ops/b.md", "two");
    assert_eq!(status(&live.home(), &repo), new);
    running.stop();
    live.holds("a.md", "NOT LIVE");
    assert_eq!(status(&live.home(), &repo), new);
}

#[test]
fn a_template_that_was_deleted_while_nothing_ran_loses_its_page_at_the_start() {
    let live = Folder::new();
    live.template("a", "one\n");
    live.template("b", "two\n");
    live.template("list", "---\nask:\n  n: [x, y]\n---\nanswer {{ask.n}}\n");
    let running = live.start();
    live.holds("b.md", "two");
    live.holds("list/n-x.md", "answer x");
    running.stop();
    drop(running);
    fs::remove_file(live.path("_templates/b.mds")).unwrap();
    // With no look in time, only the start can remove the page.
    let mut setup = live.setup();
    setup.watchers = None;
    setup.look_every = Duration::from_secs(3600);
    let running = live.start_with(setup);
    live.gone("b.md");
    assert!(running.settle(LIMIT));
    assert!(live.exists("a.md") && live.exists("list/n-x.md") && live.exists("list/n-y.md"));
    running.stop();
}

/// The first `mds` block of the text `guide`.
fn example(guide: &str) -> &str {
    let (_, rest) = guide.split_once("```mds\n").unwrap();
    rest.split_once("\n```").unwrap().0
}

#[test]
fn the_example_of_live_md_compiles_and_shows_the_supported_versions() {
    let live = Folder::new();
    live.start().stop();
    let template = example(&live.read("LIVE.md").unwrap()).to_owned();
    let release = |name: &str, lts: bool, eol: bool| {
        serde_json::json!({"name": name, "isLts": lts, "isEol": eol,
            "eolFrom": "2030-01-01", "latest": {"name": format!("{name}.1.0")}})
    };
    let body = serde_json::json!({"result": {"releases": [
        release("90", true, false), release("91", false, false), release("80", true, true),
    ]}});
    let server = Server::replying(reply(
        "200 OK",
        &[("Content-Type", "application/json")],
        &body.to_string(),
    ));
    let url = "https://endoflife.date/api/v1/products/nodejs";
    assert!(template.contains(url));
    let template = template.replace(url, &server.url("/nodejs"));
    let world = World::new();
    let mut values = Live::open(&world, "example", &Hands::new());
    values.allow(&template);
    let text = values.compile("node", &template).unwrap();
    assert_eq!(
        text,
        "# Node.js\n\n- Node 90: newest version 90.1.0, security fixes until 2030-01-01"
    );
}

#[test]
fn a_template_that_uses_a_live_page_is_refused_and_names_it() {
    let live = Folder::new();
    let page = "---\ntype: rule\n---\nan ordinary rule\n";
    live.put("rules/r.md", page);
    live.template("data", "made\n");
    live.template("ops/deploy", "deploy\n");
    live.template("plain", "@import \"../rules/r.md\" as r\n\n{{r.body}}\n");
    let collection = |folder: &str| {
        format!("---\ndata: {{rules: {{pages: {folder}}}}}\n---\n@for rule in rules:\n{{{{rule.body}}}}\n@end\n")
    };
    live.template("listed", &collection("../rules"));
    live.template("imports", "@import \"../data.md\" as d\n\n{{d.body}}\n");
    live.template("holds", &collection("../ops"));
    let running = live.start();
    live.holds("plain.md", "an ordinary rule");
    live.holds("listed.md", "an ordinary rule");
    let one = error_of(&running, "imports", "is a live page");
    assert!(one.contains("`data.md`"), "{one}");
    let two = error_of(&running, "holds", "is a live page");
    assert!(two.contains("`ops/deploy.md`"), "{two}");
    live.holds("imports.md", "No answer now");
    let imports = live.read("imports.md").unwrap();
    assert!(imports.lines().all(|line| line != "made"), "{imports}");
    running.stop();
}

// ── A removal in a folder that runs ─────────────────────────────────────────

/// A live folder in a repository that runs, with the pages `other` and `team`.
fn a_team_that_runs() -> (Folder, Running) {
    let live = Folder::in_repository();
    live.template("other", "other\n");
    live.template("team", "my own words\n");
    let running = live.start();
    live.holds("other.md", "other");
    live.holds("team.md", "my own words");
    (live, running)
}

/// `mv <from> <to>` in the live folder, also over a page, which is read-only.
fn move_over(live: &Folder, from: &str, to: &str) {
    #[cfg(windows)]
    fs::remove_file(live.path(to)).unwrap();
    fs::rename(live.path(from), live.path(to)).unwrap();
}

/// Let the hold of a look end, wait until the writer has no record of `page`, and let two
/// more looks pass.
#[track_caller]
fn until_forgotten(live: &Folder, running: &Running, page: &str) {
    let recorded = || {
        let files = live.world.state_files().into_iter();
        files
            .filter(|file| {
                file.parent()
                    .is_some_and(|folder| folder.ends_with("pages"))
            })
            .filter_map(|file| fs::read(file).ok())
            .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .any(|record| record["page"] == page)
    };
    until(&format!("the record of {page} stays"), || {
        // The hold of a file that went ends by the clock of the test.
        live.clock.pass(2);
        assert!(running.look_now(LIMIT));
        (!recorded()).then_some(())
    });
    assert!(running.look_now(LIMIT) && running.look_now(LIMIT));
}

/// Wait until Git reports exactly `lines` of the repository of the live folder.
#[track_caller]
fn until_reported(live: &Folder, lines: &[&str]) {
    let repo = live.world.temp.path().join("repo");
    let end = Instant::now() + LIMIT;
    while status(&live.home(), &repo) != lines {
        assert!(Instant::now() < end, "{:?}", status(&live.home(), &repo));
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn kept_texts(live: &Folder) -> Vec<String> {
    let kept = kept_edits(&live.folder).unwrap().into_iter();
    kept.map(|edit| fs::read_to_string(edit.file).unwrap())
        .collect()
}

#[test]
fn a_template_that_a_person_moves_to_the_name_of_its_page_stays() {
    let (live, running) = a_team_that_runs();
    move_over(&live, "_templates/team.mds", "team.md");
    until_forgotten(&live, &running, "team");
    assert_eq!(live.read("team.md").as_deref(), Some("my own words\n"));
    assert_eq!(kept_texts(&live), [""; 0]);
    until_reported(
        &live,
        &[
            "?? notes/LIVE.md",
            "?? notes/_templates/other.mds",
            "?? notes/team.md",
        ],
    );
    running.stop();
}

#[test]
fn a_file_with_the_last_line_is_kept_and_removed_with_its_template() {
    let (live, running) = a_team_that_runs();
    let mine = text("team", "mine");
    fs::remove_file(live.path("_templates/team.mds")).unwrap();
    fs::remove_file(live.path("team.md")).unwrap();
    live.put("team.md", &mine);
    until_forgotten(&live, &running, "team");
    assert!(!live.exists("team.md"));
    assert_eq!(kept_texts(&live), [mine]);
    running.stop();
}

#[test]
fn a_file_that_a_person_gave_to_git_stays_and_leaves_the_block() {
    let (live, running) = a_team_that_runs();
    let repo = live.world.temp.path().join("repo");
    move_over(&live, "_templates/team.mds", "team.md");
    git(&live.home(), &repo, &["add", "-f", "notes/team.md"]);
    until_forgotten(&live, &running, "team");
    assert_eq!(live.read("team.md").as_deref(), Some("my own words\n"));
    assert_eq!(kept_texts(&live), [""; 0]);
    let exclude = repo.join(".git/info/exclude");
    until("the block keeps the name of the file", || {
        let block = fs::read_to_string(&exclude).ok()?;
        (block.contains("other.md") && !block.contains("team.md")).then_some(())
    });
    running.stop();
}

#[test]
fn a_template_that_goes_with_no_other_change_takes_its_page() {
    let (live, running) = a_team_that_runs();
    fs::remove_file(live.path("_templates/team.mds")).unwrap();
    until_forgotten(&live, &running, "team");
    assert!(!live.exists("team.md"));
    assert_eq!(kept_texts(&live), [""; 0]);
    until_reported(
        &live,
        &["?? notes/LIVE.md", "?? notes/_templates/other.mds"],
    );
    running.stop();
}

#[test]
fn a_page_with_no_record_is_refused_and_git_does_not_report_it() {
    let live = InGit::new();
    // As a move or a copy of the folder leaves it.
    fs::write(live.pages.path("node.md"), node("old")).unwrap();
    assert_eq!(live.status(), ["?? node.md"]);
    let asking = live.asking();
    asking.writer.set_pages(&[spec("node", "node")]);
    asking.writer.prepare().unwrap();
    live.until_status(&[]);
    let why = asking.put("node", &node("new")).unwrap_err();
    assert!(why.contains("no record"), "{why}");
    // The names go to Git again with the next page.
    asking.put("other", &text("other", "one")).unwrap();
    assert!(live.status().is_empty(), "{:?}", live.status());
    assert_eq!(live.pages.file("node.md"), node("old"));
}

#[test]
fn a_write_does_not_take_a_template_that_was_moved_to_the_name_of_its_page() {
    let pages = Pages::new();
    let template = pages.path("_templates/node.mds");
    fs::create_dir_all(template.parent().unwrap()).unwrap();
    fs::write(&template, "my own words\n").unwrap();
    let writer = pages.writer();
    put(&writer, "node", &node("1"));
    fs::remove_file(pages.path("node.md")).unwrap();

    // While the template is there, a text with no last line is an edit of the page.
    fs::write(pages.path("node.md"), "an edit\n").unwrap();
    put(&writer, "node", &node("2"));
    assert_eq!(pages.kept(), ["an edit\n"]);

    fs::remove_file(pages.path("node.md")).unwrap();
    fs::rename(&template, pages.path("node.md")).unwrap();
    let why = why(writer.write("node", &node("3")));
    assert!(why.contains("did not write"), "{why}");
    assert_eq!(pages.file("node.md"), "my own words\n");
    assert_eq!(pages.kept(), ["an edit\n"]);
}

// ── A folder that lost its records ──────────────────────────────────────────

#[test]
fn after_a_move_of_the_folder_a_page_says_that_mds_has_no_record_of_it() {
    let live = Folder::new();
    for name in ["a", "b", "c"] {
        live.template(name, &format!("page {name}\n"));
    }
    let running = live.start();
    for name in ["a", "b", "c"] {
        live.holds(&format!("{name}.md"), &format!("page {name}"));
    }
    running.stop();
    drop(running);
    let Folder { world, folder, .. } = live;
    let old = folder.path().to_owned();
    drop(folder);
    fs::rename(&old, old.with_file_name("moved")).unwrap();
    let live = Folder::at(world, "moved");
    let kept = live.read("a.md").unwrap();
    fs::remove_file(live.path("c.md")).unwrap();
    live.put("c.md", "my own notes\n");

    let running = live.start();
    let refused = until("not each page is refused", || {
        let refused = running.status().refused;
        (refused.len() == 3).then_some(refused)
    });
    let why = |page: &str| {
        let found = refused.iter().find(|(name, _)| name == page);
        found.map(|(_, why)| why.clone()).unwrap()
    };
    let no_record = "the file looks like a live page, but mds has no record of it. \
                     Delete the file, and mds makes it again";
    assert_eq!(why("a"), no_record);
    assert_eq!(why("b"), no_record);
    assert!(why("c").contains("did not write"), "{}", why("c"));
    assert_eq!(live.read("a.md").unwrap(), kept, "the file stays");

    fs::remove_file(live.path("a.md")).unwrap();
    // The refusal goes a moment after the file is there.
    until("a.md is not made again, or is still refused", || {
        // The next try of the page comes by the clock of the test.
        live.clock.pass(5);
        assert!(running.look_now(LIMIT));
        let made = live.read("a.md")?;
        let refused = running.status().refused.into_iter();
        let left: Vec<String> = refused.map(|(page, _)| page).collect();
        let new = made.contains("page a") && !made.contains("NOT LIVE");
        (new && left == ["b", "c"]).then_some(())
    });
    assert_eq!(live.read("c.md").as_deref(), Some("my own notes\n"));
    running.stop();
}

// ── A folder of templates that can not be read ──────────────────────────────

/// A folder with no rights, which are given back also when the test fails.
#[cfg(unix)]
struct Closed(PathBuf);

#[cfg(unix)]
impl Closed {
    fn new(folder: PathBuf) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).unwrap();
        Self(folder)
    }
}

#[cfg(unix)]
impl Drop for Closed {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
    }
}

/// Some looks, with the holds of the test clock over after each one.
#[cfg(unix)]
#[track_caller]
fn some_looks(live: &Folder, running: &Running) {
    for _ in 0..3 {
        live.clock.pass(2);
        assert!(running.look_now(LIMIT));
        assert!(running.settle(LIMIT));
    }
}

/// Wait until the page file says that it is current, or that it is not, with the holds of
/// the test clock over.
#[cfg(unix)]
#[track_caller]
fn until_current(live: &Folder, running: &Running, file: &str, current: bool) {
    until(&format!("{file} never said current: {current}"), || {
        live.clock.pass(2);
        assert!(running.look_now(LIMIT));
        let text = live.read(file)?;
        let says = text.contains("Confirmed on") && !text.contains("NOT LIVE");
        (says == current).then_some(())
    });
}

#[cfg(unix)]
#[test]
fn a_folder_of_templates_that_can_not_be_read_takes_no_page() {
    for (closed, unread) in [
        ("_templates", &["a.md", "ops/b.md"][..]),
        ("_templates/ops", &["ops/b.md"][..]),
    ] {
        let live = Folder::new();
        live.template("a", "one\n");
        live.template("ops/b", "two\n");
        let running = live.start();
        live.holds("a.md", "one");
        live.holds("ops/b.md", "two");
        {
            let _closed = Closed::new(live.path(closed));
            some_looks(&live, &running);
            for file in unread {
                until_current(&live, &running, file, false);
            }
        }
        for file in unread {
            until_current(&live, &running, file, true);
        }
        running.stop();
        drop(running);

        // And before a start.
        let running = {
            let _closed = Closed::new(live.path(closed));
            let running = live.start();
            some_looks(&live, &running);
            for file in unread {
                assert!(live.exists(file), "{closed}: {file} is gone");
                until_current(&live, &running, file, false);
            }
            running
        };
        for file in unread {
            until_current(&live, &running, file, true);
        }
        running.stop();
    }
}

#[cfg(unix)]
#[test]
fn a_template_that_is_deleted_in_a_scan_that_is_not_complete_takes_its_page() {
    let live = Folder::new();
    live.template("a", "one\n");
    live.template("ops/b", "two\n");
    let running = live.start();
    live.holds("a.md", "one");
    live.holds("ops/b.md", "two");
    let _closed = Closed::new(live.path("_templates/ops"));
    fs::remove_file(live.path("_templates/a.mds")).unwrap();
    until("a.md stays", || {
        live.clock.pass(2);
        assert!(running.look_now(LIMIT));
        (!live.exists("a.md")).then_some(())
    });
    assert!(live.exists("ops/b.md"));
    running.stop();
}
