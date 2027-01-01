//! The life of a page: each event in a live folder that runs, and the page after it.
//!
//! Most tests switch the watch off and look on demand, so that nothing depends on the
//! speed of the system.

mod support;

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use mds::{list_sends_virtual_fs, AllowItem};
use mds_runtime::changes::{Heard, Watch, Watchers, Watching};
use mds_runtime::client::{self, AskLimits};
use mds_runtime::folder::{list_pages, scan, NotListed, Running, Setup};
use mds_runtime::publish::{Fault, Point};
use mds_runtime::repo::GitProgram;
use mds_runtime::snapshot::Files;
use mds_runtime::store::MAX_VALUES;
use mds_runtime::trust::{give, Grant, PersonAtTerminal};

use support::live::page;
use support::running::{until, Folder};
use support::site::{Checks, LIMIT};
use support::{git, reply, Gate, Server};

// ── What the tests share ────────────────────────────────────────────────────

/// A setup with the watch off, whose looks come only when a test asks.
fn still(folder: &Folder) -> Setup {
    let mut setup = folder.setup();
    setup.watchers = None;
    setup.look_every = Duration::from_secs(3600);
    setup
}

/// Look, and wait until what the look told is done.
#[track_caller]
fn looked(running: &Running) {
    assert!(running.look_now(LIMIT), "the look did not end");
    assert!(running.settle(LIMIT), "the publisher did not end");
}

/// A running folder with one page `node` that says `A`, at rest.
fn one_page() -> (Folder, Running) {
    let live = Folder::new();
    live.template("node", "A\n");
    let running = live.start_with(still(&live));
    live.holds("node.md", "A\n");
    looked(&running);
    (live, running)
}

fn whole(live: &Folder, file: &str) -> String {
    live.read(file).unwrap_or_default()
}

/// Write `text` over a page as a person does, whose editor replaces the file.
fn edit(live: &Folder, file: &str, text: &str) {
    fs::remove_file(live.path(file)).unwrap();
    live.put(file, text);
}

/// Give the yes to what `page` sends.
fn allow(live: &Folder, page: &str) {
    let files = Files::new(live.folder.path(), live.clock.clone());
    let entry = live.path(&format!("_templates/{page}.mds"));
    let seen = list_sends_virtual_fs(files.page(&entry).unwrap(), entry.to_str().unwrap(), None);
    let person = PersonAtTerminal::stated_by_the_caller();
    give(&live.folder, person, &seen.unwrap(), &[]).unwrap();
}

/// A template with the value of `server`, which stays good for one hour.
fn remote(server: &Server) -> String {
    let entry = format!("g: {{url: '{}', cache: 1h}}", server.url("/g"));
    page(&[entry], "id {{g.id}}")
}

// ── The sources ─────────────────────────────────────────────────────────────

#[test]
fn a_new_template_gets_its_page() {
    let (live, running) = one_page();
    live.template("ops/deploy", "deploy\n");
    looked(&running);
    live.holds("ops/deploy.md", "deploy\n");
    let names: Vec<String> = running
        .status()
        .pages
        .iter()
        .map(|p| p.name.clone())
        .collect();
    assert_eq!(names, ["node", "ops/deploy"]);
    let ignore = live.read(".ignore").unwrap();
    assert!(ignore.contains("!/ops/deploy.md"), "{ignore}");
}

#[test]
fn a_changed_template_gives_the_new_text() {
    let (live, running) = one_page();
    live.template("node", "B\n");
    looked(&running);
    live.holds("node.md", "B\n");
}

#[test]
fn a_half_saved_template_is_held_for_one_second() {
    let (live, running) = one_page();
    let before = whole(&live, "node.md");
    live.template("node", "");
    looked(&running);
    looked(&running);
    assert_eq!(whole(&live, "node.md"), before);
    live.template("node", "B\n");
    looked(&running);
    live.holds("node.md", "B\n");
}

#[test]
fn a_template_that_stays_empty_is_used_after_one_second() {
    let (live, running) = one_page();
    let before = whole(&live, "node.md");
    live.template("node", "");
    looked(&running);
    assert_eq!(whole(&live, "node.md"), before);
    live.clock.pass(1);
    looked(&running);
    until("the page keeps its old text", || {
        (whole(&live, "node.md") != before).then_some(())
    });
}

#[test]
fn a_template_with_an_error_gives_a_page_that_says_so() {
    let (live, running) = one_page();
    let before = whole(&live, "node.md");
    live.template("node", "@if nothing:\nB\n");
    looked(&running);
    assert_eq!(whole(&live, "node.md"), before);
    live.clock.pass(1);
    looked(&running);
    live.holds("node.md", "has an error");
    live.template("node", "C\n");
    looked(&running);
    live.holds("node.md", "C\n");
}

#[test]
fn a_renamed_template_moves_its_page() {
    let (live, running) = one_page();
    let templates = live.path("_templates");
    fs::rename(templates.join("node.mds"), templates.join("other.mds")).unwrap();
    looked(&running);
    live.clock.pass(1);
    looked(&running);
    live.holds("other.md", "A\n");
    live.gone("node.md");
}

#[test]
fn a_deleted_template_takes_its_page_after_one_second() {
    let (live, running) = one_page();
    let before = whole(&live, "node.md");
    fs::remove_file(live.path("_templates/node.mds")).unwrap();
    looked(&running);
    assert_eq!(whole(&live, "node.md"), before);
    live.clock.pass(1);
    looked(&running);
    live.gone("node.md");
    assert!(running.status().pages.is_empty());
}

#[test]
fn the_folder_of_templates_can_go_and_come_back() {
    let (live, running) = one_page();
    fs::remove_dir_all(live.path("_templates")).unwrap();
    looked(&running);
    live.clock.pass(1);
    looked(&running);
    live.gone("node.md");
    live.template("node", "B\n");
    looked(&running);
    live.holds("node.md", "B\n");
}

