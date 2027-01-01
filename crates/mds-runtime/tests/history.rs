//! The record of the changes of a live folder: what it holds, how long, and what it never
//! holds. Each state folder is in a temporary folder with a given base.

mod support;

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use mds_runtime::history::{changes_of, Change, Field, MAX_CHANGES, MAX_SIDE_CHARS};
use mds_runtime::publisher::Publisher;
use mds_runtime::refresh::Clock as _;
use mds_runtime::snapshot::Waited;
use mds_runtime::Engine;
use support::running::until;
use support::site::{pass, settle, shown, Site, LIMIT};
use support::{reply, Gate, Server, World};

const DAY: u64 = 24 * 60 * 60;

/// The headers that an answer has besides its type, and its body.
type Said = (Vec<(String, String)>, String);

/// A source whose answer a test sets.
struct Source {
    server: Server,
    now: Arc<Mutex<Said>>,
    /// Set: each answer waits at this door.
    door: Arc<Mutex<Option<Gate>>>,
}

impl Source {
    fn new(body: &str) -> Self {
        let now = Arc::new(Mutex::new((Vec::new(), body.to_owned())));
        let answer = Arc::clone(&now);
        let door = Arc::new(Mutex::new(None::<Gate>));
        let at = Arc::clone(&door);
        let server = Server::scripted(move |_| {
            let gate = at.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.pass();
            }
            let (headers, body): Said = answer.lock().unwrap().clone();
            let mut all = vec![("content-type", "application/json")];
            all.extend(
                headers
                    .iter()
                    .map(|(name, value)| (name.as_str(), value.as_str())),
            );
            reply("200 OK", &all, &body)
        });
        Self { server, now, door }
    }

    fn says(&self, body: &str) {
        self.now.lock().unwrap().1 = body.to_owned();
    }

    fn sends(&self, name: &str, value: &str) {
        let header = (name.to_owned(), value.to_owned());
        self.now.lock().unwrap().0 = vec![header];
    }

    /// A template whose entry `v` reads this source, with `text` as its body.
    fn template(&self, text: &str) -> String {
        let url = self.server.url("/v");
        format!("---\ndata:\n  v: {{url: '{url}', cache: 1m}}\n---\n{text}\n")
    }

    fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.server.port)
    }
}

/// A site with the page `page` of `text` that reads `source`, with a yes.
fn site(world: &World, source: &Source, text: &str) -> Site {
    let site = Site::new(world, "notes");
    site.template("page", &source.template(text));
    site.allow(&["page"]);
    site
}

/// The clock passes the end of the value, and the page shows `part` of the new answer.
#[track_caller]
fn next(site: &Site, publisher: &Publisher, part: &str) {
    pass(site, publisher, 61);
    site.writer.wait_for("page", part);
    settle(publisher);
}

/// The clock passes the end of the value, and the source is asked `count` times in all.
#[track_caller]
fn asked_again(site: &Site, publisher: &Publisher, source: &Source, count: usize) {
    pass(site, publisher, 61);
    source.server.wait_for(count);
    // The answer lands some time after its request went.
    std::thread::sleep(Duration::from_millis(200));
    settle(publisher);
}

fn changes(site: &Site) -> Vec<Change> {
    changes_of(&site.folder, site.clock.wall()).unwrap()
}

fn field(path: &str, before: &str, after: &str) -> Field {
    Field {
        path: path.to_owned(),
        before: Some(before.to_owned()),
        after: Some(after.to_owned()),
    }
}

/// The files of the records of changes.
fn records(world: &World) -> Vec<PathBuf> {
    let files = world.state_files().into_iter();
    files
        .filter(|path| {
            path.parent()
                .is_some_and(|folder| folder.ends_with("history"))
        })
        .collect()
}

/// The text of each record of changes.
fn recorded(world: &World) -> String {
    records(world)
        .iter()
        .map(|path| fs::read_to_string(path).unwrap())
        .collect()
}

const SHOWN: &str = "Gate: {{v.state}}";

