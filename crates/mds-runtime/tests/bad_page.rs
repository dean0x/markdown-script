//! A page that panics, or whose compile ends the whole program, harms no other page.
//!
//! A test plays the end of the program: it holds the compiles, takes their notes,
//! stops the publisher and puts the notes back.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use mds_runtime::publisher::{PageSpec, Permits, Publisher};
use support::site::{pass, settle, Held, Site, LIMIT};
use support::World;

/// A page whose text is the value of `d.json`.
const LOCAL: &str = "---\ndata: {d: ./d.json}\n---\n{{d.n}}\n";
const STOPPED: &str = "The program stopped while it made this page";

/// The note files of each folder, by their names.
fn notes(world: &World) -> Vec<PathBuf> {
    world
        .state_files()
        .into_iter()
        .filter(|file| file.parent().and_then(Path::file_name) == Some("notes".as_ref()))
        .collect()
}

/// Wait until there are `number` notes: the publisher removes a note after the compile.
fn wait_for_notes(world: &World, number: usize) {
    let end = Instant::now() + LIMIT;
    while notes(world).len() != number {
        assert!(Instant::now() < end, "no {number} notes in time");
        thread::sleep(Duration::from_millis(2));
    }
}

/// End `publisher` as a process that dies now does: its notes stay. Returns them.
fn die(world: &World, publisher: Publisher) -> Vec<PathBuf> {
    let left = notes(world);
    let aside = world.temp.path().join("aside");
    fs::create_dir_all(&aside).unwrap();
    for (number, note) in left.iter().enumerate() {
        // A copy keeps who may read the file.
        fs::copy(note, aside.join(number.to_string())).unwrap();
    }
    publisher.stop();
    for (number, note) in left.iter().enumerate() {
        fs::rename(aside.join(number.to_string()), note).unwrap();
    }
    left
}

/// The note in `left` that names `page`.
fn note_of<'a>(left: &'a [PathBuf], page: &str) -> &'a Path {
    let named = format!("\"page\":\"{page}\"");
    left.iter()
        .find(|note| fs::read_to_string(note).unwrap().contains(&named))
        .unwrap_or_else(|| panic!("no note of {page}"))
}

fn plain(site: &Site, pages: &[&str]) {
    for page in pages {
        site.template(page, &format!("text of {page}\n"));
    }
}

/// Start `pages`, and hold the first compile of each of `held`.
fn start_held(site: &Site, pages: &[&str], held: &[&str]) -> (Publisher, Vec<Held>) {
    let holds: Vec<Held> = held.iter().map(|page| site.checks.hold(page)).collect();
    let publisher = site.start(pages);
    for hold in &holds {
        hold.entered();
    }
    (publisher, holds)
}

fn error_of(publisher: &Publisher, page: &str) -> String {
    let snapshot = publisher.published().snapshot();
    snapshot.page(page).unwrap().error.clone().unwrap()
}

#[test]
fn a_note_is_on_disk_only_while_a_page_compiles() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    plain(&site, &["a"]);
    let (publisher, holds) = start_held(&site, &["a"], &["a"]);
    assert_eq!(notes(&world).len(), 1);

    holds[0].open();
    settle(&publisher);

    assert_eq!(notes(&world), Vec::<PathBuf>::new());
}

#[test]
fn a_stop_leaves_no_note_of_a_compile_that_runs() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    plain(&site, &["a"]);
    let (publisher, _holds) = start_held(&site, &["a"], &["a"]);

    publisher.stop();

    assert_eq!(notes(&world), Vec::<PathBuf>::new());
}

/// A folder of notes that a test breaks and mends: a file takes its place, and the same
/// folder comes back, as a full disk goes.
struct NotesFolder(PathBuf);

impl NotesFolder {
    fn away(&self) -> PathBuf {
        self.0.with_extension("away")
    }

    fn break_it(&self) {
        fs::rename(&self.0, self.away()).unwrap();
        fs::write(&self.0, "").unwrap();
    }