#[test]
fn an_import_and_a_data_file_outside_the_templates_change_the_page() {
    let live = Folder::new();
    live.put("shared.mds", "@define word():\none\n@end\n\n@export word\n");
    live.put("data.json", r#"{"n": "two"}"#);
    let template = "---\ndata:\n  d: ../data.json\n---\n@import \"../shared.mds\"\n\n\
                    {{word()}} {{d.n}}\n";
    live.template("node", template);
    let running = live.start_with(still(&live));
    live.holds("node.md", "one two");
    looked(&running);
    live.put(
        "shared.mds",
        "@define word():\nthree\n@end\n\n@export word\n",
    );
    looked(&running);
    live.holds("node.md", "three two");
    live.put("data.json", r#"{"n": "four"}"#);
    looked(&running);
    live.holds("node.md", "three four");
}

#[test]
fn a_file_that_a_template_asks_for_and_that_comes_later_makes_the_page() {
    let live = Folder::new();
    live.template("node", "@import \"../late.mds\"\n\n{{word()}}\n");
    let running = live.start_with(still(&live));
    live.holds("node.md", "has an error");
    looked(&running);
    live.put("late.mds", "@define word():\nripe\n@end\n\n@export word\n");
    looked(&running);
    live.holds("node.md", "ripe\n");
}

// ── The pages ───────────────────────────────────────────────────────────────

#[test]
fn a_deleted_page_is_back_at_the_next_look() {
    let (live, running) = one_page();
    fs::remove_file(live.path("node.md")).unwrap();
    looked(&running);
    live.holds("node.md", "A\n");
}

#[test]
fn an_edited_page_is_kept_and_written_again() {
    let (live, running) = one_page();
    edit(&live, "node.md", "mine\n");
    looked(&running);
    live.holds("node.md", "A\n");
    assert_eq!(running.status().kept.len(), 1);
}

#[test]
fn a_branch_that_tracks_the_page_keeps_its_file_and_the_way_back_makes_it_live() {
    let live = Folder::in_repository();
    let home = live.home();
    let repo = live.folder.path().parent().unwrap().to_owned();
    live.template("node", "A\n");
    let commit = |file: &str| {
        git::git(&home, &repo, &["add", "-f", file]);
        git::git(&home, &repo, &["commit", "-qm", "a file"]);
    };
    commit("notes/_templates/node.mds");
    let running = live.start_with(still(&live));
    live.holds("node.md", "A\n");
    git::git(&home, &repo, &["checkout", "-qb", "tracked"]);
    edit(&live, "node.md", "of the branch\n");
    commit("notes/node.md");
    looked(&running);
    looked(&running);
    assert_eq!(live.read("node.md").unwrap(), "of the branch\n");
    until("status does not name the page", || {
        let refused = running.status().refused;
        refused.iter().any(|(name, _)| name == "node").then_some(())
    });

    // The changed file of the branch is read one time.
    looked(&running);
    let reads = running.counts().reads;
    for _ in 0..3 {
        looked(&running);
    }
    assert_eq!(running.counts().reads, reads);

    git::git(&home, &repo, &["checkout", "-q", "main"]);
    looked(&running);
    live.holds("node.md", "A\n");
}

/// A folder in a repository whose Git tracks the written page `node`, and the number of
/// Git commands of the writer.
fn tracked_page() -> (Folder, Running, Arc<AtomicUsize>) {
    let live = Folder::in_repository();
    live.template("node", "A\n");
    let asked = Arc::new(AtomicUsize::new(0));
    let mut setup = still(&live);
    let (home, count) = (live.home(), Arc::clone(&asked));
    setup.writer.git = GitProgram::default().set_up(move |command: &mut Command| {
        count.fetch_add(1, Ordering::SeqCst);
        git::settings(command, &home);
    });
    let running = live.start_with(setup);
    live.holds("node.md", "A\n");
    let repo = live.folder.path().parent().unwrap().to_owned();
    git::git(&live.home(), &repo, &["add", "-f", "notes/node.md"]);
    git::git(&live.home(), &repo, &["commit", "-qm", "a file"]);
    looked(&running);
    (live, running, asked)
}

/// Git no longer tracks the page `node`.
fn untrack(live: &Folder) {
    let repo = live.folder.path().parent().unwrap().to_owned();
    let args = ["rm", "-q", "--cached", "notes/node.md"];
    git::git(&live.home(), &repo, &args);
}

#[track_caller]
fn wait_refused(running: &Running) {
    // A look tries what waits for the answer of Git.
    until("status does not name the page", || {
        looked(running);
        let refused = running.status().refused;
        refused.iter().any(|(name, _)| name == "node").then_some(())
    });
}

/// Ten looks, with time between them for what a look asks of Git.
fn looks_apart(running: &Running) {
    for _ in 0..10 {
        looked(running);
        thread::sleep(Duration::from_millis(150));
    }
}

#[test]
fn a_page_that_git_stops_to_track_is_written_at_the_next_look() {
    let (live, running, _) = tracked_page();
    live.template("node", "B\n");
    looked(&running);
    wait_refused(&running);
    assert!(live.read("node.md").unwrap().contains("A\n"));
    untrack(&live);
    looked(&running);
    live.holds("node.md", "B\n");
}

#[test]
fn a_removal_that_git_refuses_is_not_tried_at_each_look() {
    let (live, running, asked) = tracked_page();
    fs::remove_file(live.path("_templates/node.mds")).unwrap();
    looked(&running);
    live.clock.pass(1);
    looked(&running);
    wait_refused(&running);
    looks_apart(&running);
    let before = asked.load(Ordering::SeqCst);
    looks_apart(&running);
    assert_eq!(asked.load(Ordering::SeqCst), before);
    assert!(live.exists("node.md"));
    untrack(&live);
    // One look asks Git, and a later one has the answer.
    until("node.md stays", || {
        looked(&running);
        (!live.exists("node.md")).then_some(())
    });
}

#[test]
fn a_full_disk_keeps_the_old_page_until_a_write_works() {
    let (live, running) = one_page();
    let before = whole(&live, "node.md");
    live.faults
        .plant(Point::Beside, "node", Fault::Io(ErrorKind::StorageFull));
    live.template("node", "B\n");
    looked(&running);
    assert_eq!(live.faults.left(), 0);
    assert_eq!(whole(&live, "node.md"), before);
    let refused = running.status().refused;
    assert!(
        refused.iter().any(|(name, _)| name == "node"),
        "{refused:?}"
    );
    live.clock.pass(60);
    live.holds("node.md", "B\n");
}

// ── Time and the live folder ────────────────────────────────────────────────

/// A running folder whose page `node` shows 50 values of one server, each good for one
/// day, at rest.
fn fifty_values() -> (Folder, Running, Server) {
    let server = Server::start();
    let live = Folder::new();
    let entries: Vec<String> = (0..50)
        .map(|n| {
            format!(
                "g{n}: {{url: '{}', cache: 1d}}",
                server.url(&format!("/{n}"))
            )
        })
        .collect();
    live.template("node", &page(&entries, "id {{g0.id}} {{g49.id}}"));
    allow(&live, "node");
    let running = live.start_with(still(&live));
    live.holds("node.md", "id 1 1");
    looked(&running);
    assert_eq!(server.count(), 50);
    (live, running, server)
}

/// The clock of the computer is set `seconds` ahead, as after a sleep of this length.
fn slept(live: &Folder, running: &Running, seconds: u64) {
    let wall = mds_runtime::refresh::Clock::wall(&*live.clock);
    live.clock.set_wall(wall + Duration::from_secs(seconds));
    looked(running);
}

/// The requests that `server` has after a short time with none more.
fn settled_count(server: &Server) -> usize {
    thread::sleep(Duration::from_millis(200));
    server.count()
}

#[test]
fn a_jump_forward_asks_for_no_value_that_is_still_good() {
    let (live, running, server) = fifty_values();

    for _ in 0..12 {
        slept(&live, &running, 60 * 60);
    }
    assert_eq!(settled_count(&server), 50);

    // Control: each value that ended in a sleep is asked for at once.
    slept(&live, &running, 24 * 60 * 60);
    server.wait_for(100);
    assert_eq!(settled_count(&server), 100);
}

#[test]
fn a_clock_that_goes_back_asks_for_each_value() {
    let (live, running, server) = fifty_values();
    // Two hours pass on both clocks, so no value has its check after the time that the
    // clock goes back to.
    live.clock.pass(2 * 60 * 60);
    looked(&running);
    assert_eq!(settled_count(&server), 50);
    let wall = mds_runtime::refresh::Clock::wall(&*live.clock);

    live.clock.set_wall(wall - Duration::from_secs(60 * 60));
    looked(&running);

    server.wait_for(100);
}

#[test]
fn a_yes_that_is_taken_away_stops_the_value() {
    let server = Server::start();
    let live = Folder::new();
    live.template("node", &remote(&server));
    allow(&live, "node");
    let running = live.start_with(still(&live));
    live.holds("node.md", "id 1");
    looked(&running);
    mds_runtime::trust::remove(&live.folder).unwrap();
    looked(&running);
    let waits = live.holds("node.md", "waits for a yes");
    assert!(waits.contains(KEPT_FROM), "{waits}");
    assert!(waits.contains("\nid 1\n"), "{waits}");
}

// ── A page that waits for a yes keeps its text ──────────────────────────────

/// The line of a text that was good at the start of the clock of a test.
const KEPT_FROM: &str = "OLD: The value below is from 2030-03-17T17:46:40Z. It gets no new value \
                         before the yes.";

/// A server whose value says which fixed text the request had.
fn by_query() -> Server {
    Server::scripted(|head| {
        let value = if head.contains("x=other") {
            "fresh"
        } else {
            "kept"
        };
        let body = format!(r#"{{"id":"{value}"}}"#);
        reply("200 OK", &[("content-type", "application/json")], &body)
    })
}

/// A template with the value of the query `x={query}`, with the lines `header` first.
fn queried(server: &Server, query: &str, header: &str) -> String {
    let url = server.url(&format!("/g?x={query}"));
    format!("---\n{header}data:\n  g: {{url: '{url}', cache: 1h}}\n---\nid {{{{g.id}}}}\n")
}

/// The first template of a page: one that sends the query `x=one`, or one with no address
/// that gives the same text. The count of requests that it makes comes with it.
fn first_template(server: &Server, address: bool) -> (String, usize) {
    if address {
        (queried(server, "one", ""), 1)
    } else {
        ("id kept\n".to_owned(), 0)
    }
}

/// The template changes while the page runs: it waits for a yes and keeps its last good
/// text with the time of its value, also after a stop and a restart. The changed request
/// does not leave. The new yes gives the new value. So also a page that had no address
/// before.
#[test]
fn a_page_that_waits_for_a_new_yes_keeps_its_last_text() {
    for address in [true, false] {
        let server = by_query();
        let live = Folder::new();
        let (first, sent) = first_template(&server, address);
        live.template("node", &first);
        if address {
            allow(&live, "node");
        }
        let running = live.start_with(still(&live));
        live.holds("node.md", "id kept");
        looked(&running);
        live.clock.pass(60);
        live.template("node", &queried(&server, "other", ""));
        looked(&running);
        let waits = live.holds("node.md", "waits for a yes");
        assert!(waits.contains(KEPT_FROM), "{waits}");
        assert!(waits.contains("\nid kept\n"), "{waits}");
        drop(running);
        let stopped = whole(&live, "node.md");
        assert!(stopped.starts_with("NOT LIVE since "), "{stopped}");
        assert!(
            stopped.contains("\nOLD: The value below is from 2030-03-17T17:46:40Z.\n"),
            "{stopped}"
        );
        assert!(stopped.contains("\nid kept\n"), "{stopped}");

        let running = live.start_with(still(&live));
        looked(&running);
        let again = live.holds("node.md", "waits for a yes");
        assert!(again.contains(KEPT_FROM), "{again}");
        assert!(again.contains("\nid kept\n"), "{again}");
        assert_eq!(server.count(), sent, "{:?}", server.heads());

        allow(&live, "node");
        looked(&running);
        let fresh = live.holds("node.md", "id fresh");
        assert!(!fresh.contains("waits for a yes"), "{fresh}");
        assert!(!fresh.contains("OLD"), "{fresh}");
        assert_eq!(server.count(), sent + 1);
    }
}

/// The template changes while no program runs: the page that starts waits for a yes and
/// keeps the text of the run before, also when it had no address in that run. A page that
/// is removed leaves no copy of it.
#[test]
fn a_change_while_nothing_runs_keeps_the_last_text() {
    for address in [true, false] {
        let server = by_query();
        let live = Folder::new();
        let (first, sent) = first_template(&server, address);
        live.template("node", &first);
        if address {
            allow(&live, "node");
        }
        let running = live.start_with(still(&live));
        live.holds("node.md", "id kept");
        looked(&running);
        drop(running);
        live.template("node", &queried(&server, "other", ""));
        let running = live.start_with(still(&live));
        looked(&running);
        let waits = live.holds("node.md", "waits for a yes");
        assert!(waits.contains(KEPT_FROM), "{waits}");
        assert!(waits.contains("\nid kept\n"), "{waits}");
        assert_eq!(server.count(), sent, "{:?}", server.heads());

        let copies = || {
            let files = live.world.state_files().into_iter();
            let texts = files.filter_map(|file| fs::read_to_string(file).ok());
            texts.filter(|text| text.contains("id kept")).count()
        };
        assert_eq!(copies(), 1, "control");
        fs::remove_file(live.path("_templates/node.mds")).unwrap();
        looked(&running);
        live.clock.pass(1);
        looked(&running);
        live.gone("node.md");
        assert_eq!(copies(), 0);
    }
}

/// A run with a list that does not name the address keeps the text of the run before, and
/// so does the run after it.
#[test]
fn a_page_that_waits_for_a_new_start_keeps_its_last_text() {
    let server = by_query();
    let live = Folder::new();
    live.template("node", &queried(&server, "one", ""));
    allow(&live, "node");
    let running = live.start_with(still(&live));
    live.holds("node.md", "id kept");
    looked(&running);
    drop(running);

    let items = [AllowItem::parse("http://127.0.0.1:1").unwrap()];
    for run in 0..2 {
        let mut setup = still(&live);
        setup.grant = Some(Grant::for_run(&items, &[]).unwrap());
        let running = live.start_with(setup);
        looked(&running);
        let waits = live.holds("node.md", "waits for a new start");
        assert!(waits.contains("\nid kept\n"), "{run}: {waits}");
        assert!(
            waits.contains(" It gets no new value before the new start.\n"),
            "{run}: {waits}"
        );
    }
    assert_eq!(server.count(), 1, "{:?}", server.heads());
}

/// The error that the status gives for the page `name`.
fn status_error(live: &Folder, name: &str) -> Option<String> {
    let answer = client::status(&live.folder, &AskLimits::default()).unwrap();
    let mut pages = answer.pages.into_iter();
    pages.find(|page| page.page == name).unwrap().error
}

/// A redirect to another address is not followed. The status names the origin of its
/// target, never the path or the query. No page file names the target: not one that keeps
/// an old value, and not one with no answer.
#[test]
fn a_redirect_to_another_address_names_its_origin_in_the_status_alone() {
    let other = Server::start();
    for (case, location, target) in [
        (
            "another host",
            Some("http://localhost:1/secret-place?key=zq".to_owned()),
            Some("http://localhost:1".to_owned()),
        ),
        (
            "another port",
            Some(other.url("/secret-place?key=zq")),
            Some(other.url("")),
        ),
        ("no location", None, None),
    ] {
        let moved = Arc::new(AtomicUsize::new(0));
        let turned = moved.clone();
        let source = Server::scripted(move |_| {
            if turned.load(Ordering::SeqCst) == 0 {
                return reply("200 OK", &[], r#"{"id":"kept"}"#);
            }
            let headers: Vec<(&str, &str)> = location
                .iter()
                .map(|location| ("location", location.as_str()))
                .collect();
            reply("302 Found", &headers, "")
        });
        let live = Folder::new();
        live.template("old", &queried(&source, "old", ""));
        allow(&live, "old");
        let running = live.start_with(still(&live));
        live.holds("old.md", "id kept");
        looked(&running);

        moved.store(1, Ordering::SeqCst);
        live.clock.pass(4000);
        looked(&running);
        live.template("new", &queried(&source, "new", ""));
        allow(&live, "new");
        looked(&running);
        let old = live.holds("old.md", "OLD:");
        let new = live.holds("new.md", "No answer now");
        looked(&running);

        let fault = match &target {
            Some(target) => format!(
                "the server sends the reader to {target}, and a live page does not follow \
                 that. If you trust that address, write the final address in the template"
            ),
            None => "the server sent a redirect that is not followed".to_owned(),
        };
        assert_eq!(
            status_error(&live, "new"),
            Some(format!("g: no value from {}: {fault}", source.url(""))),
            "{case}"
        );
        // A page with an old value says its fault on the page alone.
        assert_eq!(status_error(&live, "old"), None, "{case}");
        assert!(old.contains("\nid kept\n"), "{case}: {old}");
        assert!(
            new.contains("the server sent a redirect that is not followed"),
            "{case}: {new}"
        );
        for page in [old, new] {
            for part in ["secret-place", "zq", "localhost", &other.url("")] {
                assert!(!page.contains(part), "{case}: {page}");
            }
        }
    }
    assert_eq!(other.count(), 0, "a redirect was followed");
}

/// The status names no answer page that the engine could not make, so the list does not
/// say that the status shows why.
#[test]
fn a_list_does_not_send_a_reader_to_the_status_for_a_page_that_it_may_not_name() {
    let live = Folder::new();
    live.template(
        "deploy",
        "---\nask:\n  service: [a]\n---\n@message system:\n{{ask.service}}\n@end\n",
    );
    let running = live.start_with(still(&live));
    looked(&running);

    let list = live.holds("deploy.md", "- a: This page was not written.");

    assert!(
        list.contains(
            "\n- a: This page was not written. If `mds status` names it, it shows why.\n"
        ),
        "{list}"
    );
    let status = client::status(&live.folder, &AskLimits::default()).unwrap();
    assert!(status.refused.is_empty(), "control: {:?}", status.refused);
}

/// The files of the kept texts of `live`.
fn kept_texts(live: &Folder) -> Vec<PathBuf> {
    let files = live.world.state_files().into_iter();
    files
        .filter(|file| {
            file.parent()
                .is_some_and(|folder| folder.ends_with("texts"))
        })
        .collect()
}

/// A page with no address can not wait for a yes with no change of its template, so a
/// change of a file that 50 such pages read writes no kept text. The stop writes them.
#[cfg(unix)]
#[test]
fn a_change_of_a_shared_file_writes_no_kept_text_of_a_page_with_no_address() {
    let live = Folder::new();
    live.put("data.json", r#"{"n": "one"}"#);
    let names: Vec<String> = (0..50).map(|number| format!("p{number:02}")).collect();
    for name in &names {
        live.template(name, "---\ndata:\n  d: ../data.json\n---\nn {{d.n}}\n");
    }
    let running = live.start_with(still(&live));
    for name in &names {
        live.holds(&format!("{name}.md"), "n one");
    }
    looked(&running);
    assert_eq!(kept_texts(&live), Vec::<PathBuf>::new());
    let record = live.world.state_files().into_iter();
    let texts = record
        .filter(|file| file.ends_with("record.json"))
        .find_map(|file| Some(file.parent()?.join("texts")))
        .unwrap();
    // A file that is made, replaced or removed in the folder sets this time again. It is
    // a time to come: a time before the folder was made is one more change on macOS.
    let before = std::time::UNIX_EPOCH + Duration::from_secs(4_000_000_000);
    fs::File::open(&texts)
        .unwrap()
        .set_modified(before)
        .unwrap();

    live.put("data.json", r#"{"n": "two"}"#);
    looked(&running);
    for name in &names {
        live.holds(&format!("{name}.md"), "n two");
    }
    assert_eq!(fs::metadata(&texts).unwrap().modified().unwrap(), before);
    drop(running);
    assert_eq!(kept_texts(&live).len(), 50);
}

/// A text of an earlier run goes when the page shows another one: a program that is killed
/// then leaves no old text that could come back.
#[test]
fn an_old_kept_text_of_a_page_with_no_address_goes_when_the_text_changes() {
    let live = Folder::new();
    live.template("node", "old\n");
    let running = live.start_with(still(&live));
    live.holds("node.md", "old\n");
    looked(&running);
    drop(running);
    assert_eq!(kept_texts(&live).len(), 1, "control");

    live.template("node", "new\n");
    let running = live.start_with(still(&live));
    live.holds("node.md", "new\n");
    looked(&running);
    assert_eq!(kept_texts(&live), Vec::<PathBuf>::new());
    running.stop();
}

/// A page that gets an address and shows the same text as before has its kept text on the
/// disk at once, as each page with an address has.
#[test]
fn a_page_that_gets_an_address_keeps_the_text_that_did_not_change() {
    let server = by_query();
    let live = Folder::new();
    live.template("node", "id kept\n");
    let running = live.start_with(still(&live));
    live.holds("node.md", "id kept");
    looked(&running);
    assert_eq!(kept_texts(&live), Vec::<PathBuf>::new());
    live.template("node", &queried(&server, "one", ""));
    allow(&live, "node");
    looked(&running);
    until("the value is asked for", || {
        (server.count() == 1).then_some(())
    });
    until("the text is kept", || {
        looked(&running);
        let kept = kept_texts(&live);
        kept.iter()
            .any(|file| fs::read_to_string(file).is_ok_and(|text| text.contains("id kept")))
            .then_some(())
    });
    running.stop();
}

/// A page that decides, and a template that asks for no answer, show only that they wait.
#[test]
fn a_page_that_asks_for_no_old_text_shows_only_that_it_waits() {
    let server = by_query();
    let deciding = |query: &str| {
        let url = server.url(&format!("/g?x={query}"));
        page(
            &[format!("g: {{url: '{url}', cache: 1h}}")],
            "@if g.id == \"kept\":\nid kept\n@end",
        )
    };
    let no_answer = |query: &str| queried(&server, query, "on_fault: no_answer\n");
    let added = |query: &str| {
        let header = if query == "one" {
            ""
        } else {
            "on_fault: no_answer\n"
        };
        queried(&server, query, header)
    };
    let cases: [&dyn Fn(&str) -> String; 3] = [&deciding, &no_answer, &added];
    for (number, template) in cases.into_iter().enumerate() {
        let live = Folder::new();
        live.template("node", &template("one"));
        allow(&live, "node");
        let running = live.start_with(still(&live));
        live.holds("node.md", "id kept");
        looked(&running);
        live.template("node", &template("other"));
        looked(&running);
        let waits = live.holds("node.md", "waits for a yes");
        assert!(!waits.contains("id kept"), "{number}: {waits}");
        assert!(!waits.contains("OLD"), "{number}: {waits}");
    }
}

#[test]
fn a_live_folder_that_is_another_one_gets_no_write_and_goes_on_when_it_is_back() {
    let (live, running) = one_page();
    let notes = live.folder.path().to_owned();
    let away = notes.with_extension("away");
    fs::rename(&notes, &away).unwrap();
    fs::create_dir_all(notes.join("_templates")).unwrap();
    fs::write(notes.join("_templates/node.mds"), "of another folder\n").unwrap();
    looked(&running);
    looked(&running);
    let status = running.status();
    assert!(status.gone, "{status:?}");
    assert!(!status.faults.is_empty());
    assert!(!live.exists("node.md"));
    assert!(!live.exists(".ignore"));

    fs::remove_dir_all(&notes).unwrap();
    fs::write(away.join("_templates/node.mds"), "B\n").unwrap();
    fs::rename(&away, &notes).unwrap();
    looked(&running);
    live.holds("node.md", "B\n");
    assert!(!running.status().gone);
}

#[test]
fn a_live_folder_that_is_gone_sends_nothing_until_it_is_back() {
    let server = Server::start();
    let live = Folder::new();
    live.template("node", &remote(&server));
    allow(&live, "node");
    let running = live.start_with(still(&live));
    live.holds("node.md", "id 1");
    let notes = live.folder.path().to_owned();
    let away = notes.with_extension("away");
    fs::rename(&notes, &away).unwrap();
    looked(&running);
    // The value is due: a publisher that went on would send now.
    live.clock.pass(2 * 3600);
    looked(&running);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(server.count(), 1);
    fs::rename(&away, &notes).unwrap();
    looked(&running);
    server.wait_for(2);
}

// ── An idle folder ──────────────────────────────────────────────────────────

/// The size and time of each file below `folder`, of a folder of a test.
fn files_below(folder: &Path, found: &mut Vec<(PathBuf, u64, std::time::SystemTime)>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let meta = fs::symlink_metadata(&path).unwrap();
        if meta.is_dir() {
            files_below(&path, found);
        } else {
            found.push((path, meta.len(), meta.modified().unwrap()));
        }
    }
    found.sort();
}

#[test]
fn an_idle_look_reads_no_file_asks_git_nothing_and_tells_the_publisher_nothing() {
    let live = Folder::in_repository();
    live.put("data.json", r#"{"n": "two"}"#);
    for name in ["a", "b", "c"] {
        live.template(name, "---\ndata:\n  d: ../data.json\n---\n{{d.n}}\n");
    }
    let asked = Arc::new(AtomicUsize::new(0));
    let mut setup = still(&live);
    let (home, count) = (live.home(), Arc::clone(&asked));
    setup.writer.git = GitProgram::default().set_up(move |command: &mut Command| {
        count.fetch_add(1, Ordering::SeqCst);
        git::settings(command, &home);
    });
    let running = live.start_with(setup);
    for name in ["a", "b", "c"] {
        live.holds(&format!("{name}.md"), "two");
    }
    looked(&running);
    looked(&running);

    let now = || {
        let mut files = Vec::new();
        files_below(&live.home(), &mut files);
        let counts = running.counts();
        (
            counts.told,
            counts.reads,
            asked.load(Ordering::SeqCst),
            live.checks.began().len(),
            files,
        )
    };
    let before = now();
    for _ in 0..10 {
        looked(&running);
    }
    assert_eq!(now(), before);

    // The control: one change makes each of these.
    let repo = live.folder.path().parent().unwrap().to_owned();
    fs::write(repo.join("seen"), "").unwrap();
    git::git(&live.home(), &repo, &["add", "seen"]);
    live.put("data.json", r#"{"n": "three"}"#);
    looked(&running);
    live.holds("c.md", "three");
    let after = now();
    assert!(after.0 > before.0, "told");
    assert!(after.1 > before.1, "reads");
    assert!(after.2 > before.2, "Git");
    assert!(after.3 > before.3, "compiles");
    assert!(after.4 != before.4, "writes");
}

#[test]
fn a_page_that_can_not_be_written_is_not_tried_at_each_look() {
    let (live, running) = one_page();
    fs::remove_file(live.path("node.md")).unwrap();
    fs::create_dir(live.path("node.md")).unwrap();
    looked(&running);
    let told = running.counts().told;
    for _ in 0..5 {
        looked(&running);
    }
    assert_eq!(running.counts().told, told);
    fs::remove_dir(live.path("node.md")).unwrap();
    looked(&running);
    live.holds("node.md", "A\n");
}

// ── The look and the watch ──────────────────────────────────────────────────

/// What the watcher of a test does when it is made.
enum Act {
    Listen,
    Fail,
    Hang(Gate),
}

#[derive(Default)]
struct Told {
    /// Where the newest watcher tells of changes.
    heard: Mutex<Option<Heard>>,
    made: AtomicUsize,
    alive: AtomicUsize,
    /// The most watchers that were there at one time.
    most: AtomicUsize,
}

struct Fake {
    act: Act,
    told: Arc<Told>,
}

struct Alive(Arc<Told>);

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.alive.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Watchers for Fake {
    fn watch(&mut self, _: &[Watch], heard: Heard) -> Result<Box<dyn Send>, String> {
        self.told.made.fetch_add(1, Ordering::SeqCst);
        match &self.act {
            Act::Fail => return Err("planted".to_owned()),
            Act::Hang(gate) => gate.pass(),
            Act::Listen => {}
        }
        *self.told.heard.lock().unwrap() = Some(heard);
        let alive = self.told.alive.fetch_add(1, Ordering::SeqCst) + 1;
        self.told.most.fetch_max(alive, Ordering::SeqCst);
        Ok(Box::new(Alive(Arc::clone(&self.told))))
    }
}

/// A running folder with one page and the watcher `act`, with looks on demand.
fn watched(act: Act) -> (Folder, Running, Arc<Told>) {
    let live = Folder::new();
    live.template("node", "A\n");
    let told = Arc::new(Told::default());
    let mut setup = still(&live);
    setup.watchers = Some(Box::new(Fake {
        act,
        told: Arc::clone(&told),
    }));
    let running = live.start_with(setup);
    live.holds("node.md", "A\n");
    (live, running, told)
}

#[track_caller]
fn wait_watching(running: &Running, on: bool) {
    until("the watch is not made", || {
        let state = running.status().watching;
        let made = match state {
            Watching::On => on,
            Watching::Off(why) => !on && why == "planted",
        };
        made.then_some(())
    });
}

/// No watch and no look on demand, so only the regular look can find each change.
#[test]
fn a_change_with_no_word_of_the_watch_is_found_by_the_regular_look() {
    let server = Server::start();
    let live = Folder::new();
    live.put("shared.mds", "@define word():\none\n@end\n\n@export word\n");
    live.put("data.json", r#"{"n": "two"}"#);
    let template = "---\ndata:\n  d: ../data.json\n---\n@import \"../shared.mds\"\n\n\
                    {{word()}} {{d.n}}\n";
    live.template("node", template);
    live.template("far", &remote(&server));
    let mut setup = still(&live);
    setup.look_every = Duration::from_millis(20);
    let _running = live.start_with(setup);
    live.holds("node.md", "one two");
    live.holds("far.md", "waits for a yes");

    // A file that a template imports, and a data file.
    live.put(
        "shared.mds",
        "@define word():\nthree\n@end\n\n@export word\n",
    );
    live.holds("node.md", "three two");
    live.put("data.json", r#"{"n": "four"}"#);
    live.holds("node.md", "three four");
    // The yes file.
    allow(&live, "far");
    live.holds("far.md", "id 1");
    // A changed template, a new one and a deleted one.
    live.template("node", "B\n");
    live.holds("node.md", "B\n");
    live.template("new", "new\n");
    live.holds("new.md", "new\n");
    fs::remove_file(live.path("_templates/new.mds")).unwrap();
    // A deleted template is held for one second.
    until("the page of the deleted template stays", || {
        live.clock.pass(1);
        (!live.path("new.md").exists()).then_some(())
    });
}

#[test]
fn a_watcher_that_fails_leaves_the_look_and_the_status_says_why() {
    let (live, running, _) = watched(Act::Fail);
    wait_watching(&running, false);
    live.template("node", "B\n");
    looked(&running);
    live.holds("node.md", "B\n");
}

#[test]
fn the_waits_between_new_watchers_grow_to_five_minutes() {
    let (live, running, told) = watched(Act::Fail);
    let waits = [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300];
    for (tries, wait) in (1..).zip(waits) {
        until("no new watcher", || {
            (told.made.load(Ordering::SeqCst) == tries).then_some(())
        });
        wait_watching(&running, false);
        live.clock.pass(wait - 1);
        looked(&running);
        assert_eq!(running.counts().watchers, tries as u64, "before {wait} s");
        live.clock.pass(1);
        looked(&running);
        assert_eq!(
            running.counts().watchers,
            tries as u64 + 1,
            "after {wait} s"
        );
    }
}

#[test]
fn a_watcher_that_hangs_stops_neither_the_look_nor_the_stop() {
    let gate = Gate::default();
    let (live, running, told) = watched(Act::Hang(gate.clone()));
    until("no watcher", || {
        (told.made.load(Ordering::SeqCst) == 1).then_some(())
    });
    live.template("node", "B\n");
    looked(&running);
    live.holds("node.md", "B\n");
    live.clock.pass(3600);
    // Another folder of templates asks for a new watcher.
    fs::rename(live.path("_templates"), live.path("_old")).unwrap();
    live.template("node", "B\n");
    looked(&running);
    assert_eq!(
        running.counts().watchers,
        1,
        "a second call while one hangs"
    );
    let began = Instant::now();
    assert!(running.stop().is_empty());
    assert!(began.elapsed() < LIMIT);
    gate.open();
}

#[test]
fn a_watcher_that_lost_events_is_replaced_by_a_new_one() {
    let (live, running, told) = watched(Act::Listen);
    wait_watching(&running, true);
    let heard = told.heard.lock().unwrap().clone().unwrap();
    live.clock.pass(1);
    heard.rescan();
    until("no new watcher", || {
        (told.made.load(Ordering::SeqCst) == 2).then_some(())
    });
    assert_eq!(told.most.load(Ordering::SeqCst), 1);
}

#[test]
fn a_watcher_that_said_nothing_of_a_changed_template_is_replaced() {
    let (live, running, told) = watched(Act::Listen);
    wait_watching(&running, true);
    looked(&running);
    live.template("node", "B\n");
    looked(&running);
    looked(&running);
    live.clock.pass(1);
    looked(&running);
    assert_eq!(running.counts().watchers, 2);
    drop(told);
}

#[test]
fn a_new_folder_of_templates_gets_a_new_watcher() {
    let (live, running, _) = watched(Act::Listen);
    wait_watching(&running, true);
    live.clock.pass(1);
    looked(&running);
    assert_eq!(running.counts().watchers, 1);
    let templates = live.path("_templates");
    fs::rename(&templates, live.path("_old")).unwrap();
    live.template("node", "A\n");
    looked(&running);
    assert_eq!(running.counts().watchers, 2);
}

/// The watch of this system. The look comes once an hour, so only a word of the watch
/// can bring the new text in time. A new watch of a system starts a moment after it is
/// made, and a busy system gives its words late: the template changes until a word comes.
#[test]
fn the_watch_of_the_system_brings_a_change_before_the_look() {
    let live = Folder::new();
    live.template("node", "A\n");
    let mut setup = still(&live);
    setup.watchers = Folder::new().setup().watchers;
    let running = live.start_with(setup);
    live.holds("node.md", "A\n");
    wait_watching(&running, true);
    let end = Instant::now() + Duration::from_secs(60);
    let mut round = 0;
    while !whole(&live, "node.md").contains("B ") {
        assert!(Instant::now() < end, "no word of the watch in a minute");
        live.template("node", &format!("B {round}\n"));
        round += 1;
        thread::sleep(Duration::from_millis(500));
    }
}

// ── A stop ──────────────────────────────────────────────────────────────────

#[track_caller]
fn stops_in_time(running: &Running) {
    let began = Instant::now();
    running.stop();
    assert!(
        began.elapsed() < LIMIT,
        "the stop took {:?}",
        began.elapsed()
    );
}

#[test]
fn a_stop_does_not_wait_for_a_compile_that_hangs() {
    let (live, running) = one_page();
    let held = live.checks.hold("node");
    live.template("node", "B\n");
    assert!(running.look_now(LIMIT));
    held.entered();
    stops_in_time(&running);
    held.open();
}

#[cfg(unix)]
#[test]
fn a_stop_does_not_wait_for_a_question_to_git_that_hangs() {
    use std::os::unix::fs::PermissionsExt;

    let live = Folder::in_repository();
    live.template("node", "A\n");
    let (home, hang) = (live.home(), live.home().join("hang"));
    let script = home.join("slow-git");
    let lines = format!(
        "#!/bin/sh\nif [ -e '{}' ]; then : > '{0}.asked'; exec sleep 20; fi\nexec git \"$@\"\n",
        hang.display()
    );
    fs::write(&script, lines).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let mut setup = still(&live);
    setup.writer.git =
        GitProgram::new(&script).set_up(move |command| git::settings(command, &home));
    let running = live.start_with(setup);
    live.holds("node.md", "A\n");
    looked(&running);

    fs::write(&hang, "").unwrap();
    let repo = live.folder.path().parent().unwrap().to_owned();
    fs::write(repo.join("seen"), "").unwrap();
    git::git(&live.home(), &repo, &["add", "seen"]);
    live.template("node", "B\n");
    assert!(running.look_now(LIMIT));
    let asked = live.home().join("hang.asked");
    until("no question to Git", || asked.exists().then_some(()));
    let looking = thread::scope(|scope| scope.spawn(|| running.look_now(LIMIT)).join());
    assert!(looking.unwrap(), "the look waits for Git");
    stops_in_time(&running);
}

// ── What an idle folder costs ───────────────────────────────────────────────

/// The processor time of this program so far, user and system, as `ps` gives it.
fn processor_time() -> Duration {
    let pid = std::process::id().to_string();
    let said = output("ps", &["-o", "time=", "-p", &pid]);
    let seconds = said.trim().split(':').fold(0.0, |total, part| {
        total * 60.0 + part.parse::<f64>().expect("a time of ps")
    });
    Duration::from_secs_f64(seconds)
}

fn output(program: &str, args: &[&str]) -> String {
    let output = Command::new(program).args(args).output().unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |text| text.parse().expect("a number"))
}

/// The first `count` pages of the folder also read one value each, and each second one
/// of them decides. The yes is given for all of them in one change.
fn templates_with_values(live: &Folder, server: &Server, pages: u64, count: u64) {
    let mut sends = Vec::new();
    let files = Files::new(live.folder.path(), live.clock.clone());
    for page in 0..pages {
        let (mut data, mut body) = ("  d: ../data.json\n".to_owned(), String::new());
        if page < count {
            let url = server.url(&format!("/v{page}"));
            data.push_str(&format!("  v: {{url: '{url}', cache: 10m}}\n"));
            body.push_str("{{v.id}}\n");
            if page % 2 == 1 {
                body.push_str("@if v.id != \"\":\nopen\n@end\n");
            }
        }
        let text = format!(
            "---\ndata:\n{data}---\n@import \"../shared.mds\"\n\n\
             {{{{word()}}}} {{{{d.n}}}} {page}\n{body}"
        );
        live.template(&format!("p{page}"), &text);
        if page < count {
            let entry = live.path(&format!("_templates/p{page}.mds"));
            let seen =
                list_sends_virtual_fs(files.page(&entry).unwrap(), entry.to_str().unwrap(), None);
            sends.extend(seen.unwrap());
        }
    }
    if count > 0 {
        let person = PersonAtTerminal::stated_by_the_caller();
        give(&live.folder, person, &sends, &[]).unwrap();
    }
}

/// Print what an idle folder costs. `MDS_PAGES` gives the number of pages, `MDS_VALUES`
/// how many of them also read a value of their own, at most the values of one folder, and
/// `MDS_LOOK_SECONDS` the time between two looks. Run it in a release build.
#[test]
#[ignore = "a measurement, which takes some minutes"]
fn the_processor_time_of_an_idle_folder() {
    let pages = number("MDS_PAGES", 1000);
    let values = number("MDS_VALUES", 0);
    let most = pages.min(MAX_VALUES as u64);
    assert!(values <= most, "MDS_VALUES is at most {most}");
    let look = Duration::from_secs(number("MDS_LOOK_SECONDS", 2));
    let server = Server::scripted(|head| {
        let path = head.split_whitespace().nth(1).unwrap_or("/");
        let body = format!(r#"{{"id":"{}"}}"#, path.trim_start_matches('/'));
        reply("200 OK", &[("content-type", "application/json")], &body)
    });
    let live = Folder::in_repository();
    live.put("shared.mds", "@define word():\none\n@end\n\n@export word\n");
    live.put("data.json", r#"{"n": "two"}"#);
    templates_with_values(&live, &server, pages, values);
    let asked = Arc::new(AtomicUsize::new(0));
    let (home, count) = (live.home(), Arc::clone(&asked));
    let mut setup = live.setup();
    // The clock of the computer, and not that of the test.
    setup.clock = Setup::new(
        mds_runtime::state::Starter::Window,
        live.checks.clone(),
        mds_runtime::publisher::Permits::new(),
        Box::new(|policy| mds_fetch::Fetcher::new(policy, &[])),
    )
    .clock;
    setup.look_every = look;
    setup.writer.git = GitProgram::default().set_up(move |command: &mut Command| {
        count.fetch_add(1, Ordering::SeqCst);
        git::settings(command, &home);
    });
    let began = Instant::now();
    let running = live.start_with(setup);
    let end = Instant::now() + Duration::from_secs(600);
    for page in 0..pages {
        let file = format!("p{page}.md");
        let wanted = format!("one two {page}\n");
        while !live.read(&file).is_some_and(|text| text.contains(&wanted)) {
            assert!(Instant::now() < end, "{file} is not written");
            thread::sleep(Duration::from_millis(100));
        }
    }
    println!("{pages} pages written in {:?}", began.elapsed());
    // Quiet: what the writes started is over.
    server.rest();
    thread::sleep(Duration::from_secs(20));

    let (before, git_before) = (running.counts(), asked.load(Ordering::SeqCst));
    let asked_before = server.heads().len();
    let (cpu, wall) = (processor_time(), Instant::now());
    thread::sleep(Duration::from_secs(60));
    let (cpu, wall) = (processor_time() - cpu, wall.elapsed());
    let after = running.counts();
    let looks = after.looks - before.looks;
    let spent = after.look_time - before.look_time;
    println!(
        "look each {look:?}, watch {:?}: {:.3} % of one core ({cpu:?} in {wall:?})",
        running.status().watching,
        100.0 * cpu.as_secs_f64() / wall.as_secs_f64(),
    );
    if looks > 0 {
        let each = spent / u32::try_from(looks).unwrap();
        println!("{looks} looks, {each:?} each by the steady clock");
    }
    println!(
        "told {}, reads {}, Git {}, new watchers {}",
        after.told - before.told,
        after.reads - before.reads,
        asked.load(Ordering::SeqCst) - git_before,
        after.watchers - before.watchers,
    );
    println!(
        "requests {}, pages with a value {values}",
        server.heads().len() - asked_before
    );
    println!("{}", output("uptime", &[]).trim());
}

// ── Looks that must end ─────────────────────────────────────────────────────

#[test]
fn a_folder_that_went_while_a_change_was_held_is_not_looked_at_without_a_pause() {
    let (live, running) = one_page();
    live.template("node", "");
    looked(&running);
    let notes = live.folder.path().to_owned();
    fs::rename(&notes, notes.with_extension("away")).unwrap();
    live.clock.pass(1);
    looked(&running);
    let before = running.counts().looks;
    thread::sleep(Duration::from_millis(300));
    let more = running.counts().looks - before;
    assert!(more <= 1, "{more} looks with nothing to do");
}

#[cfg(unix)]
#[test]
fn a_template_that_uses_a_link_with_no_end_is_not_read_at_each_look() {
    let live = Folder::new();
    std::os::unix::fs::symlink("no-file", live.path("_templates/_part.mds")).unwrap();
    live.template("node", "@import \"./_part.mds\"\n\nA\n");
    let running = live.start_with(still(&live));
    until("no page", || live.read("node.md"));
    looked(&running);
    looked(&running);
    let before = running.counts();
    looked(&running);
    looked(&running);
    let after = running.counts();
    assert_eq!((after.told, after.reads), (before.told, before.reads));
}

#[test]
fn a_template_name_loses_its_last_ending_only() {
    let (live, running) = one_page();
    live.template("node.mds", "C\n");
    looked(&running);
    live.holds("node.mds.md", "C\n");
    live.holds("node.md", "A\n");
}

#[test]
fn a_deleted_template_that_the_watch_told_of_makes_no_new_watcher() {
    let (live, running, told) = watched(Act::Listen);
    live.template("other", "O\n");
    wait_watching(&running, true);
    let heard = told.heard.lock().unwrap().clone().unwrap();
    heard.changed();
    looked(&running);
    live.holds("other.md", "O\n");
    fs::remove_file(live.path("_templates/other.mds")).unwrap();
    heard.changed();
    looked(&running);
    live.clock.pass(1);
    looked(&running);
    live.gone("other.md");
    live.clock.pass(1);
    looked(&running);
    looked(&running);
    assert_eq!(running.counts().watchers, 1);
}

#[test]
fn a_page_that_used_a_live_page_is_made_when_that_one_is_an_ordinary_file() {
    let live = Folder::new();
    live.template("data", "made\n");
    live.template("node", "@import \"../data.md\" as d\n\n{{d.body}}\n");
    let running = live.start_with(still(&live));
    live.holds("data.md", "made\n");
    until("node has no error", || {
        let error = running.published().snapshot().page("node")?.error.clone()?;
        error.contains("is a live page").then_some(())
    });
    looked(&running);
    fs::remove_file(live.path("_templates/data.mds")).unwrap();
    looked(&running);
    live.clock.pass(1);
    looked(&running);
    live.gone("data.md");
    looked(&running);
    live.put("data.md", "---\ntype: rule\n---\nof a person\n");
    looked(&running);
    live.holds("node.md", "of a person");
}

// ── What the commands need ──────────────────────────────────────────────────

/// Before a start, each template gives what it sends, with the module names that a
/// compile checks: a yes for these records is enough. A template with an error or with a
/// panic does not stop the others.
#[test]
fn the_list_before_a_start_is_what_a_compile_checks() {
    let server = Server::start();
    let live = Folder::new();
    live.put(
        "_templates/_lib.mds",
        &format!(
            "---\ntype: mds\ndata:\n  k: {{url: '{}', cache: 1h}}\n---\n@define f():\nk {{{{k.id}}}}\n@end\n",
            server.url("/k")
        ),
    );
    live.template("own", &remote(&server));
    live.template("uses", "@import \"./_lib.mds\" as lib\n{{lib.f()}}\n");
    live.template("broken", "@if\n");
    live.template("boom", "B\n");
    let found = scan(live.folder.path(), &Default::default());
    let guard = Checks::default();
    guard.panic_on("boom");

    let listed = list_pages(live.folder.path(), &found.pages, &guard);
    let names: Vec<&str> = listed.iter().map(|page| page.page.as_str()).collect();
    assert_eq!(names, ["boom", "broken", "own", "uses"]);
    assert!(matches!(listed[0].sends, Err(NotListed::Panicked)));
    assert!(matches!(listed[1].sends, Err(NotListed::Error(_))));
    let own = listed[2].sends.as_ref().unwrap();
    assert_eq!(listed[2].template, "_templates/own.mds");
    assert_eq!(own.records.len(), 1);
    assert_eq!(own.records[0].module, own.module, "its own entry");
    let uses = listed[3].sends.as_ref().unwrap();
    assert_eq!(uses.records.len(), 1);
    assert_ne!(uses.records[0].module, uses.module, "an imported entry");
    assert_eq!(server.count(), 0, "a list sends nothing");

    let seen = [own.records.clone(), uses.records.clone()].concat();
    let person = PersonAtTerminal::stated_by_the_caller();
    give(&live.folder, person, &seen, &[]).unwrap();
    let _running = live.start_with(still(&live));
    live.holds("own.md", "id 1");
    live.holds("uses.md", "k 1");
}

/// A running folder sees a request to stop that names its own run, and gives the pages
/// of its templates.
#[test]
fn a_running_folder_sees_its_own_request_to_stop() {
    let (live, running) = one_page();
    let templates: Vec<String> = running
        .template_pages()
        .into_iter()
        .map(|page| page.name)
        .collect();
    assert_eq!(templates, ["node"]);
    let owner = live.folder.owner_now().unwrap().unwrap();
    assert!(!running.stop_asked());
    let mut other = owner;
    other.pid += 1;
    live.folder.ask_to_stop(&other).unwrap();
    assert!(!running.stop_asked(), "another run");
    live.folder.ask_to_stop(&owner).unwrap();
    assert!(running.stop_asked());
}

#[cfg(unix)]
#[test]
fn a_yes_that_can_not_be_read_does_not_replace_the_yes_of_now() {
    let server = Server::start();
    let live = Folder::new();
    live.template("node", &remote(&server));
    allow(&live, "node");
    let running = live.start_with(still(&live));
    live.holds("node.md", "id 1");
    looked(&running);

    live.world.lock_yes(true);
    looked(&running);
    let locked = whole(&live, "node.md");
    live.world.lock_yes(false);
    looked(&running);

    assert!(!locked.contains("waits for a yes"), "{locked}");
    assert!(whole(&live, "node.md").contains("id 1"));
}

#[test]
fn the_status_says_that_the_values_need_more_requests_than_the_limit() {
    // Ten values of five seconds ask for 1500 requests in 10 minutes, of one hour for
    // two.
    for (cache, told) in [("5s", true), ("1h", false)] {
        let server = Server::start();
        let live = Folder::new();
        let entries: Vec<String> = (0..10)
            .map(|n| {
                let url = server.url(&format!("/{n}"));
                format!("g{n}: {{url: '{url}', cache: {cache}}}")
            })
            .collect();
        live.template("node", &page(&entries, "id {{g0.id}}"));
        allow(&live, "node");
        let running = live.start_with(still(&live));
        live.holds("node.md", "id 1");
        looked(&running);

        let faults = running.status().faults;

        let said = faults.iter().any(|fault| {
            fault.contains("600 requests in 10 minutes")
                && fault.contains("A longer `cache:` helps")
        });
        assert_eq!(said, told, "{cache}: {faults:?}");
    }
}

// ── A change makes only the pages again that read the file ──────────────────

/// Change the file `file` and look. Gives the pages that were compiled for it, sorted and
/// each one time.
#[track_caller]
fn made_again_by(live: &Folder, running: &Running, file: &str, text: &str) -> Vec<String> {
    looked(running);
    let before = live.checks.began().len();
    live.put(file, text);
    looked(running);
    let mut made = live.checks.began().split_off(before);
    made.sort();
    made.dedup();
    made
}

/// Pages that wait for a yes are not made again by a file in `_templates` that none of
/// them reads, such as the swap file of an editor.
#[test]
fn pages_that_wait_for_a_yes_are_not_made_again_by_a_file_that_none_reads() {
    let server = Server::start();
    let live = Folder::new();
    let names: Vec<String> = (0..50).map(|number| format!("p{number:02}")).collect();
    for name in &names {
        live.template(name, &remote(&server));
    }
    let running = live.start_with(still(&live));
    for name in &names {
        live.holds(&format!("{name}.md"), "waits for a yes");
    }
    for text in ["one", "two"] {
        let made = made_again_by(&live, &running, "_templates/.node.swp", text);
        assert_eq!(made, Vec::<String>::new());
    }
}

/// Words that a template imports from `../shared.mds`.
const WORDS: &str = "@define word():\none\n@end\n\n@export word\n";
const MORE_WORDS: &str = "@define word():\ntwo words\n@end\n\n@export word\n";
const USES_WORDS: &str = "@import \"../shared.mds\"\n\n{{word()}}\n";

/// In each state a page keeps what it read: a change of one of these files makes it again,
/// and a change of another file does not.
#[test]
fn a_change_of_a_file_that_a_page_read_makes_it_again_in_each_state() {
    let server = Server::scripted(|_| reply("500 Internal Server Error", &[], ""));
    let live = Folder::new();
    live.put("shared.mds", WORDS);
    live.put("list.json", r#"{"services": ["billing"]}"#);
    live.template("good", USES_WORDS);
    live.template("broken", &format!("{USES_WORDS}{{{{nothing}}}}\n"));
    let asks = format!("g: {{url: '{}'}}", server.url("/asks"));
    live.template("waits", &format!("---\ndata:\n  {asks}\n---\n{USES_WORDS}"));
    let fails = format!("g: {{url: '{}'}}", server.url("/fails"));
    live.template(
        "missing",
        &format!("---\ndata:\n  {fails}\n---\n{USES_WORDS}"),
    );
    let posts = format!("g: {{url: '{}', method: POST}}", server.url("/posts"));
    live.template(
        "refused",
        &format!("---\ndata:\n  {posts}\n---\n{USES_WORDS}"),
    );
    live.template(
        "list",
        "---\nask:\n  service: {from: c.services}\ndata:\n  c: ../list.json\n---\n\
         # {{ask.service}}\n",
    );
    allow(&live, "missing");
    let running = live.start_with(still(&live));
    live.holds("good.md", "one");
    live.holds("broken.md", "has an error");
    live.holds("waits.md", "waits for a yes");
    live.holds("missing.md", "No answer now");
    live.holds("refused.md", "mds::live_refused");
    live.holds("list.md", "service-billing.md");
    live.holds("list/service-billing.md", "# billing");

    let none = made_again_by(&live, &running, "_templates/notes.txt", "none reads this");
    assert_eq!(none, Vec::<String>::new());
    let words = made_again_by(&live, &running, "shared.mds", MORE_WORDS);
    assert_eq!(words, ["broken", "good", "missing", "refused", "waits"]);
    live.holds("good.md", "two words");
    let list = made_again_by(&live, &running, "list.json", r#"{"services": ["search"]}"#);
    assert_eq!(list[0], "list", "{list:?}");
    assert!(list.iter().all(|name| name.starts_with("list")), "{list:?}");
    live.holds("list.md", "service-search.md");
}

/// A page whose compile panicked counts with what it read, and always with its template,
/// also when it read nothing.
#[test]
fn a_page_that_panicked_is_made_again_by_a_file_that_it_read() {
    let live = Folder::new();
    live.put("shared.mds", WORDS);
    live.template("node", USES_WORDS);
    live.checks.panic_after("node");
    live.template("early", "A\n");
    live.checks.panic_on("early");
    let running = live.start_with(still(&live));
    live.holds("node.md", "mds::internal");
    live.holds("early.md", "mds::internal");
    let none = made_again_by(&live, &running, "_templates/notes.txt", "none reads this");
    assert_eq!(none, Vec::<String>::new());
    let words = made_again_by(&live, &running, "shared.mds", MORE_WORDS);
    assert_eq!(words, ["node"]);
    let template = made_again_by(&live, &running, "_templates/early.mds", "B\n");
    assert_eq!(template, ["early"]);
}

/// A file that a compile looked for and did not find counts as one that it read, also in a
/// folder that is not there yet.
#[test]
fn a_missing_file_that_is_made_later_heals_the_page_also_in_a_new_folder() {
    let live = Folder::new();
    let imports = "@import \"../new/deep/late.mds\"\n\n{{word()}}\n";
    live.template("imports", imports);
    let reads = "---\ndata:\n  d: ../other/new.json\n---\nn {{d.n}}\n";
    live.template("reads", reads);
    let running = live.start_with(still(&live));
    live.holds("imports.md", "has an error");
    live.holds("reads.md", "has an error");
    let made = made_again_by(&live, &running, "new/deep/late.mds", WORDS);
    assert_eq!(made, ["imports"]);
    live.holds("imports.md", "one");
    let made = made_again_by(&live, &running, "other/new.json", r#"{"n": "late"}"#);
    assert_eq!(made, ["reads"]);
    live.holds("reads.md", "n late");
}

/// A listed folder counts too: a new file in it makes the page again.
#[test]
fn a_new_file_in_a_listed_folder_heals_a_page_with_an_error() {
    let live = Folder::new();
    fs::create_dir_all(live.path("rules")).unwrap();
    let template = "---\ndata: {rules: {pages: ../rules}}\n---\n\
                    @for key, value in first(rules):\nfound\n@end\n";
    live.template("node", template);
    let running = live.start_with(still(&live));
    live.holds("node.md", "has an error");
    let made = made_again_by(&live, &running, "rules/r.md", "---\ntype: rule\n---\nr\n");
    assert_eq!(made, ["node"]);
    live.holds("node.md", "found");
}

/// A live page that a template can not use keeps counting: when its name is a file of a
/// person later, the page that read it gets well.
#[test]
fn a_file_at_the_name_of_a_removed_live_page_heals_the_page_that_read_it() {
    let live = Folder::new();
    live.template("data", "made\n");
    live.template("node", "@import \"../data.md\" as d\n\n{{d.body}}\n");
    let running = live.start_with(still(&live));
    live.holds("data.md", "made");
    live.holds("node.md", "No answer now");
    looked(&running);
    fs::remove_file(live.path("_templates/data.mds")).unwrap();
    looked(&running);
    live.clock.pass(1);
    looked(&running);
    live.gone("data.md");
    looked(&running);
    live.put("data.md", "---\ntype: note\n---\nmy own words\n");
    looked(&running);
    looked(&running);
    live.holds("node.md", "my own words");
}
