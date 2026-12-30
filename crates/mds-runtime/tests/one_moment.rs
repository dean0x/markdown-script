//! One moment for every face: each page of one revision reads the same bytes, a reader
//! sees one revision, and an older revision never comes back.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mds::{compile_virtual_fs, CompileOptions, FileSystem};
use mds_runtime::page::State;
use mds_runtime::publisher::{PageSpec, Publisher};
use mds_runtime::refresh::Clock;
use mds_runtime::snapshot::{Files, PageView, Published, Shown, Snapshot, Waited};
use mds_runtime::trust::Grant;

mod support;
use support::live::{page, Hands};
use support::site::{pass, settle, specs, Held, Site};
use support::{reply, Gate, Server, World};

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
    let state = State::NeedsYes { kept: None };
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
        no_file: None,
        of_list: None,
        asks: None,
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

// ── The publisher ───────────────────────────────────────────────────────────

/// A page that shows one local value.
const LOCAL: &str = "---\ndata:\n  d: ./d.json\n---\n# A\n\n{{d.n}}\n";

fn local_site(world: &World, name: &str) -> Site {
    let site = Site::new(world, name);
    site.template("a", LOCAL);
    site.put("_templates/d.json", r#"{"n": "one"}"#);
    site
}

/// Give the data file of [`local_site`] another value, and tell the publisher.
fn rewrite(site: &Site, publisher: &Publisher, value: &str) {
    site.put("_templates/d.json", &format!(r#"{{"n": "{value}"}}"#));
    publisher.files_changed(vec![site.path("_templates/d.json")]);
}

/// A page that decides by the value of `url`.
fn deciding(url: &str, cache: &str, more: &str) -> String {
    page(
        &[format!("g: {{url: '{url}', cache: {cache}}}")],
        &format!("{more}@if g.id == \"1\":\nopen\n@end\n{{{{g.id}}}}"),
    )
}

/// A server that answers once, and then not before the gate opens.
fn once_then(gate: &Gate) -> Server {
    let (gate, count) = (gate.clone(), AtomicUsize::new(0));
    Server::scripted(move |_| {
        if count.fetch_add(1, Ordering::SeqCst) > 0 {
            gate.pass();
        }
        answer("1")
    })
}

fn answer(id: &str) -> String {
    reply(
        "200 OK",
        &[("content-type", "application/json")],
        &format!(r#"{{"id":"{id}"}}"#),
    )
}

fn shown(publisher: &Publisher, page: &str) -> Shown {
    let snapshot = publisher.published().snapshot();
    snapshot.page(page).unwrap().shown.clone().unwrap()
}

/// Wait on another thread until `page` is not what it is now.
fn waiter(publisher: &Publisher, page: &'static str) -> JoinHandle<Waited> {
    let published = publisher.published();
    let seen = shown(publisher, page).version;
    std::thread::spawn(move || published.wait(page, Some(&seen), soon()))
}

#[test]
fn a_reader_that_waits_reads_the_text_of_the_file() {
    let world = World::new();
    let site = local_site(&world, "docs");
    let publisher = site.start(&["a"]);
    let first = publisher.published().wait("a", None, soon());
    assert!(matches!(first, Waited::Changed(_)), "{first:?}");
    assert!(site.writer.file("a").unwrap().contains("one"));
    assert_eq!(
        &*shown(&publisher, "a").text,
        site.writer.file("a").unwrap()
    );

    let waits = waiter(&publisher, "a");
    rewrite(&site, &publisher, "two");

    let Waited::Changed(page) = waits.join().unwrap() else {
        panic!("the waiter did not wake");
    };
    let text = &page.shown.as_ref().unwrap().text;
    assert!(text.contains("two"), "{text}");
    assert_eq!(&**text, site.writer.file("a").unwrap());
}

#[test]
fn an_older_revision_never_comes_back() {
    let world = World::new();
    let site = local_site(&world, "docs");
    let deciding = "---\ndata:\n  d: ./d.json\n---\n@if d.n != \"\":\n{{d.n}}\n@end\n";
    site.template("a", deciding);
    let publisher = site.start(&["a"]);
    site.writer.wait_for("a", "one");
    settle(&publisher);

    let older = site.checks.hold_after("a");
    rewrite(&site, &publisher, "two");
    older.entered();
    // Nothing tells of this change. The clock reads the files again in a newer round.
    site.put("_templates/d.json", r#"{"n": "three"}"#);
    site.clock.pass(8 * 60);
    publisher.wake();
    site.writer.wait_for("a", "three");
    // The snapshot is switched after the write.
    let end = soon();
    while !shown(&publisher, "a").text.contains("three") {
        assert!(Instant::now() < end, "no reader sees the newer text");
        std::thread::yield_now();
    }
    let newer = shown(&publisher, "a").revision;
    older.open();
    settle(&publisher);

    let calls = site.writer.calls("a");
    assert!(!calls.iter().any(|text| text.contains("two")), "{calls:?}");
    assert!(shown(&publisher, "a").text.contains("three"));
    assert_eq!(shown(&publisher, "a").revision, newer);
}

#[test]
fn the_reader_and_the_file_give_the_same_old_or_new_value() {
    let world = World::new();
    let site = local_site(&world, "docs");
    let publisher = site.start(&["a"]);
    site.writer.wait_for("a", "one");
    settle(&publisher);

    let writes = site.writer.hold("a");
    rewrite(&site, &publisher, "two");
    writes.entered();
    let old = shown(&publisher, "a").text;
    assert!(old.contains("one"), "{old}");
    assert_eq!(&*old, site.writer.file("a").unwrap());
    writes.open();
    settle(&publisher);

    let new = shown(&publisher, "a").text;
    assert!(new.contains("two"), "{new}");
    assert_eq!(&*new, site.writer.file("a").unwrap());
}

#[test]
fn a_source_that_hangs_holds_one_page_and_not_the_others() {
    let world = World::new();
    let gate = Gate::default();
    let server = once_then(&gate);
    let site = local_site(&world, "docs");
    site.template("b", &deciding(&server.url("/g"), "1m", ""));
    site.allow(&["b"]);
    let publisher = site.start(&["a", "b"]);
    let held = site.writer.wait_for("b", "Valid until");
    site.writer.wait_for("a", "one");
    settle(&publisher);
    let end = shown(&publisher, "b").end;

    pass(&site, &publisher, 50);
    server.wait_for(2);
    rewrite(&site, &publisher, "two");
    site.writer.wait_for("a", "two");
    settle(&publisher);

    assert_eq!(site.writer.file("b").unwrap(), held);
    assert_eq!(shown(&publisher, "b").end, end);
    // At the end the text changes, and the source still hangs.
    pass(&site, &publisher, 11);
    let ended = site.writer.wait_for("b", "No answer now.");
    assert!(!ended.contains("open"), "{ended}");
    gate.open();
}

#[test]
fn a_waiter_sleeps_through_a_new_day_and_a_new_end() {
    let world = World::new();
    let server = Server::start();
    let site = local_site(&world, "docs");
    site.template("b", &deciding(&server.url("/g"), "1h", ""));
    site.allow(&["b"]);
    let publisher = site.start(&["a", "b"]);
    site.writer.wait_for("a", "Confirmed on 2030-03-17");
    let first = site.writer.wait_for("b", "Valid until");
    settle(&publisher);
    let (day, end) = (
        shown(&publisher, "a").version,
        shown(&publisher, "b").version,
    );

    // The value of the other page is checked again, and is the same.
    pass(&site, &publisher, 50 * 60);
    server.wait_for(2);
    site.writer
        .wait_for("b", "Valid until 2030-03-17T19:36:40Z");
    // The next day, one hour after its start.
    pass(&site, &publisher, 7 * 3600);
    site.writer.wait_for("a", "Confirmed on 2030-03-18");

    assert_ne!(site.writer.file("b").unwrap(), first);
    let published = publisher.published();
    for (page, seen) in [("a", day), ("b", end)] {
        let waited = published.wait(page, Some(&seen), shortly());
        assert!(matches!(waited, Waited::Same), "{page}: {waited:?}");
    }
}

#[test]
fn a_waiter_wakes_at_an_end_a_fault_a_stop_and_a_removed_yes() {
    let world = World::new();
    let fails = AtomicUsize::new(0);
    let server = Server::scripted(move |_| match fails.fetch_add(1, Ordering::SeqCst) {
        0 => answer("1"),
        _ => reply("500 Internal Server Error", &[], ""),
    });
    let gate = Gate::default();
    let hangs = once_then(&gate);
    let site = local_site(&world, "docs");
    // At its end: the old text of a page with a fault, and no answer of one that hangs.
    site.template(
        "fault",
        &page(
            &[format!("g: {{url: '{}', cache: 1m}}", server.url("/f"))],
            "{{g.id}}",
        ),
    );
    site.template("end", &deciding(&hangs.url("/g"), "1m", ""));
    site.template(
        "yes",
        &page(
            &[format!(
                "g: {{url: '{}', cache: 1h}}",
                Server::start().url("/y")
            )],
            "{{g}}",
        ),
    );
    site.allow(&["fault", "end", "yes"]);
    let publisher = site.start(&["a", "end", "fault", "yes"]);
    for page in ["a", "end", "fault", "yes"] {
        site.writer.wait_for(page, "live page");
    }
    settle(&publisher);

    let (end, fault) = (waiter(&publisher, "end"), waiter(&publisher, "fault"));
    pass(&site, &publisher, 61);
    assert!(changed(end.join().unwrap()) != String::new());
    assert!(changed(fault.join().unwrap()) != String::new());
    site.writer.wait_for("end", "No answer now.");
    site.writer.wait_for("fault", "OLD:");

    let yes = waiter(&publisher, "yes");
    mds_runtime::trust::remove(&site.folder).unwrap();
    publisher.grant(Grant::stored(&site.folder));
    changed(yes.join().unwrap());
    site.writer.wait_for("yes", "waits for a yes");

    let stop = waiter(&publisher, "a");
    publisher.stop();
    changed(stop.join().unwrap());
    site.writer.wait_for("a", "NOT LIVE since");
    gate.open();
}

#[test]
fn a_change_of_files_compiles_only_the_pages_that_can_see_it() {
    let world = World::new();
    let site = local_site(&world, "docs");
    site.template("b", "---\ndata:\n  e: ./e.json\n---\n{{e.n}}\n");
    site.template("c", "---\ndata:\n  f: ./f.json\n---\n{{f.n}}\n");
    site.put("_templates/e.json", r#"{"n": "e"}"#);
    let publisher = site.start(&["a", "b", "c"]);
    site.writer.wait_for("c", "has an error");
    site.writer.wait_for("a", "one");
    site.writer.wait_for("b", "e");
    settle(&publisher);
    let (a, b) = (site.checks.of("a"), site.checks.of("b"));

    site.put("_templates/f.json", r#"{"n": "found"}"#);
    publisher.files_changed(vec![site.path("_templates/f.json")]);
    site.writer.wait_for("c", "found");
    rewrite(&site, &publisher, "two");
    site.writer.wait_for("a", "two");
    settle(&publisher);

    assert!(site.checks.of("a") > a);
    assert_eq!(site.checks.of("b"), b);
}

#[test]
fn a_page_that_leaves_the_list_is_removed() {
    let world = World::new();
    let site = local_site(&world, "docs");
    site.template("b", "text\n");
    let publisher = site.start(&["a", "b"]);
    site.writer.wait_for("b", "text");
    settle(&publisher);

    publisher.set_pages(specs(&["a"]));
    settle(&publisher);

    assert_eq!(site.writer.removed(), ["b"]);
    assert!(publisher.published().snapshot().page("b").is_none());
    assert!(matches!(
        publisher.published().wait("b", None, soon()),
        Waited::Gone
    ));
}

#[test]
fn a_result_that_read_a_changed_file_is_never_shown() {
    let world = World::new();
    let site = local_site(&world, "docs");
    let older = site.checks.hold_after("a");
    let publisher = site.start(&["a"]);
    older.entered();
    rewrite(&site, &publisher, "two");

    older.open();

    site.writer.wait_for("a", "two");
    settle(&publisher);
    let calls = site.writer.calls("a");
    assert!(calls.iter().all(|text| !text.contains("one")), "{calls:?}");
}

#[test]
fn a_value_that_changes_while_its_page_compiles_is_compiled_again() {
    let world = World::new();
    let count = AtomicUsize::new(0);
    let server = Server::scripted(move |_| match count.fetch_add(1, Ordering::SeqCst) {
        0 => answer("first"),
        _ => answer("second"),
    });
    let site = Site::new(&world, "docs");
    let template = page(
        &[format!("g: {{url: '{}', cache: 5s}}", server.url("/g"))],
        "{{g.id}}",
    );
    site.template("a", &template);
    site.template("b", &template);
    site.allow(&["a", "b"]);
    let (asks, compiles) = (site.checks.hold_after("a"), site.checks.hold_after("a"));
    let publisher = site.start(&["a", "b"]);
    asks.entered();
    asks.open();
    compiles.entered();
    site.writer.wait_for("b", "first");
    // The check of the value lands while the compile of `a` is held.
    site.clock.pass(4);
    publisher.wake();
    site.writer.wait_for("b", "second");

    compiles.open();

    site.writer.wait_for("a", "second");
}

#[test]
fn two_pages_of_one_revision_read_one_collection() {
    let world = World::new();
    let root = two_pages(&world);
    fs::create_dir_all(root.join("rules/sub")).unwrap();
    let rule = |text: &str| format!("---\ntype: Rule\n---\n{text}\n");
    fs::write(root.join("rules/a.md"), rule("first")).unwrap();
    fs::write(root.join("rules/sub/b.md"), rule("below")).unwrap();
    let template =
        "---\ndata: {rules: {pages: ./rules}}\n---\n@for rule in rules:\n{{rule.id}} {{rule.body}}\n@end\n";
    fs::write(root.join("a.mds"), template).unwrap();
    fs::write(root.join("b.mds"), template).unwrap();
    let files = Files::new(&root, Hands::new());
    let first = compile(&files, &root.join("a.mds")).unwrap();
    assert!(
        first.contains("first") && first.contains("below"),
        "{first}"
    );

    fs::write(root.join("rules/a.md"), rule("second")).unwrap();

    assert_eq!(compile(&files, &root.join("b.mds")).unwrap(), first);
    assert_eq!(compile(&files, &root.join("a.mds")).unwrap(), first);
    let next = files.without(&[root.join("rules/a.md")]);
    let second = compile(&next, &root.join("b.mds")).unwrap();
    assert!(second.contains("second"), "{second}");
}

#[test]
fn a_page_that_leaves_and_comes_back_takes_no_result_of_its_old_compile() {
    let world = World::new();
    let gate = Gate::default();
    let held = gate.clone();
    let server = Server::scripted(move |_| {
        held.pass();
        answer("new")
    });
    let site = local_site(&world, "docs");
    site.template("w", &deciding(&server.url("/g"), "1h", ""));
    site.allow(&["w"]);
    let older = site.checks.hold_after("a");
    let publisher = site.start(&["a"]);
    older.entered();
    publisher.set_pages(Vec::new());
    publisher.set_pages(vec![PageSpec {
        name: "a".to_owned(),
        template: "_templates/w.mds".to_owned(),
    }]);
    server.wait_for(1);

    older.open();
    settle(&publisher);

    assert_eq!(site.writer.file("a"), None);
    gate.open();
    site.writer.wait_for("a", "new");
}

// ── A change during the rounds of a page ────────────────────────────────────

/// A server that answers each request after the gate opens, and says that it did.
fn after(gate: &Gate) -> (Server, Arc<AtomicBool>) {
    let (gate, answered) = (gate.clone(), Arc::new(AtomicBool::new(false)));
    let said = Arc::clone(&answered);
    let server = Server::scripted(move |_| {
        gate.pass();
        said.store(true, Ordering::SeqCst);
        answer("1")
    });
    (server, answered)
}

/// A file that no round reads changes before, between and in the rounds of a page: the
/// page is made in the two rounds that it needs.
#[test]
fn a_file_that_no_round_reads_does_not_start_the_rounds_again() {
    let world = World::new();
    let gate = Gate::default();
    let (server, _) = after(&gate);
    let site = Site::new(&world, "docs");
    site.template("a", &deciding(&server.url("/g"), "1h", ""));
    site.allow(&["a"]);
    let log = |publisher: &Publisher, line: &str| {
        site.put("_templates/log.txt", line);
        publisher.files_changed(vec![site.path("_templates/log.txt")]);
    };
    let first = site.checks.hold_after("a");
    let publisher = site.start(&["a"]);
    first.entered();
    log(&publisher, "one");
    let second = site.checks.hold_after("a");
    first.open();
    server.wait_for(1);
    log(&publisher, "two");
    gate.open();
    second.entered();
    log(&publisher, "three");
    second.open();

    site.writer.wait_for("a", "open");
    settle(&publisher);
    assert_eq!(site.checks.of("a"), 2);
}

/// Whether `text` has words of the files of both times.
fn mixed(text: &str) -> bool {
    text.contains("alpha") && text.contains("omega")
}

/// A file that the first round read changes while the page waits for its value: no text
/// holds a word of the old files beside one of the new files.
#[test]
fn a_file_that_an_earlier_round_read_changes_and_no_text_mixes_old_and_new() {
    let world = World::new();
    let gate = Gate::default();
    let (server, _) = after(&gate);
    let site = Site::new(&world, "docs");
    let words = |word: &str| format!("@define word():\n{word}\n@end\n\n@export word\n");
    site.put("_templates/w.mds", &words("alpha"));
    site.put("_templates/d.json", r#"{"n": "alpha"}"#);
    let template = format!(
        "---\ndata:\n  g: {{url: '{}', cache: 1h}}\n  d: ./d.json\n---\n\
         @import \"./w.mds\"\n\n{{{{g.id}}}} {{{{word()}}}} {{{{d.n}}}}\n",
        server.url("/g")
    );
    site.template("a", &template);
    site.allow(&["a"]);
    let publisher = site.start(&["a"]);
    server.wait_for(1);

    site.put("_templates/w.mds", &words("omega"));
    site.put("_templates/d.json", r#"{"n": "omega"}"#);
    publisher.files_changed(vec![
        site.path("_templates/w.mds"),
        site.path("_templates/d.json"),
    ]);
    gate.open();

    site.writer.wait_for("a", "1 omega omega");
    settle(&publisher);
    let calls = site.writer.calls("a");
    assert!(!calls.iter().any(|text| mixed(text)), "{calls:?}");
}

/// The page waits for a value that its new template does not ask for: it does not wait
/// for that value any more.
#[test]
fn a_change_of_a_read_file_does_not_wait_for_the_value_of_the_old_rounds() {
    let world = World::new();
    let gate = Gate::default();
    let (server, answered) = after(&gate);
    let site = Site::new(&world, "docs");
    site.template("a", &deciding(&server.url("/g"), "1h", ""));
    site.allow(&["a"]);
    let publisher = site.start(&["a"]);
    server.wait_for(1);

    site.template("a", "no value now\n");
    publisher.files_changed(vec![site.path("_templates/a.mds")]);

    site.writer.wait_for("a", "no value now");
    assert!(!answered.load(Ordering::SeqCst), "the value came first");
    gate.open();
}

/// A change before the first round of a page starts takes the place of that round.
#[test]
fn a_change_before_the_first_round_starts_adds_no_round() {
    let world = World::new();
    let site = local_site(&world, "docs");
    for page in ["0", "1", "2"] {
        site.template(page, "text\n");
    }
    let holds = ["0", "1", "2"].map(|page| site.checks.hold(page));
    let publisher = site.start(&["0", "1", "2", "a"]);
    holds.iter().for_each(Held::entered);

    rewrite(&site, &publisher, "two");
    // The publisher took the change when it takes the page that is listed after it.
    site.template("b", "later\n");
    publisher.set_pages(specs(&["0", "1", "2", "a", "b"]));
    let end = soon();
    while publisher.published().snapshot().page("b").is_none() {
        assert!(Instant::now() < end, "the change is not taken");
        std::thread::yield_now();
    }
    holds.iter().for_each(Held::open);

    site.writer.wait_for("a", "two");
    settle(&publisher);
    assert_eq!(site.checks.of("a"), 1);
}

/// A round that a newer one replaced reads a file of its older files beside one that
/// changed since: its text is not shown.
#[test]
fn a_replaced_round_shows_nothing_when_a_file_changed_since_it_started() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    let put = |name: &str, word: &str| {
        site.put(
            &format!("_templates/{name}.json"),
            &format!(r#"{{"n": "{word}"}}"#),
        );
        site.path(&format!("_templates/{name}.json"))
    };
    put("d", "alpha");
    put("e", "alpha");
    let template = "---\ndata:\n  d: ./d.json\n  e: ./e.json\n---\n\
                    @if d.n != \"\":\n{{d.n}} {{e.n}}\n@end\n";
    site.template("a", template);
    site.template("x", "text\n");
    // With the two rounds of `a`, this page takes each compile thread of the folder.
    let beside = site.checks.hold("x");
    let publisher = site.start(&["a", "x"]);
    beside.entered();
    site.writer.wait_for("a", "alpha alpha");

    let older = site.checks.hold("a");
    publisher.files_changed(vec![put("d", "alpha")]);
    older.entered();
    // The local files are read again by the clock: a second round runs beside the first.
    let newer = site.checks.hold("a");
    site.clock.pass(8 * 60);
    publisher.wake();
    newer.entered();
    publisher.files_changed(vec![put("d", "omega"), put("e", "omega")]);
    older.open();
    // Only the thread of the older round is free: it takes this page after it gave its
    // result to the publisher.
    site.template("b", "later\n");
    publisher.set_pages(specs(&["a", "b", "x"]));
    site.writer.wait_for("b", "later");
    let calls = site.writer.calls("a");
    assert!(!calls.iter().any(|text| mixed(text)), "{calls:?}");
    newer.open();
    beside.open();

    site.writer.wait_for("a", "omega omega");
    settle(&publisher);
    let calls = site.writer.calls("a");
    assert!(!calls.iter().any(|text| mixed(text)), "{calls:?}");
}