    fn mend(&self) {
        fs::remove_file(&self.0).unwrap();
        fs::rename(self.away(), &self.0).unwrap();
    }
}

/// Start `pages`, and give the folder of their notes once they are made.
fn start_with_notes(world: &World, site: &Site, pages: &[&str]) -> (Publisher, NotesFolder) {
    let (publisher, holds) = start_held(site, pages, &pages[..1]);
    let folder = NotesFolder(notes(world)[0].parent().unwrap().to_owned());
    holds[0].open();
    settle(&publisher);
    (publisher, folder)
}

/// Write the template of `page`, and tell the publisher.
fn change(site: &Site, publisher: &Publisher, page: &str, text: &str) {
    site.template(page, text);
    publisher.files_changed(vec![site.path(&format!("_templates/{page}.mds"))]);
    settle(publisher);
}

#[test]
fn a_page_whose_compile_can_not_start_keeps_its_text_and_is_made_later() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    plain(&site, &["a"]);
    let (publisher, folder) = start_with_notes(&world, &site, &["a"]);
    let first = site.writer.file("a").unwrap();
    folder.break_it();

    change(&site, &publisher, "a", "another text\n");

    assert_eq!(site.writer.file("a").unwrap(), first);
    let error = error_of(&publisher, "a");
    assert!(
        error.contains("the note of a compile can not be written; mds tries again"),
        "{error}"
    );
    assert_eq!(site.checks.of("a"), 1, "no compile with no note");

    folder.mend();
    // With no change of a file, the page is made after the wait.
    pass(&site, &publisher, 4);
    assert_eq!(site.writer.file("a").unwrap(), first);
    pass(&site, &publisher, 1);
    site.writer.wait_for("a", "another text");
    settle(&publisher);
    let snapshot = publisher.published().snapshot();
    assert_eq!(snapshot.page("a").unwrap().error, None);
}

#[test]
fn the_wait_for_a_compile_that_can_not_start_grows_to_five_minutes() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    plain(&site, &["a"]);
    let (publisher, folder) = start_with_notes(&world, &site, &["a"]);
    folder.break_it();
    change(&site, &publisher, "a", "two\n");
    // Each wait is two times the one before, at most 300 seconds.
    for wait in [5, 10, 20, 40, 80, 160] {
        pass(&site, &publisher, wait);
    }
    folder.mend();

    pass(&site, &publisher, 299);
    assert!(site.writer.file("a").unwrap().contains("text of a"));
    pass(&site, &publisher, 1);
    site.writer.wait_for("a", "two");
    settle(&publisher);

    // A compile that started ended the row of waits.
    folder.break_it();
    change(&site, &publisher, "a", "three\n");
    folder.mend();
    pass(&site, &publisher, 5);
    site.writer.wait_for("a", "three");
}

#[test]
fn a_change_of_a_file_tries_a_compile_that_could_not_start() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    plain(&site, &["a"]);
    let (publisher, folder) = start_with_notes(&world, &site, &["a"]);
    folder.break_it();
    change(&site, &publisher, "a", "another text\n");
    folder.mend();

    // Not a file of the page: it can be one that the new template reads.
    site.put("_templates/other.json", "{}");
    publisher.files_changed(vec![site.path("_templates/other.json")]);
    settle(&publisher);

    site.writer.wait_for("a", "another text");
}