#[test]
fn a_change_of_a_value_is_recorded_with_its_fields() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"green","n":1}"#));
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: green");
    settle(&publisher);
    assert_eq!(changes(&site), [], "the first text is no change");

    source.says(r#"{"state":"red","n":1,"why":["a","b"]}"#);
    next(&site, &publisher, "Gate: red");
    let got = changes(&site);
    assert_eq!(
        got,
        [Change {
            at: site.clock.wall(),
            page: "page".to_owned(),
            entry: "v".to_owned(),
            origin: source.origin(),
            fields: vec![
                field("state", "\"green\"", "\"red\""),
                Field {
                    path: "why".to_owned(),
                    before: None,
                    after: Some("[\"a\",\"b\"]".to_owned()),
                },
            ],
            more: 0,
            uncounted: false,
        }]
    );

    source.says(r#"{"state":"red","why":["a","c"]}"#);
    site.template("page", &source.template("Gate: {{v.state}} {{v.why}}"));
    publisher.files_changed(vec![site.path("_templates/page.mds")]);
    next(&site, &publisher, "a, c");
    let got = changes(&site);
    assert_eq!(got.len(), 2, "{got:?}");
    let gone = Field {
        path: "n".to_owned(),
        before: Some("1".to_owned()),
        after: None,
    };
    assert_eq!(got[0].fields, [gone, field("why[1]", "\"b\"", "\"c\"")]);
}

#[test]
fn a_new_time_a_new_template_and_a_value_that_no_page_shows_are_no_change() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"green","n":1}"#));
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: green");
    settle(&publisher);

    // The same value, checked again.
    asked_again(&site, &publisher, &source, 2);
    // A value that changes and that the page does not show.
    source.says(r#"{"state":"green","n":2}"#);
    asked_again(&site, &publisher, &source, 3);
    // Another text of the same value.
    site.template("page", &source.template("Now: {{v.state}}"));
    publisher.files_changed(vec![site.path("_templates/page.mds")]);
    site.writer.wait_for("page", "Now: green");
    settle(&publisher);
    assert_eq!(changes(&site), []);

    // Control: a value that the page shows is one.
    source.says(r#"{"state":"red","n":2}"#);
    next(&site, &publisher, "Now: red");
    assert_eq!(changes(&site).len(), 1);
}

#[test]
fn the_21st_change_of_an_entry_drops_the_oldest() {
    let (world, source) = (World::new(), Source::new(r#"{"n":0}"#));
    let site = site(&world, &source, "n {{v.n}};");
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "n 0;");
    settle(&publisher);
    for n in 1..=MAX_CHANGES + 1 {
        source.says(&format!(r#"{{"n":{n}}}"#));
        next(&site, &publisher, &format!("n {n};"));
        assert_eq!(changes(&site).len(), n.min(MAX_CHANGES), "after {n}");
    }
    let got = changes(&site);
    assert_eq!(got[0].fields, [field("n", "20", "21")], "the newest first");
    assert_eq!(got[MAX_CHANGES - 1].fields, [field("n", "1", "2")]);
    assert!(!recorded(&world).contains(r#""before":"0""#), "it stays");
}

#[test]
fn a_change_goes_after_30_days() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"green"}"#));
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: green");
    settle(&publisher);
    source.says(r#"{"state":"amber"}"#);
    next(&site, &publisher, "Gate: amber");
    let first = changes(&site);
    assert_eq!(first.len(), 1);

    // A reader does not show a change that is too old, also with no new write.
    let at = first[0].at;
    let day = Duration::from_secs(DAY);
    assert_eq!(changes_of(&site.folder, at + day * 30).unwrap().len(), 1);
    assert_eq!(changes_of(&site.folder, at + day * 31).unwrap(), []);
    assert!(recorded(&world).contains("green"));

    // The next write drops it from the file.
    pass(&site, &publisher, 31 * DAY);
    source.says(r#"{"state":"red"}"#);
    next(&site, &publisher, "Gate: red");
    assert_eq!(changes(&site).len(), 1);
    assert!(!recorded(&world).contains("green"), "it stays in the file");
}

#[test]
fn a_start_sweeps_the_changes_that_are_too_old() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"green"}"#));
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: green");
    settle(&publisher);
    source.says(r#"{"state":"red"}"#);
    next(&site, &publisher, "Gate: red");
    drop(publisher);
    assert!(recorded(&world).contains("green"), "control");

    site.clock.pass(31 * DAY);
    // No page is listed: the sweep is of each file.
    let publisher = site.start(&[]);
    settle(&publisher);
    assert!(!recorded(&world).contains("green"), "it stays in the file");
}

#[test]
fn a_value_that_the_server_keeps_out_of_stores_gives_only_changed() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"invented-green"}"#));
    source.sends("cache-control", "no-store");
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: invented-green");
    settle(&publisher);
    source.says(r#"{"state":"invented-red"}"#);
    next(&site, &publisher, "Gate: invented-red");
    let got = changes(&site);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!((got[0].fields.len(), got[0].more), (0, 0));
    let text = recorded(&world);
    assert!(!text.contains("invented-"), "the record holds the value");
}

#[test]
fn one_side_in_memory_only_is_enough_for_only_changed() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"invented-green"}"#));
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: invented-green");
    settle(&publisher);

    // The old value has a file, the new one has none.
    source.sends("cache-control", "no-store");
    source.says(r#"{"state":"invented-amber"}"#);
    next(&site, &publisher, "Gate: invented-amber");
    // The old value has none, the new one has a file.
    source.sends("cache-control", "max-age=60");
    source.says(r#"{"state":"invented-red"}"#);
    next(&site, &publisher, "Gate: invented-red");
    let got = changes(&site);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.iter().all(|change| change.fields.is_empty()), "{got:?}");
    let text = recorded(&world);
    assert!(!text.contains("invented-"), "the record holds a value");
}

#[test]
fn a_change_between_two_runs_of_the_program_is_recorded() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"green"}"#));
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: green");
    settle(&publisher);
    drop(publisher);
    assert!(
        site.writer.file("page").unwrap().contains("NOT LIVE"),
        "the stop wrote its text"
    );

    source.says(r#"{"state":"red"}"#);
    site.clock.pass(61);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: red");
    settle(&publisher);
    let got = changes(&site);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].fields, [field("state", "\"green\"", "\"red\"")]);
}

