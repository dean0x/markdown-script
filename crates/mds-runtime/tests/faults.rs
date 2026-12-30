//! A live folder when something does not work: a source, the writer, a yes, or the
//! program itself starts again.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mds_runtime::publisher::{PageWriter as _, Permits, Publisher};
use mds_runtime::refresh::{Clock as _, Values};
use mds_runtime::snapshot::Waited;
use mds_runtime::trust::{self, Grant};

mod support;
use support::live::{page, Hands, Live};
use support::site::{pass, run_until, settle, Site, LIMIT};
use support::{reply, Gate, Server, World};

fn answer(id: &str) -> String {
    reply(
        "200 OK",
        &[("content-type", "application/json")],
        &format!(r#"{{"id":"{id}"}}"#),
    )
}

/// A server that answers once, and from then on with a server error.
fn once_then_broken() -> Server {
    let count = AtomicUsize::new(0);
    Server::scripted(move |_| match count.fetch_add(1, Ordering::SeqCst) {
        0 => answer("1"),
        _ => reply("500 Internal Server Error", &[], ""),
    })
}

/// A server that answers once, and then not before the gate opens.
fn once_then(gate: &Gate, then: &str) -> Server {
    let (gate, count, then) = (gate.clone(), AtomicUsize::new(0), answer(then));
    Server::scripted(move |_| {
        if count.fetch_add(1, Ordering::SeqCst) > 0 {
            gate.pass();
            return then.clone();
        }
        answer("1")
    })
}

/// A page that shows the value of `url`.
fn showing(url: &str, cache: &str) -> String {
    page(
        &[format!("g: {{url: '{url}', cache: {cache}}}")],
        "{{g.id}}",
    )
}

/// A page that decides by the value of `url`.
fn deciding(url: &str, cache: &str) -> String {
    page(
        &[format!("g: {{url: '{url}', cache: {cache}}}")],
        "@if g.id == \"1\":\nopen\n@end",
    )
}

// ── A source that fails ─────────────────────────────────────────────────────

#[test]
fn a_source_that_fails_keeps_the_text_until_its_end() {
    let world = World::new();
    let server = once_then_broken();
    let site = Site::new(&world, "docs");
    site.template("decides", &deciding(&server.url("/g"), "1m"));
    site.template("shows", &showing(&server.url("/g"), "1m"));
    site.allow(&["decides", "shows"]);
    let publisher = site.start(&["decides", "shows"]);
    let decides = site.writer.wait_for("decides", "open");
    let shows = site.writer.wait_for("shows", "Confirmed on");
    settle(&publisher);

    // The check at 80 percent fails.
    pass(&site, &publisher, 50);
    server.wait_for(2);
    pass(&site, &publisher, 5);
    assert_eq!(site.writer.file("decides").unwrap(), decides);
    assert_eq!(site.writer.file("shows").unwrap(), shows);

    pass(&site, &publisher, 6);
    let ended = site
        .writer
        .wait_for("decides", "No answer now. g (127.0.0.1");
    assert!(!ended.contains("open"), "{ended}");
    let old = site.writer.wait_for("shows", "OLD: g (127.0.0.1");
    assert!(old.contains("\n1\n"), "{old}");
}

#[test]
fn a_new_start_with_a_dead_source_keeps_a_value_inside_its_lifetime() {
    let world = World::new();
    let server = Server::start();
    let site = Site::new(&world, "docs");
    site.template("p", &deciding(&server.url("/g"), "1h"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "open");
    publisher.stop();
    drop(publisher);
    site.writer
        .wait_for("p", "No answer now. The engine stopped");
    drop(server);

    site.clock.pass(60);
    let _publisher = site.start(&["p"]);

    let text = site.writer.wait_for("p", "open");
    assert!(text.contains("Valid until 2030-03-17T18:46:40Z"), "{text}");
}

#[test]
fn a_new_start_with_a_value_past_its_end_waits_for_its_check() {
    let world = World::new();
    let gate = Gate::default();
    let server = once_then(&gate, "2");
    let site = Site::new(&world, "docs");
    site.template("p", &showing(&server.url("/g"), "1m"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "Confirmed on");
    publisher.stop();
    drop(publisher);
    let stopped = site.writer.wait_for("p", "NOT LIVE since");

    site.clock.pass(2 * 3600);
    let publisher = site.start(&["p"]);
    server.wait_for(2);
    settle(&publisher);

    assert_eq!(site.writer.file("p").unwrap(), stopped);
    gate.open();
    let text = site.writer.wait_for("p", "\n2\n");
    assert!(text.contains("Confirmed on"), "{text}");
}

#[test]
fn a_check_at_a_start_that_ends_with_a_fault_follows_the_fault_rule() {
    let world = World::new();
    let server = once_then_broken();
    let site = Site::new(&world, "docs");
    site.template("p", &deciding(&server.url("/g"), "1m"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "open");
    publisher.stop();
    drop(publisher);

    site.clock.pass(2 * 3600);
    let _publisher = site.start(&["p"]);

    let text = site
        .writer
        .wait_for("p", "the server answered with HTTP status 500");
    assert!(text.contains("No answer now."), "{text}");
}

#[test]
fn a_value_that_was_never_there_gives_no_answer_and_comes_back() {
    let world = World::new();
    let count = AtomicUsize::new(0);
    let server = Server::scripted(move |_| match count.fetch_add(1, Ordering::SeqCst) {
        0 => reply("500 Internal Server Error", &[], ""),
        _ => answer("1"),
    });
    let site = Site::new(&world, "docs");
    site.template("p", &showing(&server.url("/g"), "1h"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    let text = site.writer.wait_for("p", "No answer now.");
    assert!(text.contains("HTTP status 500"), "{text}");
    settle(&publisher);
    let error = publisher
        .published()
        .snapshot()
        .page("p")
        .unwrap()
        .error
        .clone();
    assert!(error.unwrap().contains("HTTP status 500"));

    pass(&site, &publisher, 3600);

    let text = site.writer.wait_for("p", "Confirmed on");
    assert!(text.contains("\n1\n"), "{text}");
}

// ── The writer ──────────────────────────────────────────────────────────────

#[test]
fn a_page_that_the_writer_refuses_stays_and_is_tried_later() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("a", "text a\n");
    site.template("b", "text b\n");
    site.writer.refuse("b");
    let publisher = site.start(&["a", "b"]);
    site.writer.wait_for("a", "text a");
    settle(&publisher);
    let tries = || site.writer.calls("b").len();
    assert_eq!(tries(), 1);
    let snapshot = publisher.published().snapshot();
    let refused = snapshot.page("b").unwrap();
    assert!(refused.shown.is_none());
    assert!(refused.error.as_ref().unwrap().contains("refuses"));

    pass(&site, &publisher, 4);
    assert_eq!(tries(), 1);
    // A new text does not try before the time either.
    site.template("b", "new text b\n");
    publisher.files_changed(vec![site.path("_templates/b.mds")]);
    settle(&publisher);
    assert_eq!(tries(), 1);
    pass(&site, &publisher, 1);
    assert_eq!(tries(), 2);
    pass(&site, &publisher, 9);
    assert_eq!(tries(), 2);
    site.writer.accept("b");
    pass(&site, &publisher, 1);
    assert_eq!(tries(), 3);
    site.writer.wait_for("b", "text b");
    settle(&publisher);

    assert!(publisher
        .published()
        .snapshot()
        .page("b")
        .unwrap()
        .error
        .is_none());
    // The same text is not written again.
    pass(&site, &publisher, 600);
    assert_eq!((tries(), site.writer.calls("a").len()), (3, 1));
}

// ── A stop ──────────────────────────────────────────────────────────────────

#[test]
fn a_stop_writes_the_pages_that_decide_first_and_waits_for_no_source() {
    let world = World::new();
    let gate = Gate::default();
    let held = gate.clone();
    let hangs = Server::scripted(move |_| {
        held.pass();
        answer("1")
    });
    let server = Server::start();
    let site = Site::new(&world, "docs");
    site.template("a", "text\n");
    site.template("b", "other text\n");
    site.template("z", &deciding(&server.url("/g"), "1h"));
    site.template("waits", &showing(&hangs.url("/h"), "1h"));
    site.allow(&["z", "waits"]);
    let publisher = site.start(&["a", "b", "waits", "z"]);
    for page in ["a", "b", "z"] {
        site.writer.wait_for(page, "live page");
    }
    hangs.wait_for(1);
    settle(&publisher);
    let before = site.writer.count();
    site.writer.refuse("b");
    let waits = {
        let published = publisher.published();
        std::thread::spawn(move || published.wait("waits", None, Instant::now() + LIMIT))
    };

    let failed = publisher.stop();

    assert_eq!(failed, ["b"]);
    assert_eq!(site.writer.order(before), ["z", "a", "b"]);
    assert!(site.writer.file("a").unwrap().contains("NOT LIVE since"));
    let decides = site.writer.file("z").unwrap();
    assert!(
        decides.contains("No answer now. The engine stopped"),
        "{decides}"
    );
    assert!(site.writer.file("waits").is_none());
    let waited = waits.join().unwrap();
    assert!(matches!(waited, Waited::Ended), "{waited:?}");
    assert_eq!(publisher.stop(), ["b"]);
    assert_eq!(site.writer.count(), before + 3);
    gate.open();
}

#[test]
fn a_drop_stops_and_waits_for_no_compile() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("a", "text\n");
    site.template("b", "text\n");
    let publisher = site.start(&["a"]);
    site.writer.wait_for("a", "text");
    let held = site.checks.hold("b");
    publisher.set_pages(support::site::specs(&["a", "b"]));
    held.entered();

    let start = Instant::now();
    drop(publisher);

    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(site.writer.file("a").unwrap().contains("NOT LIVE since"));
    held.open();
    assert!(site.writer.file("b").is_none());
}

// ── The yes ─────────────────────────────────────────────────────────────────

#[test]
fn a_page_without_a_yes_sends_nothing() {
    let world = World::new();
    let server = Server::start();
    let site = Site::new(&world, "docs");
    site.template("p", &showing(&server.url("/g"), "1h"));
    let publisher = site.start(&["p"]);

    site.writer.wait_for("p", "waits for a yes");
    settle(&publisher);

    assert_eq!(server.count(), 0);
}

#[test]
fn a_yes_that_goes_away_while_a_compile_runs_takes_the_text_at_once() {
    let world = World::new();
    let server = Server::start();
    let site = Site::new(&world, "docs");
    site.template("p", &deciding(&server.url("/g"), "1h"));
    site.template("q", "text q\n");
    site.template("r", "text r\n");
    site.allow(&["p"]);
    let publisher = site.start(&["p", "q", "r"]);
    site.writer.wait_for("p", "open");
    settle(&publisher);
    // The other two threads of the folder are busy too, so no compile can start.
    let others: Vec<_> = ["q", "r"]
        .iter()
        .map(|page| {
            let hold = site.checks.hold_after(page);
            site.template(page, "another text\n");
            publisher.files_changed(vec![site.path(&format!("_templates/{page}.mds"))]);
            hold.entered();
            hold
        })
        .collect();
    let held = site.checks.hold_after("p");
    site.put("_templates/p.mds", &deciding(&server.url("/g"), "2h"));
    publisher.files_changed(vec![site.path("_templates/p.mds")]);
    held.entered();

    trust::remove(&site.folder).unwrap();
    publisher.grant(Grant::stored(&site.folder));
    // The compile of the old yes is still held.
    let text = site.writer.wait_for("p", "waits for a yes");
    assert!(!text.contains("open"), "{text}");
    held.open();
    others.iter().for_each(|hold| hold.open());
    settle(&publisher);

    assert!(site.writer.file("p").unwrap().contains("waits for a yes"));
    let calls = site.writer.calls("p");
    assert!(
        calls.last().unwrap().contains("waits for a yes"),
        "{calls:?}"
    );
}

#[test]
fn a_yes_that_goes_away_with_no_word_is_found_at_the_next_send() {
    let world = World::new();
    let server = Server::start();
    let site = Site::new(&world, "docs");
    site.template("p", &deciding(&server.url("/g"), "1m"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "open");
    settle(&publisher);

    trust::remove(&site.folder).unwrap();
    pass(&site, &publisher, 50);

    site.writer.wait_for("p", "waits for a yes");
    assert_eq!(server.count(), 1);
}

// ── The compiles of the program ─────────────────────────────────────────────

#[test]
fn a_folder_with_stuck_compiles_leaves_room_for_another_folder() {
    let world = World::new();
    let permits = Permits::new();
    let stuck = Site::new(&world, "stuck");
    let pages = ["a", "b", "c", "d"];
    let held: Vec<_> = pages
        .iter()
        .map(|page| {
            stuck.template(page, "text\n");
            stuck.checks.hold(page)
        })
        .collect();
    let _stuck = stuck.start_with(&permits, &pages);
    stuck.checks.wait_running(3);
    let free = Site::new(&world, "free");
    free.template("x", "text\n");

    let _free = free.start_with(&permits, &["x"]);

    free.writer.wait_for("x", "text");
    assert_eq!(stuck.checks.most(), 3);
    held.iter().for_each(|held| held.open());
}

#[test]
fn at_most_four_compiles_run_in_the_program() {
    let world = World::new();
    let permits = Permits::new();
    let pages = ["a", "b", "c"];
    let held_of = |name: &str| {
        let site = Site::new(&world, name);
        let held: Vec<_> = pages
            .iter()
            .map(|page| {
                site.template(page, "text\n");
                site.checks.hold(page)
            })
            .collect();
        (site, held)
    };
    let (one, first) = held_of("one");
    let (two, second) = held_of("two");
    let _one = one.start_with(&permits, &pages);
    one.checks.wait_running(3);

    let publisher = two.start_with(&permits, &pages);
    two.checks.wait_running(1);
    let waited = publisher
        .published()
        .wait("a", None, Instant::now() + Duration::from_millis(200));

    assert!(matches!(waited, Waited::Same), "{waited:?}");
    assert_eq!((one.checks.most(), two.checks.most()), (3, 1));
    first.iter().chain(&second).for_each(|held| held.open());
}

// ── The hook of the values ──────────────────────────────────────────────────

#[test]
fn the_hook_of_the_values_runs_under_no_lock_of_them() {
    let world = World::new();
    let server = Server::start();
    let clock = Hands::new();
    let mut live = Live::open(&world, "docs", &clock);
    let template = showing(&server.url("/g"), "1h");
    live.allow(&template);
    let requests = live.requests(&template);
    let Live { values, mark, .. } = live;
    let values: Arc<Values> = Arc::new(values);
    let (told, landed) = channel();
    let weak = Arc::downgrade(&values);
    values.on_landed(move |id, result| {
        // Each call of the values takes their lock.
        if let Some(values) = weak.upgrade() {
            let _ = values.due();
        }
        let _ = told.send((id, result.is_ok()));
    });

    let asked = values.ask(mark, "p", &requests[0]).unwrap();

    assert!(asked.is_err(), "the first ask sends");
    assert_eq!(
        landed.recv_timeout(LIMIT).unwrap(),
        (requests[0].id(), true)
    );
    assert!(values.ask(mark, "p", &requests[0]).unwrap().is_ok());
}

#[test]
fn a_yes_that_goes_away_while_the_first_send_runs_shows_that_the_page_needs_one() {
    let world = World::new();
    let gate = Gate::default();
    let held = gate.clone();
    let server = Server::scripted(move |_| {
        held.pass();
        answer("1")
    });
    let site = Site::new(&world, "docs");
    site.template("p", &deciding(&server.url("/g"), "1m"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    server.wait_for(1);

    trust::remove(&site.folder).unwrap();
    gate.open();

    site.writer.wait_for("p", "waits for a yes");
    assert_eq!(server.count(), 1);
    drop(publisher);
}

#[test]
fn a_stop_takes_the_text_of_an_earlier_run_that_it_can_not_check() {
    let world = World::new();
    let gate = Gate::default();
    let held = gate.clone();
    let server = Server::scripted(move |_| {
        held.pass();
        answer("1")
    });
    let site = Site::new(&world, "docs");
    site.template("p", &deciding(&server.url("/g"), "1h"));
    site.allow(&["p"]);
    site.writer
        .write("p", "Confirmed on an earlier day.\n")
        .unwrap();
    let publisher = site.start(&["p"]);
    server.wait_for(1);
    assert_eq!(
        site.writer.file("p").unwrap(),
        "Confirmed on an earlier day.\n"
    );

    assert_eq!(publisher.stop(), Vec::<String>::new());

    let text = site.writer.file("p").unwrap();
    assert!(!text.contains("earlier day"), "{text}");
    gate.open();
}

/// An answer that the template can not use breaks the page only until the next answer.
#[test]
fn a_page_that_an_answer_broke_comes_back_with_the_next_answer() {
    let world = World::new();
    let count = AtomicUsize::new(0);
    let server = Server::scripted(move |_| match count.fetch_add(1, Ordering::SeqCst) {
        1 => reply(
            "200 OK",
            &[("content-type", "application/json")],
            r#"{"other":"1"}"#,
        ),
        _ => answer("1"),
    });
    let site = Site::new(&world, "docs");
    site.template("p", &showing(&server.url("/g"), "1m"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "Confirmed on");
    settle(&publisher);
    pass(&site, &publisher, 50);
    run_until(&site, &publisher, "p", ERROR);
    settle(&publisher);

    pass(&site, &publisher, 50);

    let text = site.writer.wait_for("p", "Confirmed on");
    assert!(text.contains("\n1\n"), "{text}");
}

const ERROR: &str = "The template of this page has an error";

/// Write the template of `p` and tell the publisher.
fn save(site: &Site, publisher: &Publisher, text: &str) {
    site.template("p", text);
    publisher.files_changed(vec![site.path("_templates/p.mds")]);
    settle(publisher);
}

/// Turn the wall clock by less than a second.
fn pass_part(site: &Site, publisher: &Publisher, millis: u64) {
    site.clock
        .set_wall(site.clock.wall() + Duration::from_millis(millis));
    publisher.wake();
    settle(publisher);
}

fn error_of(publisher: &Publisher, page: &str) -> Option<String> {
    let snapshot = publisher.published().snapshot();
    snapshot.page(page).unwrap().error.clone()
}

#[test]
fn a_template_with_an_error_keeps_the_last_good_page_for_one_second() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("p", "good\n");
    let publisher = site.start(&["p"]);
    let good = site.writer.wait_for("p", "good");
    settle(&publisher);

    save(&site, &publisher, "{{ nothing }}\n");
    pass_part(&site, &publisher, 900);

    assert_eq!(site.writer.file("p").unwrap(), good);
    assert_eq!(error_of(&publisher, "p"), None);

    pass_part(&site, &publisher, 100);

    site.writer.wait_for("p", ERROR);
    settle(&publisher);
    assert!(error_of(&publisher, "p").unwrap().contains("nothing"));
    // The page says the error already, so the next good text comes at once.
    save(&site, &publisher, "good again\n");
    site.writer.wait_for("p", "good again");
}

#[test]
fn an_error_that_is_repaired_in_one_second_is_never_on_the_page() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("p", "good\n");
    // The repair is in a file that the last good page did not read.
    site.put("_templates/part.mds", "{{ nothing }}\n");
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "good");
    settle(&publisher);

    save(
        &site,
        &publisher,
        "@import \"./part.mds\" as part\n\n@include part\n",
    );
    pass_part(&site, &publisher, 500);
    site.put("_templates/part.mds", "repaired\n");
    publisher.files_changed(vec![site.path("_templates/part.mds")]);
    settle(&publisher);

    site.writer.wait_for("p", "repaired");
    pass(&site, &publisher, 2);
    let calls = site.writer.calls("p");
    assert!(!calls.iter().any(|text| text.contains(ERROR)), "{calls:?}");
    assert_eq!(error_of(&publisher, "p"), None);
}

#[test]
fn a_second_save_with_an_error_does_not_start_the_second_again() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("p", "good\n");
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "good");
    settle(&publisher);

    save(&site, &publisher, "{{ first }}\n");
    pass_part(&site, &publisher, 600);
    save(&site, &publisher, "{{ second }}\n");
    pass_part(&site, &publisher, 400);

    site.writer.wait_for("p", ERROR);
    settle(&publisher);
    assert!(error_of(&publisher, "p").unwrap().contains("second"));
}

#[test]
fn a_page_with_no_good_text_says_its_error_at_once() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("p", "{{ nothing }}\n");

    let publisher = site.start(&["p"]);

    site.writer.wait_for("p", ERROR);
    settle(&publisher);
}

// ── A yes that can not be read now ──────────────────────────────────────────

/// Wait until the yes of the folder of `site` was read more than `before` times.
#[track_caller]
fn read_after(site: &Site, before: u64) {
    let end = Instant::now() + LIMIT;
    while site.folder.yes_reads() <= before {
        assert!(Instant::now() < end, "the yes is not read");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A page that shows ten values of `server`, each with the lifetime `cache`.
fn ten(server: &Server, cache: &str) -> String {
    let entries: Vec<String> = (0..10)
        .map(|n| {
            format!(
                "g{n}: {{url: '{}', cache: {cache}}}",
                server.url(&format!("/{n}"))
            )
        })
        .collect();
    let body: String = (0..10).map(|n| format!("{{{{g{n}.id}}}} ")).collect();
    page(&entries, &body)
}

#[cfg(unix)]
#[test]
fn a_yes_that_can_not_be_read_for_a_moment_stops_no_refresh() {
    let world = World::new();
    let server = Server::start();
    let site = Site::new(&world, "docs");
    site.template("p", &deciding(&server.url("/g"), "1m"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "open");
    settle(&publisher);

    world.lock_yes(true);
    let reads = site.folder.yes_reads();
    pass(&site, &publisher, 50);
    read_after(&site, reads);
    world.lock_yes(false);
    pass(&site, &publisher, 5);

    server.wait_for(2);
    let calls = site.writer.calls("p");
    assert!(
        calls.iter().all(|text| !text.contains("waits for a yes")),
        "{calls:?}"
    );
}

#[cfg(unix)]
#[test]
fn many_due_values_read_a_yes_that_can_not_be_read_one_time() {
    let world = World::new();
    let server = Server::start();
    let site = Site::new(&world, "docs");
    site.template("p", &ten(&server, "1m"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "1 1 1");
    settle(&publisher);

    world.lock_yes(true);
    let reads = site.folder.yes_reads();
    pass(&site, &publisher, 50);
    read_after(&site, reads);
    std::thread::sleep(Duration::from_millis(100));
    pass(&site, &publisher, 0);

    assert_eq!(site.folder.yes_reads(), reads + 1);
    assert_eq!(server.count(), 10);
}

#[test]
fn a_page_rendered_again_reads_the_yes_no_time() {
    let world = World::new();
    let server = Server::start();
    let site = Site::new(&world, "docs");
    site.template("p", &ten(&server, "forever"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "1 1 1");
    settle(&publisher);
    let reads = site.folder.yes_reads();

    pass(&site, &publisher, 2 * 24 * 60 * 60);

    site.writer.wait_for("p", "Confirmed on 2030-03-19");
    assert_eq!(site.folder.yes_reads(), reads);
    assert_eq!(server.count(), 10);
}

#[test]
fn a_yes_that_was_away_for_a_moment_stops_no_refresh() {
    let world = World::new();
    let gate = Gate::default();
    let server = once_then(&gate, &answer("1"));
    let site = Site::new(&world, "docs");
    site.template("p", &deciding(&server.url("/g"), "1m"));
    site.template("q", "text q\n");
    site.allow(&["p"]);
    let publisher = site.start(&["p", "q"]);
    site.writer.wait_for("p", "open");
    settle(&publisher);
    site.clock.pass(50);
    publisher.wake();
    server.wait_for(2);
    // The publisher is busy with `q` while the answer comes.
    let busy = site.writer.hold("q");
    site.template("q", "another text\n");
    publisher.files_changed(vec![site.path("_templates/q.mds")]);
    busy.entered();

    let yes = world.yes_files().remove(0);
    let away = yes.with_extension("away");
    std::fs::rename(&yes, &away).unwrap();
    let reads = site.folder.yes_reads();
    gate.open();
    read_after(&site, reads);
    std::fs::rename(&away, &yes).unwrap();
    busy.open();

    server.wait_for(3);
}

#[test]
fn a_folder_that_was_away_for_a_moment_keeps_its_yes() {
    let world = World::new();
    let server = Server::start();
    let site = Site::new(&world, "docs");
    site.template("p", &deciding(&server.url("/g"), "1m"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "open");
    settle(&publisher);
    let folder = site.folder.path().to_owned();
    let away = folder.with_extension("away");

    std::fs::rename(&folder, &away).unwrap();
    let reads = site.folder.yes_reads();
    pass(&site, &publisher, 50);
    read_after(&site, reads);
    pass(&site, &publisher, 1);
    std::fs::rename(&away, &folder).unwrap();
    pass(&site, &publisher, 1);

    server.wait_for(2);
    let calls = site.writer.calls("p");
    assert!(
        calls.iter().all(|text| !text.contains("waits for a yes")),
        "{calls:?}"
    );
}

// ── A folder with no room for a request ─────────────────────────────────────

#[test]
fn a_page_whose_values_ended_with_no_room_says_so() {
    let world = World::new();
    let server = Server::start();
    let site = Site::new(&world, "docs");
    site.template("p", &ten(&server, "5s"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "1 1 1");
    settle(&publisher);

    // Ten values of five seconds ask for more than the folder may send. Each turn waits
    // for its requests, so that the test clock does not run ahead of them.
    let end = Instant::now() + LIMIT * 10;
    while server.count() < 600 {
        assert!(Instant::now() < end, "{}", server.count());
        let before = server.count();
        pass(&site, &publisher, 4);
        server.wait_for((before + 10).min(600));
        std::thread::sleep(Duration::from_millis(5));
    }
    pass(&site, &publisher, 10);

    let text = site
        .writer
        .wait_for("p", "the folder sent too many requests");
    assert!(text.contains("OLD: "), "{text}");
    assert!(!text.contains("no answer"), "{text}");
    assert_eq!(server.count(), 600);
}