#[test]
fn a_page_that_waited_is_made_with_the_files_of_the_new_try() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("a", LOCAL);
    site.put("_templates/d.json", r#"{"n": "one"}"#);
    let (publisher, folder) = start_with_notes(&world, &site, &["a"]);
    folder.break_it();
    change(&site, &publisher, "a", &format!("{LOCAL}again\n"));
    // The publisher is not told of this change.
    site.put("_templates/d.json", r#"{"n": "two"}"#);
    folder.mend();

    pass(&site, &publisher, 5);

    let text = site.writer.wait_for("a", "again");
    assert!(text.contains("two"), "{text}");
}

#[test]
fn a_page_that_decides_ends_at_its_end_while_its_compile_can_not_start() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template(
        "a",
        "---\ndata: {d: ./d.json}\n---\n@if d.n:\n{{d.n}}\n@end\n",
    );
    site.put("_templates/d.json", r#"{"n": "one"}"#);
    let (publisher, folder) = start_with_notes(&world, &site, &["a"]);
    site.writer
        .wait_for("a", "Valid until 2030-03-17T17:56:40Z");
    folder.break_it();

    pass(&site, &publisher, 8 * 60);
    assert!(site.writer.file("a").unwrap().contains("one"));
    pass(&site, &publisher, 2 * 60);

    site.writer.wait_for("a", "local files: not read again");
}

#[test]
fn a_page_that_does_not_decide_gets_no_new_day_while_its_compile_can_not_start() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    plain(&site, &["a"]);
    let (publisher, folder) = start_with_notes(&world, &site, &["a"]);
    let first = site.writer.wait_for("a", "Confirmed on 2030-03-17");
    folder.break_it();
    change(&site, &publisher, "a", "another text\n");

    pass(&site, &publisher, 30 * 3600);
    assert_eq!(site.writer.file("a").unwrap(), first);

    folder.mend();
    pass(&site, &publisher, 5 * 60);
    let text = site.writer.wait_for("a", "another text");
    assert!(text.contains("Confirmed on 2030-03-18"), "{text}");
}

#[test]
fn an_error_that_a_page_has_not_said_stays_while_its_compile_can_not_start() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    plain(&site, &["a"]);
    let (publisher, folder) = start_with_notes(&world, &site, &["a"]);
    change(&site, &publisher, "a", "{{ no_such }}\n");
    folder.break_it();
    change(&site, &publisher, "a", "another text\n");

    pass(&site, &publisher, 1);

    let text = site.writer.wait_for("a", "has an error");
    assert!(!text.contains("mds::io"), "{text}");
    let error = error_of(&publisher, "a");
    assert!(error.contains("no_such"), "{error}");
}

#[test]
fn a_page_that_panics_gets_an_error_page_and_the_other_folder_goes_on() {
    let world = World::new();
    let permits = Permits::new();
    let (docs, other) = (Site::new(&world, "docs"), Site::new(&world, "other"));
    plain(&docs, &["a", "b"]);
    plain(&other, &["c"]);
    docs.checks.panic_on("a");

    let publisher = docs.start_with(&permits, &["a", "b"]);
    let beside = other.start_with(&permits, &["c"]);

    docs.writer.wait_for("a", "mds::internal");
    docs.writer.wait_for("b", "text of b");
    other.writer.wait_for("c", "text of c");
    settle(&publisher);
    settle(&beside);
    assert!(error_of(&publisher, "a").contains("internal error"));
    assert_eq!(notes(&world), Vec::<PathBuf>::new());
}