#[test]
fn a_restart_with_the_same_value_records_nothing() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"green"}"#));
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: green");
    settle(&publisher);
    drop(publisher);

    let publisher = site.start(&["page"]);
    shown(&publisher, "page", "Gate: green");
    settle(&publisher);
    assert_eq!(changes(&site), []);
}

#[test]
fn a_page_that_was_not_written_records_its_change_when_it_is() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"green"}"#));
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: green");
    settle(&publisher);

    site.writer.refuse("page");
    source.says(r#"{"state":"red"}"#);
    let calls = site.writer.count();
    asked_again(&site, &publisher, &source, 2);
    assert!(site.writer.count() > calls, "no write was tried");
    assert_eq!(changes(&site), [], "a text that no file has");

    site.writer.accept("page");
    pass(&site, &publisher, 30);
    site.writer.wait_for("page", "Gate: red");
    settle(&publisher);
    assert_eq!(changes(&site).len(), 1);
}

#[test]
fn a_record_that_can_not_be_written_stops_no_page() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"green"}"#));
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: green");
    settle(&publisher);
    // A folder is at the name of the record, so no write of it can work.
    let record = records(&world).pop().expect("a record of the first text");
    fs::remove_file(&record).unwrap();
    fs::create_dir(&record).unwrap();

    source.says(r#"{"state":"red"}"#);
    next(&site, &publisher, "Gate: red");
    assert_eq!(changes(&site), []);
    let view = publisher
        .published()
        .snapshot()
        .page("page")
        .unwrap()
        .clone();
    assert_eq!(view.error, None, "the page says nothing of the record");

    fs::remove_dir(&record).unwrap();
    source.says(r#"{"state":"amber"}"#);
    next(&site, &publisher, "Gate: amber");
    let got = changes(&site);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].fields, [field("state", "\"red\"", "\"amber\"")]);
}

