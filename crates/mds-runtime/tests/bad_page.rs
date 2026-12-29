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

#[test]
fn a_compile_with_no_note_is_not_made() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    plain(&site, &["a"]);
    let (publisher, holds) = start_held(&site, &["a"], &["a"]);
    let folder = notes(&world)[0].parent().unwrap().to_owned();
    holds[0].open();
    settle(&publisher);
    fs::remove_dir(&folder).unwrap();
    fs::write(&folder, "").unwrap();

    site.template("a", "another text\n");
    publisher.files_changed(vec![site.path("_templates/a.mds")]);
    settle(&publisher);
    pass(&site, &publisher, 1);

    site.writer.wait_for("a", "mds::io");
    assert_eq!(site.checks.of("a"), 1);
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