#[test]
fn a_start_after_a_compile_that_ended_the_program_skips_that_page() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("a", LOCAL);
    site.put("_templates/d.json", r#"{"n": "one"}"#);
    plain(&site, &["b"]);
    let publisher = site.start(&["a", "b"]);
    site.writer.wait_for("a", "one");
    settle(&publisher);
    let hold = site.checks.hold("a");
    site.put("_templates/d.json", r#"{"n": "two"}"#);
    publisher.files_changed(vec![site.path("_templates/d.json")]);
    hold.entered();
    assert_eq!(die(&world, publisher).len(), 1);

    let again = site.after_a_crash();
    let publisher = again.start(&["a", "b"]);
    again.writer.wait_for("a", STOPPED);
    again.writer.wait_for("b", "text of b");
    settle(&publisher);
    assert!(error_of(&publisher, "a").contains(STOPPED));
    // Another file is not a file of the page.
    again.template("b", "new text of b\n");
    publisher.files_changed(vec![again.path("_templates/b.mds")]);
    again.writer.wait_for("b", "new text");
    settle(&publisher);
    assert_eq!(again.checks.of("a"), 0);

    // A file that its last good compile read is one.
    again.put("_templates/d.json", r#"{"n": "three"}"#);
    publisher.files_changed(vec![again.path("_templates/d.json")]);

    again.writer.wait_for("a", "three");
    settle(&publisher);
    assert_eq!(notes(&world), Vec::<PathBuf>::new());
}

#[test]
fn a_blocked_page_stays_blocked_at_the_next_start_and_a_change_before_it_frees_it() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    plain(&site, &["a"]);
    let (publisher, _holds) = start_held(&site, &["a"], &["a"]);
    die(&world, publisher);
    let again = site.after_a_crash();
    let publisher = again.start(&["a"]);
    again.writer.wait_for("a", STOPPED);
    publisher.stop();

    let third = site.after_a_crash();
    let publisher = third.start(&["a"]);
    settle(&publisher);
    assert_eq!(third.checks.of("a"), 0);
    publisher.stop();

    third.template("a", "changed while nothing ran\n");
    let fourth = site.after_a_crash();
    let publisher = fourth.start(&["a"]);
    fourth.writer.wait_for("a", "changed while nothing ran");
    settle(&publisher);
    assert_eq!(notes(&world), Vec::<PathBuf>::new());
}

#[test]
fn a_blocked_page_with_another_template_is_compiled() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    plain(&site, &["a", "w"]);
    let (publisher, _holds) = start_held(&site, &["a"], &["a"]);
    die(&world, publisher);
    let again = site.after_a_crash();
    let publisher = again.start(&["a"]);
    again.writer.wait_for("a", STOPPED);

    publisher.set_pages(vec![PageSpec {
        name: "a".to_owned(),
        template: "_templates/w.mds".to_owned(),
    }]);

    again.writer.wait_for("a", "text of w");
}

#[test]
fn pages_that_ran_together_are_compiled_alone_and_before_the_others() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    plain(&site, &["a", "b", "c", "d"]);
    let (publisher, _holds) = start_held(&site, &["a", "b", "c", "d"], &["a", "b", "c"]);
    assert_eq!(die(&world, publisher).len(), 3);

    let again = site.after_a_crash();
    let publisher = again.start(&["d", "c", "b", "a"]);
    settle(&publisher);

    assert_eq!(again.checks.began(), ["a", "b", "c", "d"]);
    assert_eq!(again.checks.beside(), [1, 1, 1, 1]);
    assert_eq!(notes(&world), Vec::<PathBuf>::new());
    again.writer.wait_for("a", "text of a");
}

#[test]
fn a_program_that_dies_again_knows_the_page() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    plain(&site, &["a", "b", "c", "d"]);
    let (publisher, _holds) = start_held(&site, &["a", "b", "c", "d"], &["a", "b", "c"]);
    die(&world, publisher);
    let again = site.after_a_crash();
    let (publisher, _second) = start_held(&again, &["a", "b", "c", "d"], &["b"]);
    assert_eq!(again.checks.began(), ["a", "b"]);
    // The note of `a` goes; `b` has the one of its compile and the one of before, as `c`.
    wait_for_notes(&world, 3);
    die(&world, publisher);

    let third = site.after_a_crash();
    let publisher = third.start(&["a", "b", "c", "d"]);
    third.writer.wait_for("b", STOPPED);
    settle(&publisher);

    assert_eq!(third.checks.of("b"), 0);
    // The other page that was not made yet is still compiled alone and first.
    assert_eq!(third.checks.began()[0], "c");
    third.writer.wait_for("c", "text of c");
    third.writer.wait_for("d", "text of d");
    assert_eq!(notes(&world).len(), 1, "the note of b stays");
}