#[test]
fn a_damaged_record_is_an_empty_one() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"green"}"#));
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: green");
    settle(&publisher);
    source.says(r#"{"state":"red"}"#);
    next(&site, &publisher, "Gate: red");
    let record = records(&world).pop().unwrap();
    let good = fs::read(&record).unwrap();
    assert_eq!(changes(&site).len(), 1, "control");

    for damaged in [&good[..good.len() / 2], b"{}".as_slice(), &[b'x'; 2 << 20]] {
        fs::write(&record, damaged).unwrap();
        assert_eq!(changes(&site), []);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::write(&record, &good).unwrap();
        fs::set_permissions(&record, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(changes(&site), [], "a file that others can read");
    }
}

#[cfg(unix)]
#[test]
fn a_record_is_for_its_owner_alone() {
    use std::os::unix::fs::PermissionsExt as _;

    let (world, source) = (World::new(), Source::new(r#"{"state":"green"}"#));
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: green");
    settle(&publisher);
    let files = records(&world);
    assert_eq!(files.len(), 1, "{files:?}");
    let mode = fs::metadata(&files[0]).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

/// A side of a field is one short line with no control character but a tab, which the
/// safe text function keeps.
#[track_caller]
fn assert_safe(text: &str) {
    assert!(text.chars().count() <= MAX_SIDE_CHARS, "{}", text.len());
    let control = |c: char| c.is_control() && c != '\t';
    assert!(!text.chars().any(control), "a control character");
}

#[test]
fn control_characters_and_long_texts_are_made_safe_and_short() {
    let long = "é".repeat(5000);
    let (world, source) = (World::new(), Source::new(r#"{"state":"green"}"#));
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: green");
    settle(&publisher);
    // A newline and a tab, which JSON writes with a backslash: the core refuses each
    // other control character of a value.
    let body = format!(r#"{{"state":"red","a\n\tb":"one\ntwo\tthree{long}"}}"#);
    source.says(&body);
    next(&site, &publisher, "Gate: red");
    let got = changes(&site);
    let fields = &got[0].fields;
    assert_eq!(fields.len(), 2, "{fields:?}");
    for field in fields {
        assert_safe(&field.path);
        assert_safe(field.after.as_deref().unwrap());
    }
    let added = fields.iter().find(|field| field.before.is_none()).unwrap();
    assert!(
        added.after.as_deref().unwrap().ends_with("..."),
        "{added:?}"
    );
}

#[test]
fn a_wide_value_and_a_deep_value_have_a_bound() {
    let wide = |n: usize| {
        let keys: Vec<String> = (0..30_000).map(|key| format!(r#""k{key}":{n}"#)).collect();
        format!(r#"{{"n":{n},"wide":{{{}}}}}"#, keys.join(","))
    };
    let (world, source) = (World::new(), Source::new(&wide(1)));
    let site = site(&world, &source, "n {{v.n}};");
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "n 1;");
    settle(&publisher);
    source.says(&wide(2));
    next(&site, &publisher, "n 2;");
    let got = changes(&site);
    assert_eq!(got[0].fields.len(), 5, "{got:?}");
    assert!(got[0].uncounted && got[0].more > 1000, "{got:?}");

    // Deeper than the walk goes. The template shows `n` alone.
    let deep = |n: usize, end: &str| {
        let (open, close) = ("[".repeat(50), "]".repeat(50));
        format!(r#"{{"n":{n},"deep":{open}{end}{close}}}"#)
    };
    source.says(&deep(3, "1"));
    next(&site, &publisher, "n 3;");
    source.says(&deep(4, "2"));
    next(&site, &publisher, "n 4;");
    let got = changes(&site);
    assert_eq!(got[0].fields.len(), 2, "{got:?}");
    let below = got[0]
        .fields
        .iter()
        .find(|field| field.path != "n")
        .unwrap();
    assert!(below.path.starts_with("deep[0][0]"), "{below:?}");
    assert!(below.path.matches('[').count() < 50, "{below:?}");
    assert_safe(&below.path);
}

/// The answer on demand reads a value, and each first text of a page with a value writes
/// a record, so a record of this answer would be here.
#[test]
fn an_answer_on_demand_writes_no_record() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"green"}"#));
    let url = source.server.url("/v");
    let site = Site::new(&world, "notes");
    site.template(
        "page",
        &format!(
            "---\ndata:\n  v: {{url: '{url}', cache: 1m}}\nask:\n  service: text\n---\n\
             {{{{ask.service}}}}: {{{{v.state}}}}\n"
        ),
    );
    site.allow(&["page"]);
    let publisher = site.start(&["page"]);
    settle(&publisher);
    let answers = [("service".to_owned(), "billing".to_owned())];
    let held = publisher
        .ask_answer("page", &answers, Instant::now() + LIMIT)
        .expect("an answer");
    until("no text of the answer", || {
        let view = publisher
            .published()
            .wait_answer(&held, None, Instant::now() + LIMIT);
        let shown = matches!(view, Waited::Changed(view) if view.shown.as_ref().is_some_and(|shown| {
            shown.text.contains("billing: green")
        }));
        shown.then_some(())
    });
    settle(&publisher);
    assert_eq!(changes(&site), []);
    assert_eq!(records(&world), Vec::<PathBuf>::new());
}

#[test]
fn a_library_engine_writes_no_record() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"green"}"#));
    let site = site(&world, &source, SHOWN);
    let base = world.temp.path().join("base");
    let variables = |name: &str| {
        matches!(name, "HOME" | "XDG_STATE_HOME" | "LOCALAPPDATA")
            .then(|| base.clone().into_os_string())
    };
    let engine = Engine::open_from(
        variables,
        site.clock.clone(),
        site.folder.path(),
        Default::default(),
    )
    .unwrap();
    let first = engine.read("page.md", &[]).map(|reading| reading.text);
    assert!(
        matches!(&first, Ok(text) if text.contains("Gate: green")),
        "{first:?}"
    );
    source.says(r#"{"state":"red"}"#);
    site.clock.pass(61);
    let end = Instant::now() + LIMIT;
    loop {
        let read = engine.read("page.md", &[]);
        if read.is_ok_and(|reading| reading.text.contains("Gate: red")) {
            break;
        }
        assert!(Instant::now() < end, "no new value");
        std::thread::sleep(Duration::from_millis(10));
    }
    engine.close();
    assert_eq!(records(&world), Vec::<PathBuf>::new());
}

/// The answer lands while a text of the value before is written, so the store has another
/// answer than the text shows. The next text of the page has the change, with its fields.
#[test]
fn an_answer_that_lands_while_the_page_is_written_keeps_its_fields() {
    let (world, source) = (World::new(), Source::new(r#"{"state":"green"}"#));
    let site = site(&world, &source, SHOWN);
    let publisher = site.start(&["page"]);
    site.writer.wait_for("page", "Gate: green");
    settle(&publisher);

    // The compile of a new template is held, then the new value is asked for.
    let compile = site.checks.hold_after("page");
    site.template("page", &source.template("Now: {{v.state}}"));
    publisher.files_changed(vec![site.path("_templates/page.mds")]);
    compile.entered();
    let gate = Gate::default();
    *source.door.lock().unwrap() = Some(gate.clone());
    source.says(r#"{"state":"red"}"#);
    site.clock.pass(61);
    publisher.wake();
    source.server.wait_for(2);

    // The write of the old value is held while the new one lands.
    let write = site.writer.hold("page");
    compile.open();
    write.entered();
    gate.open();
    // The answer lands some time after its door opened.
    std::thread::sleep(Duration::from_millis(300));
    write.open();
    site.writer.wait_for("page", "Now: red");
    settle(&publisher);

    let calls = site.writer.calls("page");
    assert!(
        calls.iter().any(|text| text.contains("Now: green")),
        "no text of the replaced value was written"
    );
    let got = changes(&site);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].fields, [field("state", "\"green\"", "\"red\"")]);
}