#[test]
fn a_damaged_or_foreign_note_counts_as_none() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    plain(&site, &["a", "b", "c"]);
    let (publisher, _holds) = start_held(&site, &["a", "b", "c"], &["a", "b", "c"]);
    let left = die(&world, publisher);
    let (b, c) = (note_of(&left, "b"), note_of(&left, "c"));
    let newer = fs::read_to_string(b)
        .unwrap()
        .replace("\"version\":1", "\"version\":2");
    fs::write(b, newer).unwrap();
    let more = fs::read_to_string(c)
        .unwrap()
        .replace("\"version\":1", "\"version\":1,\"more\":true");
    fs::write(c, more).unwrap();

    let again = site.after_a_crash();
    let publisher = again.start(&["a", "b", "c"]);

    // One note counts, so its page is known to be the bad one.
    again.writer.wait_for("a", STOPPED);
    again.writer.wait_for("b", "text of b");
    again.writer.wait_for("c", "text of c");
    settle(&publisher);
}

#[test]
fn an_older_compile_that_ends_later_does_not_end_the_wait_for_a_new_one() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    let data = |word: &str| site.put("_templates/d.json", &format!(r#"{{"n": "{word}"}}"#));
    data("one");
    let deciding = "---\ndata:\n  d: ./d.json\n---\n@if d.n != \"\":\n{{d.n}}\n@end\n";
    site.template("a", deciding);
    let (publisher, folder) = start_with_notes(&world, &site, &["a"]);
    let held = site.checks.hold_after("a");
    data("two");
    publisher.files_changed(vec![site.path("_templates/d.json")]);
    held.entered();
    folder.break_it();
    // Nothing tells of this change. The clock reads the files again in a newer compile,
    // beside the older one.
    data("three");
    site.clock.pass(8 * 60);
    publisher.wake();
    let end = Instant::now() + LIMIT;
    let waits = |publisher: &Publisher| {
        let snapshot = publisher.published().snapshot();
        snapshot.page("a").is_some_and(|page| page.error.is_some())
    };
    while !waits(&publisher) {
        assert!(
            Instant::now() < end,
            "the new compile did not fail to start"
        );
        thread::sleep(Duration::from_millis(2));
    }
    held.open();
    settle(&publisher);
    folder.mend();

    pass(&site, &publisher, 5);

    site.writer.wait_for("a", "three");
}

/// A host can tell only the new file of a listed folder: it counts, as the folder was
/// listed. A file beside that folder does not.
#[test]
fn a_new_entry_of_a_listed_folder_that_a_host_tells_makes_the_page_again() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    fs::create_dir_all(site.path("rules")).unwrap();
    site.template(
        "a",
        "---\ndata: {rules: {pages: ../rules}}\n---\n\
         @for key, value in first(rules):\nfound\n@end\n",
    );
    let publisher = site.start(&["a"]);
    site.writer.wait_for("a", "has an error");
    settle(&publisher);
    let compiles = site.checks.of("a");

    site.put("beside.md", "not listed\n");
    publisher.files_changed(vec![site.path("beside.md")]);
    settle(&publisher);
    assert_eq!(site.checks.of("a"), compiles);

    site.put("rules/r.md", "---\ntype: rule\n---\nr\n");
    publisher.files_changed(vec![site.path("rules/r.md")]);
    site.writer.wait_for("a", "found");
}

/// A file that can not be read for a moment, or a full limit of the folder, can end with a
/// change of a file that the page did not read: each change tries such a page again.
#[cfg(unix)]
#[test]
fn a_page_with_a_read_error_is_tried_again_at_each_change() {
    use std::os::unix::fs::PermissionsExt as _;

    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("a", "---\ndata:\n  d: ./d.json\n---\nsaid {{d.n}}\n");
    site.put("_templates/d.json", r#"{"n": "one"}"#);
    let data = site.path("_templates/d.json");
    let mode = |mode| fs::set_permissions(&data, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o000);
    let publisher = site.start(&["a"]);
    site.writer.wait_for("a", "mds::io");
    settle(&publisher);

    mode(0o600);
    site.put("beside.md", "not read\n");
    publisher.files_changed(vec![site.path("beside.md")]);

    site.writer.wait_for("a", "said one");
}
