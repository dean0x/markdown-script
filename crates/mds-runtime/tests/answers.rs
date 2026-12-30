//! A page for each answer: the names, the list page, and how the answer pages live.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mds_runtime::answers::{
    answer_page, answer_text, command, line, link, list_text, no_page, one_line, parts_of, summary,
    BadName, NoPage, MAX_PAGES, MAX_SUMMARY,
};
use mds_runtime::page::{Left, State};
use mds_runtime::publisher::{PageSpec, PageWriter as _, Publisher};
use mds_runtime::refresh::Clock as _;
use mds_runtime::snapshot::Shown;
use mds_runtime::trust::{self, Grant};

mod support;
use support::site::{pass, run_until, settle, Site, LIMIT};
use support::{reply, Gate, Server, World};

// ── Names ───────────────────────────────────────────────────────────────────

#[test]
fn an_answer_page_is_below_its_list_and_starts_with_the_question() {
    assert_eq!(
        answer_page("deploy", "service", "billing").unwrap(),
        "deploy/service-billing"
    );
    assert_eq!(
        answer_page("ops/deploy", "service", "billing").unwrap(),
        "ops/deploy/service-billing"
    );
    assert_eq!(
        parts_of("ops/deploy", "ops/deploy/service-a-b"),
        Some(("service", "a-b"))
    );
    assert_eq!(parts_of("deploy", "deploy/other"), None);
    assert_eq!(parts_of("deploy", "deploy/a/service-b"), None);
    assert_eq!(parts_of("deploy", "deployed/service-b"), None);
    assert_eq!(parts_of("deploy", "deploy/service-.."), None);
}

#[test]
fn a_name_that_is_not_safe_in_a_file_name_has_no_page() {
    let long = "a".repeat(65);
    for choice in [
        "",
        ".",
        "..",
        "a/b",
        "a\\b",
        "a b",
        "Big",
        "a.b",
        "-x",
        "_x",
        "**x**",
        "<!--",
        "é",
        "a\nb",
        long.as_str(),
    ] {
        assert_eq!(
            answer_page("p", "q", choice),
            Err(BadName::Choice),
            "{choice:?}"
        );
    }
    for choice in ["con", "prn", "aux", "nul", "com1", "com9", "lpt1", "lpt9"] {
        assert_eq!(
            answer_page("p", "q", choice),
            Err(BadName::Device),
            "{choice}"
        );
    }
    for choice in ["a", "0", "com0", "com10", "console", "a_b-c", &long[1..]] {
        assert!(answer_page("p", "q", choice).is_ok(), "{choice}");
    }
    for question in ["", "a b", "a-b", "../x", long.as_str()] {
        assert_eq!(
            answer_page("p", question, "a"),
            Err(BadName::Question),
            "{question:?}"
        );
    }
    assert!(answer_page("p", "Service_2", "a").is_ok());
}

// ── The short text ──────────────────────────────────────────────────────────

#[test]
fn the_short_text_is_the_first_paragraph_after_the_header_and_the_heading() {
    let cases = [
        ("Ship it.\n", "Ship it."),
        ("# Deploy\n\nShip it.\nNow.\n\nNot this.\n", "Ship it. Now."),
        ("---\nt: 1\n---\n\n# Deploy\nShip it.\n", "Ship it."),
        ("Deploy\n======\n\nShip it.\n", "Ship it."),
        ("Ship it.\r\n\r\nMore.\r\n", "Ship it."),
        ("# Deploy\n\nShip it.\n- one\n", "Ship it."),
        ("# Deploy\n\nShip it.\n## Next\n", "Ship it."),
        ("**No.** Wait.\n", "**No.** Wait."),
    ];
    for (body, short) in cases {
        assert_eq!(summary(body).as_deref(), Some(short), "{body:?}");
    }
}

#[test]
fn a_block_that_is_no_paragraph_has_no_short_text() {
    for block in [
        "- one\n- two",
        "* one",
        "+ one",
        "1. one",
        "2) one",
        "| a | b |\n|---|---|",
        "a | b\n--|--",
        "```\ncode\n```",
        "~~~\ncode\n~~~",
        "    code",
        "> a quote",
        "<div>x</div>",
        "## A second heading",
        "A second heading\n---",
        "***",
        "A comment <!-- starts here.",
        "",
    ] {
        let body = format!("# Deploy\n\n{block}\n\nA paragraph.\n");
        let expected = block.is_empty().then(|| "A paragraph.".to_owned());
        assert_eq!(summary(&body), expected, "{block:?}");
    }
    assert_eq!(summary("# Deploy\n"), None);
}

#[test]
fn a_paragraph_is_never_cut() {
    let fits = "é".repeat(MAX_SUMMARY);
    assert_eq!(summary(&fits).as_deref(), Some(fits.as_str()));
    assert_eq!(summary(&format!("{fits}x")), None);
}

// ── The lines of a list ─────────────────────────────────────────────────────

#[test]
fn a_link_is_relative_to_the_file_of_the_list() {
    assert_eq!(
        link("deploy", "deploy/service-billing"),
        "deploy/service-billing.md"
    );
    assert_eq!(
        link("ops/deploy", "ops/deploy/service-billing"),
        "deploy/service-billing.md"
    );
    assert_eq!(
        link("a/my page (1)", "a/my page (1)/q-x"),
        "my%20page%20%281%29/q-x.md"
    );
}

#[test]
fn a_list_has_a_heading_and_one_line_for_each_name() {
    let lines = [
        line("billing", Some("deploy/service-billing.md"), "Ship it."),
        line("search", None, "No answer yet."),
    ];
    assert_eq!(
        list_text("deploy", "service", &lines),
        "# deploy: one answer for each service\n\n\
         - [billing](deploy/service-billing.md): Ship it.\n\
         - search: No answer yet.\n"
    );
}

#[test]
fn a_name_with_no_page_has_a_safe_line_and_no_link() {
    for choice in ["**x**", "<!-- x", "[a](b)", "# x", "a\nb"] {
        let line = no_page(choice, &NoPage::Bad(BadName::Choice));
        assert!(line.starts_with("- "), "{line}");
        assert!(!line.contains('\n'), "{line}");
        for mark in ["<!--", "](", "- # "] {
            assert!(!line.contains(mark), "{line}");
        }
    }
    assert!(no_page("x", &NoPage::Taken("d/q-x".to_owned())).contains("d/q-x"));
    assert!(no_page("x", &NoPage::Full).contains("too many pages"));
}

#[test]
fn the_command_names_each_question_and_quotes_a_page_name() {
    let questions = ["service".to_owned(), "env".to_owned()];
    assert_eq!(
        command("ops/deploy", &questions).as_deref(),
        Some("mds read ops/deploy.md --ask service=VALUE --ask env=VALUE")
    );
    assert_eq!(
        command("my team's", &questions[..1]).as_deref(),
        Some("mds read \"my team's.md\" --ask service=VALUE")
    );
    assert_eq!(command("a $(x)", &questions[..1]), None);
}

#[test]
fn an_answer_that_is_not_there_says_why() {
    let now = UNIX_EPOCH + Duration::from_secs(1_798_459_200);
    let (yet, end) = answer_text(None::<&Shown>, false, now);
    assert_eq!((yet.as_str(), end), ("No answer yet.", None::<SystemTime>));
    let (failed, _) = answer_text(None, true, now);
    assert!(failed.contains("mds status"), "{failed}");
}

#[test]
fn a_name_that_left_is_shown_as_it_is() {
    let since = UNIX_EPOCH + Duration::from_secs(1_798_459_200);
    let state = State::Left(Left {
        question: "service".to_owned(),
        choice: "a_b-_c".to_owned(),
        since,
    });
    assert_eq!(
        one_line(&state),
        "No answer now. `a_b-_c` is no longer in the list of `service`, since \
         2026-12-28T12:00:00Z. Do not use an earlier copy."
    );
    assert!(!format!("{state:?}").contains("a_b"), "{state:?}");
}

// ── The publisher ───────────────────────────────────────────────────────────

/// A source with the list of the services and one gate for each.
struct Ops {
    server: Server,
    /// The JSON array of the services.
    services: Arc<Mutex<String>>,
    /// The paths that have no good answer now.
    broken: Arc<Mutex<HashSet<String>>>,
    /// The round that each gate names.
    round: Arc<AtomicUsize>,
    /// Holds each answer of a gate while it is shut.
    hangs: Arc<Mutex<Option<Gate>>>,
}

impl Ops {
    fn new(services: &[&str]) -> Self {
        let services = Arc::new(Mutex::new(json(services)));
        let broken: Arc<Mutex<HashSet<String>>> = Arc::default();
        let round = Arc::new(AtomicUsize::new(1));
        let hangs: Arc<Mutex<Option<Gate>>> = Arc::default();
        let (list, bad, now, held) = (
            Arc::clone(&services),
            Arc::clone(&broken),
            Arc::clone(&round),
            Arc::clone(&hangs),
        );
        let server = Server::scripted(move |head| {
            let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
            if bad.lock().unwrap().contains(&path) {
                return reply("404 Not Found", &[], "");
            }
            let body = match path.strip_prefix("/gate/") {
                Some(name) => {
                    let gate = held.lock().unwrap().clone();
                    if let Some(gate) = gate {
                        gate.pass();
                    }
                    format!(
                        r#"{{"state":"open {name} {}"}}"#,
                        now.load(Ordering::SeqCst)
                    )
                }
                None => format!(r#"{{"services":{}}}"#, list.lock().unwrap()),
            };
            reply("200 OK", &[("content-type", "application/json")], &body)
        });
        Self {
            server,
            services,
            broken,
            round,
            hangs,
        }
    }

    fn list(&self, services: &[&str]) {
        *self.services.lock().unwrap() = json(services);
    }

    /// A page with one question whose list comes from the source.
    fn template(&self, list_cache: &str, gate_cache: &str) -> String {
        format!(
            "---\nask:\n  service: {{from: catalog.services}}\ndata:\n  \
             catalog: {{url: '{}', cache: {list_cache}}}\n  \
             gate: {{url: '{}{{{{ask.service}}}}', cache: {gate_cache}}}\n---\n{BODY}",
            self.server.url("/list"),
            self.server.url("/gate/"),
        )
    }

    /// A page with one question whose list is in the template.
    fn written(&self, services: &str, gate_cache: &str) -> String {
        format!(
            "---\nask:\n  service: [{services}]\ndata:\n  \
             gate: {{url: '{}{{{{ask.service}}}}', cache: {gate_cache}}}\n---\n{BODY}",
            self.server.url("/gate/"),
        )
    }
}

const BODY: &str = "# May I deploy {{ask.service}}?\n\n{{gate.state}} for {{ask.service}}.\n";
const LEFT: &str = "is no longer in the list of `service`";

fn json(services: &[&str]) -> String {
    let services: Vec<String> = services
        .iter()
        .map(|service| format!("\"{}\"", service.replace('\\', "\\\\")))
        .collect();
    format!("[{}]", services.join(","))
}

/// A folder whose page `deploy` has the template `template`, with a yes, started.
fn started(world: &World, template: &str) -> (Site, Publisher) {
    let site = Site::new(world, "docs");
    site.template("deploy", template);
    site.allow(&["deploy"]);
    let publisher = site.start(&["deploy"]);
    (site, publisher)
}

fn answer_name(choice: &str) -> String {
    format!("deploy/service-{choice}")
}

/// The part of a list line of an answer that is there.
fn present(choice: &str, round: usize) -> String {
    format!("](deploy/service-{choice}.md): open {choice} {round} for {choice}.")
}

/// The lines of the names in the text of a list page.
fn lines(text: &str) -> Vec<String> {
    let lines = text.lines().filter(|line| line.starts_with("- "));
    lines.map(str::to_owned).collect()
}

#[track_caller]
fn line_of(site: &Site, choice: &str) -> String {
    let text = site.writer.file("deploy").unwrap();
    let marks = [format!("- [{choice}]("), format!("- {choice}: ")];
    let found = lines(&text)
        .into_iter()
        .find(|line| marks.iter().any(|mark| line.starts_with(mark)));
    found.unwrap_or_else(|| panic!("no line of {choice} in {text}"))
}

fn shown(publisher: &Publisher, page: &str) -> Shown {
    let snapshot = publisher.published().snapshot();
    let view = snapshot
        .page(page)
        .unwrap_or_else(|| panic!("no page {page}"));
    view.shown
        .clone()
        .unwrap_or_else(|| panic!("{page} has no text"))
}

fn names(publisher: &Publisher) -> Vec<String> {
    let snapshot = publisher.published().snapshot();
    snapshot.pages().map(|page| page.name.clone()).collect()
}

/// Wait until the writer removed the page `page`.
#[track_caller]
fn wait_removed(site: &Site, publisher: &Publisher, page: &str) {
    for _ in 0..200 {
        settle(publisher);
        if site.writer.removed().iter().any(|name| name == page) {
            return;
        }
        publisher.wake();
    }
    panic!("{page} was not removed");
}

#[test]
fn forty_services_give_forty_pages_and_one_failed_service_changes_one() {
    let world = World::new();
    let all: Vec<String> = (1..=40).map(|number| format!("s{number:02}")).collect();
    let services: Vec<&str> = all.iter().map(String::as_str).collect();
    let ops = Ops::new(&services);
    ops.broken.lock().unwrap().insert("/gate/s07".to_owned());

    let (site, publisher) = started(&world, &ops.template("1h", "1h"));

    for name in all.iter().filter(|name| *name != "s07") {
        site.writer.wait_for("deploy", &present(name, 1));
    }
    site.writer
        .wait_for("deploy", "- [s07](deploy/service-s07.md): No answer now.");
    settle(&publisher);
    let list = site.writer.file("deploy").unwrap();
    assert_eq!(lines(&list).len(), 40);
    assert!(
        list.contains("# deploy: one answer for each service"),
        "{list}"
    );
    assert!(list.contains("Valid until "), "{list}");
    let failed = site.writer.file(&answer_name("s07")).unwrap();
    assert!(failed.contains("No answer now. gate"), "{failed}");
    assert_eq!(names(&publisher).len(), 41);
    for name in all.iter().filter(|name| *name != "s07") {
        assert_eq!(site.writer.calls(&answer_name(name)).len(), 1, "{name}");
    }

    let calls = site.writer.count();
    ops.broken.lock().unwrap().clear();
    pass(&site, &publisher, 20 * 60);
    publisher.files_changed(vec![site.path("_templates/deploy.mds")]);
    site.writer.wait_for("deploy", &present("s07", 1));
    settle(&publisher);

    let mut written = site.writer.order(calls);
    written.dedup();
    assert_eq!(written, [answer_name("s07"), "deploy".to_owned()]);
    let after = site.writer.file("deploy").unwrap();
    let changed: Vec<String> = lines(&after)
        .into_iter()
        .filter(|line| !lines(&list).contains(line))
        .collect();
    assert_eq!(changed.len(), 1, "{changed:?}");
}

#[test]
fn a_bad_name_from_data_gives_one_line_and_no_file() {
    let world = World::new();
    let long = "a".repeat(65);
    let bad = [
        ".",
        "..",
        "a/b",
        "a\\b",
        "a b",
        "Big",
        "con",
        long.as_str(),
        "-x",
        "**x**",
        "<!--",
    ];
    let mut all = bad.to_vec();
    all.push("good");
    let ops = Ops::new(&all);

    let (site, publisher) = started(&world, &ops.template("1h", "1h"));

    let list = site.writer.wait_for("deploy", &present("good", 1));
    settle(&publisher);
    assert_eq!(lines(&list).len(), all.len(), "{list}");
    let refused = lines(&list)
        .iter()
        .filter(|line| line.contains("No page."))
        .count();
    assert_eq!(refused, bad.len(), "{list}");
    // The last line of the file is the only comment.
    assert_eq!(list.matches("<!--").count(), 1, "{list}");
    assert_eq!(
        names(&publisher),
        ["deploy".to_owned(), answer_name("good")]
    );
    for page in site.writer.order(0) {
        assert!(page == "deploy" || page == answer_name("good"), "{page}");
    }
}

#[test]
fn a_double_in_the_list_is_an_error_and_no_page_goes() {
    let world = World::new();
    let ops = Ops::new(&["a", "b"]);
    let (site, publisher) = started(&world, &ops.template("1m", "1h"));
    site.writer.wait_for("deploy", &present("a", 1));
    site.writer.wait_for("deploy", &present("b", 1));

    ops.list(&["a", "a", "c"]);
    pass(&site, &publisher, 49);

    let error = "The template of this page has an error";
    for page in ["deploy".to_owned(), answer_name("a"), answer_name("b")] {
        run_until(&site, &publisher, &page, error);
    }
    pass(&site, &publisher, 120);
    assert_eq!(site.writer.removed(), Vec::<String>::new());
    assert_eq!(
        names(&publisher),
        ["deploy".to_owned(), answer_name("a"), answer_name("b")]
    );

    // A good list again makes each page good again.
    ops.list(&["a", "b"]);
    pass(&site, &publisher, 120);
    site.writer.wait_for("deploy", &present("a", 1));
    site.writer.wait_for("deploy", &present("b", 1));
}

#[test]
fn a_name_that_leaves_says_so_for_one_lifetime_and_then_goes() {
    let world = World::new();
    let ops = Ops::new(&["billing", "search"]);
    let (site, publisher) = started(&world, &ops.template("1m", "1h"));
    site.writer.wait_for("deploy", &present("billing", 1));
    site.writer.wait_for("deploy", &present("search", 1));

    ops.list(&["search"]);
    pass(&site, &publisher, 49);

    let gone = site.writer.wait_for(&answer_name("billing"), LEFT);
    assert!(
        gone.contains("No answer now. `billing` is no longer"),
        "{gone}"
    );
    assert!(gone.contains("Do not use an earlier copy."), "{gone}");
    assert!(!gone.contains("open billing"), "{gone}");
    site.writer.wait_for("deploy", LEFT);
    assert!(line_of(&site, "billing").contains(LEFT));
    assert!(line_of(&site, "search").contains("open search"));

    // One lifetime of the list value is one minute.
    pass(&site, &publisher, 40);
    assert_eq!(site.writer.removed(), Vec::<String>::new());
    assert!(line_of(&site, "billing").contains(LEFT));

    pass(&site, &publisher, 21);
    wait_removed(&site, &publisher, &answer_name("billing"));
    assert_eq!(site.writer.file(&answer_name("billing")), None);
    let list = site.writer.file("deploy").unwrap();
    assert!(!list.contains("billing"), "{list}");
    assert_eq!(
        names(&publisher),
        ["deploy".to_owned(), answer_name("search")]
    );
}

#[test]
fn a_name_that_comes_back_is_a_page_again() {
    let world = World::new();
    let ops = Ops::new(&["billing", "search"]);
    let (site, publisher) = started(&world, &ops.template("1m", "1h"));
    site.writer.wait_for("deploy", &present("billing", 1));
    ops.list(&["search"]);
    pass(&site, &publisher, 49);
    site.writer.wait_for(&answer_name("billing"), LEFT);

    ops.list(&["billing", "search"]);
    pass(&site, &publisher, 49);

    site.writer
        .wait_for(&answer_name("billing"), "open billing");
    site.writer.wait_for("deploy", &present("billing", 1));
    pass(&site, &publisher, 120);
    assert_eq!(site.writer.removed(), Vec::<String>::new());
}

#[test]
fn a_list_value_with_a_fault_takes_no_name_away() {
    let world = World::new();
    let ops = Ops::new(&["billing", "search"]);
    let (site, publisher) = started(&world, &ops.template("1m", "1h"));
    site.writer.wait_for("deploy", &present("billing", 1));
    site.writer.wait_for("deploy", &present("search", 1));

    ops.broken.lock().unwrap().insert("/list".to_owned());
    pass(&site, &publisher, 49);
    pass(&site, &publisher, 20);

    site.writer.wait_for("deploy", "No answer now. catalog");
    pass(&site, &publisher, 600);
    assert_eq!(site.writer.removed(), Vec::<String>::new());
    assert_eq!(names(&publisher).len(), 3);
    for page in site.writer.order(0) {
        let text = site.writer.file(&page).unwrap();
        assert!(!text.contains("no longer"), "{text}");
    }
}

#[test]
fn a_page_of_an_earlier_run_that_is_not_listed_leaves() {
    let world = World::new();
    let ops = Ops::new(&[]);
    let site = Site::new(&world, "docs");
    site.template("deploy", &ops.written("billing", "1h"));
    site.allow(&["deploy"]);
    site.writer
        .write(&answer_name("old"), "open old 0\n")
        .unwrap();

    let publisher = site.start(&["deploy"]);

    let gone = site.writer.wait_for(&answer_name("old"), LEFT);
    assert!(!gone.contains("open old"), "{gone}");
    site.writer.wait_for("deploy", &present("billing", 1));
    settle(&publisher);
    assert!(line_of(&site, "old").contains(LEFT));
    // A list in the template has the lifetime of local files: 10 minutes.
    pass(&site, &publisher, 9 * 60);
    assert_eq!(site.writer.removed(), Vec::<String>::new());
    pass(&site, &publisher, 61);
    wait_removed(&site, &publisher, &answer_name("old"));
}

#[test]
fn the_list_ends_with_the_first_of_its_answers() {
    let world = World::new();
    let ops = Ops::new(&["billing", "search"]);
    let (site, publisher) = started(&world, &ops.template("1h", "5m"));
    site.writer.wait_for("deploy", &present("billing", 1));
    site.writer.wait_for("deploy", &present("search", 1));
    settle(&publisher);

    let list = shown(&publisher, "deploy").end.unwrap();
    let first = [answer_name("billing"), answer_name("search")]
        .iter()
        .map(|page| shown(&publisher, page).end.unwrap())
        .min()
        .unwrap();
    assert_eq!(list, first);
    let now = site.clock.wall();
    assert!(list <= now + Duration::from_secs(5 * 60));
}

#[test]
fn an_end_that_passes_while_the_source_hangs_takes_the_answer_from_the_list() {
    let world = World::new();
    let ops = Ops::new(&[]);
    let (site, publisher) = started(&world, &ops.written("billing", "1m"));
    site.writer.wait_for("deploy", &present("billing", 1));

    let door = Gate::default();
    *ops.hangs.lock().unwrap() = Some(door.clone());
    pass(&site, &publisher, 49);
    pass(&site, &publisher, 20);

    site.writer
        .wait_for(&answer_name("billing"), "No answer now.");
    let list = site.writer.wait_for(
        "deploy",
        "- [billing](deploy/service-billing.md): No answer",
    );
    assert!(!list.contains("open billing"), "{list}");
    let end = shown(&publisher, "deploy").end;
    assert!(end.is_none_or(|end| end > site.clock.wall()), "{list}");
    door.open();
}

#[test]
fn a_page_and_its_line_change_in_one_snapshot() {
    let world = World::new();
    let ops = Ops::new(&[]);
    let (site, publisher) = started(&world, &ops.written("billing", "1m"));
    site.writer.wait_for("deploy", &present("billing", 1));
    settle(&publisher);

    ops.round.store(2, Ordering::SeqCst);
    let held = site.writer.hold("deploy");
    site.clock.pass(49);
    publisher.wake();
    held.entered();

    let answer = answer_name("billing");
    // The answer page is written first, and no reader sees it before the list.
    assert!(site
        .writer
        .file(&answer)
        .unwrap()
        .contains("open billing 2"));
    assert!(shown(&publisher, &answer).text.contains("open billing 1"));
    assert!(shown(&publisher, "deploy").text.contains("open billing 1"));
    held.open();
    site.writer.wait_for("deploy", &present("billing", 2));
    settle(&publisher);
    assert!(shown(&publisher, &answer).text.contains("open billing 2"));
}

/// Make one more turn of the publisher, and wait for its end: a new page, which makes no
/// other compile.
#[track_caller]
fn turn(site: &Site, publisher: &Publisher, page: &str) {
    site.template(page, &format!("text of {page}\n"));
    publisher.set_pages(vec![spec("deploy", "deploy"), spec(page, page)]);
    site.writer.wait_for(page, "text of");
}

#[test]
fn the_first_list_waits_for_its_answers_and_at_most_15_seconds() {
    let world = World::new();
    let ops = Ops::new(&[]);
    let site = Site::new(&world, "docs");
    site.template("deploy", &ops.written("billing, search", "1h"));
    site.allow(&["deploy"]);
    let held = site.checks.hold(&answer_name("search"));
    let publisher = site.start(&["deploy"]);
    held.entered();
    site.writer
        .wait_for(&answer_name("billing"), "open billing");

    turn(&site, &publisher, "two");
    turn(&site, &publisher, "three");
    assert_eq!(site.writer.file("deploy"), None);
    site.clock.pass(14);
    turn(&site, &publisher, "four");
    assert_eq!(site.writer.file("deploy"), None);
    site.clock.pass(2);
    publisher.wake();

    let list = site.writer.wait_for("deploy", "- search: No answer yet.");
    assert!(list.contains(&present("billing", 1)), "{list}");
    assert_eq!(site.writer.calls("deploy").len(), 1);
    held.open();
    site.writer.wait_for("deploy", &present("search", 1));
}

#[test]
fn a_page_with_two_questions_or_free_text_is_one_file_with_no_answer() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template(
        "deploy",
        "---\nask:\n  service: [billing]\n  env: [prod]\n---\n{{ask.service}} {{ask.env}}\n",
    );
    site.template("free", "---\nask:\n  service: text\n---\n{{ask.service}}\n");
    let publisher = site.start(&["deploy", "free"]);

    let both = site.writer.wait_for("deploy", "mds read");
    assert!(both.contains("the questions `service` and `env`"), "{both}");
    assert!(both.contains("This file holds no answer."), "{both}");
    assert!(
        both.contains("`mds read deploy.md --ask service=VALUE --ask env=VALUE`"),
        "{both}"
    );
    let free = site.writer.wait_for("free", "mds read");
    assert!(free.contains("the question `service`."), "{free}");
    settle(&publisher);
    assert_eq!(names(&publisher), ["deploy", "free"]);
    let page = shown(&publisher, "deploy");
    assert!(
        matches!(page.state, State::NeedsAnswers { .. }),
        "{:?}",
        page.state
    );
    assert_eq!(page.end, None);
}

#[test]
fn another_question_or_none_makes_each_old_answer_leave() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    let list = |name: &str| format!("---\nask:\n  {name}: [a]\n---\nIt is {{{{ask.{name}}}}}.\n");
    site.template("deploy", &list("service"));
    let publisher = site.start(&["deploy"]);
    site.writer
        .wait_for("deploy", "- [a](deploy/service-a.md): It is a.");

    site.template("deploy", &list("env"));
    publisher.files_changed(vec![site.path("_templates/deploy.mds")]);

    site.writer.wait_for(&answer_name("a"), LEFT);
    site.writer
        .wait_for("deploy", "- [a](deploy/env-a.md): It is a.");
    site.writer.wait_for("deploy", LEFT);

    site.template("deploy", "# Deploy\n\nPlain now.\n");
    publisher.files_changed(vec![site.path("_templates/deploy.mds")]);

    site.writer
        .wait_for("deploy/env-a", "is no longer in the list of `env`");
    let plain = site.writer.wait_for("deploy", "Plain now.");
    settle(&publisher);
    let plain = site.writer.file("deploy").unwrap_or(plain);
    assert!(
        plain.contains("is no longer in the list of `env`"),
        "{plain}"
    );

    pass(&site, &publisher, 601);
    wait_removed(&site, &publisher, "deploy/env-a");
    wait_removed(&site, &publisher, &answer_name("a"));
    let plain = site.writer.file("deploy").unwrap();
    assert!(!plain.contains("no longer"), "{plain}");
}

fn spec(name: &str, template: &str) -> PageSpec {
    PageSpec {
        name: name.to_owned(),
        template: format!("_templates/{template}.mds"),
    }
}

#[test]
fn another_page_of_the_folder_wins_the_name_of_an_answer_page() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template(
        "deploy",
        "---\nask:\n  service: [billing]\n---\nAn answer.\n",
    );
    site.template("mine", "My own page.\n");
    // Another page first, with other capitals.
    let publisher = site.start(&[]);
    let own = spec("deploy/Service-Billing", "mine");
    publisher.set_pages(vec![spec("deploy", "deploy"), own.clone()]);

    let list = site.writer.wait_for("deploy", "Another page has the name");
    assert!(!list.contains("](deploy/"), "{list}");
    site.writer
        .wait_for("deploy/Service-Billing", "My own page.");
    settle(&publisher);
    assert_eq!(names(&publisher), ["deploy", "deploy/Service-Billing"]);

    // It leaves, and the answer page comes.
    publisher.set_pages(vec![spec("deploy", "deploy")]);
    site.writer
        .wait_for("deploy", "](deploy/service-billing.md): An answer.");

    // It comes again, after the answer page.
    publisher.set_pages(vec![spec("deploy", "deploy"), own]);
    site.writer.wait_for("deploy", "Another page has the name");
    site.writer
        .wait_for("deploy/Service-Billing", "My own page.");
    settle(&publisher);
    assert_eq!(names(&publisher), ["deploy", "deploy/Service-Billing"]);
    assert!(site.writer.removed().contains(&answer_name("billing")));
}

#[test]
fn a_taken_name_is_named_also_with_capitals_outside_ascii() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template(
        "deploy",
        "---\nask:\n  service: [billing]\n---\nAn answer.\n",
    );
    site.template("mine", "My own page.\n");
    let publisher = site.start(&[]);

    publisher.set_pages(vec![
        spec("\u{dc}nit", "deploy"),
        spec("\u{fc}nit/service-billing", "mine"),
    ]);

    let list = site
        .writer
        .wait_for("\u{dc}nit", "Another page has the name");
    assert!(!list.contains("too many pages"), "{list}");
}

#[test]
fn a_folder_has_at_most_2000_pages_with_its_answer_pages() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("deploy", "---\nask:\n  service: [a, b]\n---\nAn answer.\n");
    site.template("plain", "plain\n");
    let publisher = site.start(&[]);
    let mut pages: Vec<PageSpec> = (0..MAX_PAGES - 2)
        .map(|number| spec(&format!("p{number:04}"), "plain"))
        .collect();
    pages.push(spec("deploy", "deploy"));

    publisher.set_pages(pages);
    let settled = (0..10).any(|_| publisher.settle(LIMIT));

    assert!(settled, "the folder does not settle");
    let list = site.writer.wait_for("deploy", "- b: No page.");
    assert!(
        list.contains("](deploy/service-a.md): An answer."),
        "{list}"
    );
    assert!(list.contains("The folder has too many pages."), "{list}");
    assert_eq!(names(&publisher).len(), MAX_PAGES);
}

#[test]
fn a_page_that_leaves_the_folder_takes_its_answer_pages() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("deploy", "---\nask:\n  service: [a]\n---\nAn answer.\n");
    let publisher = site.start(&["deploy"]);
    site.writer.wait_for("deploy", "An answer.");

    publisher.set_pages(Vec::new());
    settle(&publisher);

    assert_eq!(names(&publisher), Vec::<String>::new());
    assert!(site.writer.removed().contains(&answer_name("a")));
}

#[test]
fn an_answer_page_that_was_never_written_is_named_as_such() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("deploy", "---\nask:\n  service: [a]\n---\nAn answer.\n");
    site.writer.refuse(&answer_name("a"));
    let publisher = site.start(&["deploy"]);

    let list = site
        .writer
        .wait_for("deploy", "- a: This page was not written.");

    assert!(list.contains("`mds status`"), "{list}");
    settle(&publisher);
}

#[test]
fn a_link_of_a_list_in_a_subfolder_is_relative() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    std::fs::create_dir_all(site.path("_templates/ops")).unwrap();
    site.template("ops/deploy", "---\nask:\n  service: [a]\n---\nAn answer.\n");
    let _publisher = site.start(&["ops/deploy"]);

    site.writer
        .wait_for("ops/deploy", "- [a](deploy/service-a.md): An answer.");
    assert!(site.writer.file("ops/deploy/service-a").is_some());
}

#[test]
fn a_stop_writes_the_list_and_each_answer_with_no_text() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("deploy", "---\nask:\n  service: [a]\n---\nAn answer.\n");
    let publisher = site.start(&["deploy"]);
    site.writer.wait_for("deploy", "An answer.");

    assert_eq!(publisher.stop(), Vec::<String>::new());

    for page in ["deploy".to_owned(), answer_name("a")] {
        let text = site.writer.file(&page).unwrap();
        assert!(text.contains("The engine stopped"), "{text}");
        assert!(!text.contains("An answer."), "{text}");
    }
    assert!(shown(&publisher, &answer_name("a"))
        .text
        .contains("The engine stopped"));
}

#[test]
fn a_stop_writes_an_answer_page_of_an_earlier_run_before_a_page_that_only_shows() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("deploy", "---\nask:\n  service: [a]\n---\nAn answer.\n");
    site.template("aaa", "Only text.\n");
    site.writer
        .write(&answer_name("a"), "An old answer.\n")
        .unwrap();
    // No compile of the two ends before the stop.
    let held = [
        site.checks.hold("deploy"),
        site.checks.hold(&answer_name("a")),
    ];
    let publisher = site.start(&["aaa", "deploy"]);
    for hold in &held {
        hold.entered();
    }
    site.writer.wait_for("aaa", "Only text.");
    let calls = site.writer.count();

    publisher.stop();

    assert_eq!(
        site.writer.order(calls),
        [answer_name("a"), "aaa".to_owned()]
    );
    for hold in &held {
        hold.open();
    }
}

#[test]
fn a_removed_yes_stops_the_list_and_its_answers_and_no_name_leaves() {
    let world = World::new();
    let ops = Ops::new(&["billing"]);
    let (site, publisher) = started(&world, &ops.template("1h", "1h"));
    site.writer.wait_for("deploy", &present("billing", 1));

    trust::remove(&site.folder).unwrap();
    publisher.grant(Grant::stored(&site.folder));

    let wait = "waits for a yes";
    site.writer.wait_for("deploy", wait);
    site.writer.wait_for(&answer_name("billing"), wait);
    settle(&publisher);
    assert_eq!(site.writer.removed(), Vec::<String>::new());
    assert_eq!(names(&publisher).len(), 2);
}

#[test]
fn a_compile_of_an_answer_page_that_ended_the_program_holds_that_page_only() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template(
        "deploy",
        "---\nask:\n  service: [billing, search]\ndata:\n  d: ./d.json\n---\n{{d.n}} {{ask.service}}\n",
    );
    site.put("_templates/d.json", r#"{"n": "one"}"#);
    let publisher = site.start(&["deploy"]);
    site.writer.wait_for("deploy", "one search");
    settle(&publisher);
    let hold = site.checks.hold(&answer_name("billing"));
    site.put("_templates/d.json", r#"{"n": "two"}"#);
    publisher.files_changed(vec![site.path("_templates/d.json")]);
    hold.entered();
    site.writer.wait_for(&answer_name("search"), "two search");
    site.writer.wait_for("deploy", "two search");
    die(&world, publisher);

    let again = site.after_a_crash();
    let publisher = again.start(&["deploy"]);

    let stopped = "The program stopped while it made this page";
    again.writer.wait_for(&answer_name("billing"), stopped);
    again.writer.wait_for(&answer_name("search"), "two search");
    again.writer.wait_for("deploy", "two search");
    settle(&publisher);
    assert_eq!(again.checks.of(&answer_name("billing")), 0);

    // With no list that names it, the note stops nothing.
    again.writer.remove(&answer_name("billing")).unwrap();
    publisher.stop();
    again.template(
        "deploy",
        "---\nask:\n  service: [search]\n---\nNow {{ask.service}}\n",
    );
    let third = again.after_a_crash();
    let publisher = third.start(&["deploy"]);
    third.writer.wait_for("deploy", "Now search");
    settle(&publisher);
}

#[test]
fn a_list_in_the_template_is_read_again_before_its_end() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("deploy", "---\nask:\n  service: [a]\n---\nAn answer.\n");
    let publisher = site.start(&["deploy"]);
    let text = site.writer.wait_for("deploy", "An answer.");
    settle(&publisher);
    let first = shown(&publisher, "deploy").end.unwrap();
    assert_eq!(
        first,
        site.clock.wall() + Duration::from_secs(10 * 60),
        "{text}"
    );

    pass(&site, &publisher, 9 * 60);
    pass(&site, &publisher, 9 * 60);

    let list = site.writer.file("deploy").unwrap();
    assert!(
        list.contains("](deploy/service-a.md): An answer."),
        "{list}"
    );
    assert!(shown(&publisher, "deploy").end.unwrap() > site.clock.wall());
}

#[test]
fn a_new_end_of_the_list_keeps_its_version() {
    let world = World::new();
    let ops = Ops::new(&[]);
    let (site, publisher) = started(&world, &ops.written("billing", "1m"));
    site.writer.wait_for("deploy", &present("billing", 1));
    settle(&publisher);
    let before = shown(&publisher, "deploy");

    pass(&site, &publisher, 49);
    ops.server.wait_for(2);
    // The server has the request. When its answer lands is not seen here.
    let limit = Instant::now() + LIMIT;
    while shown(&publisher, "deploy").end == before.end {
        assert!(Instant::now() < limit, "the list got no new end");
        std::thread::sleep(Duration::from_millis(5));
        publisher.wake();
        settle(&publisher);
    }

    let after = shown(&publisher, "deploy");
    assert!(after.end > before.end, "{:?}", after.end);
    assert_eq!(after.version, before.version);
}

#[test]
fn another_template_of_a_page_makes_its_answer_pages_again() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    let template = |word: &str| format!("---\nask:\n  service: [a]\n---\n{word} answer.\n");
    site.template("deploy", &template("First"));
    site.template("second", &template("Second"));
    let publisher = site.start(&["deploy"]);
    site.writer.wait_for(&answer_name("a"), "First answer.");

    publisher.set_pages(vec![spec("deploy", "second")]);

    site.writer.wait_for(&answer_name("a"), "Second answer.");
    site.writer
        .wait_for("deploy", "](deploy/service-a.md): Second answer.");
}

#[test]
fn an_answer_that_ended_is_not_in_the_list_also_when_its_page_was_not_written() {
    let world = World::new();
    let ops = Ops::new(&[]);
    let (site, publisher) = started(&world, &ops.written("billing", "1m"));
    site.writer.wait_for("deploy", &present("billing", 1));
    settle(&publisher);

    // The file of the answer page stays as it is, with its old text.
    site.writer.refuse(&answer_name("billing"));
    let door = Gate::default();
    *ops.hangs.lock().unwrap() = Some(door.clone());
    pass(&site, &publisher, 61);

    let list = site.writer.wait_for(
        "deploy",
        "- [billing](deploy/service-billing.md): No answer",
    );
    assert!(list.contains("The answer ended at "), "{list}");
    assert!(!list.contains("open billing"), "{list}");
    door.open();
}

#[test]
fn an_answer_page_whose_name_left_is_never_broken_while_the_list_is_slow() {
    let world = World::new();
    let ops = Ops::new(&["billing", "search"]);
    let (site, publisher) = started(&world, &ops.template("1m", "1h"));
    site.writer.wait_for("deploy", &present("billing", 1));
    site.writer.wait_for("deploy", &present("search", 1));
    settle(&publisher);
    let billing = answer_name("billing");
    let compiled = site.checks.of(&billing);
    let held = site.checks.hold("deploy");

    ops.list(&["search"]);
    site.clock.pass(49);
    publisher.wake();
    held.entered();
    let end = Instant::now() + LIMIT;
    while site.checks.of(&billing) == compiled {
        assert!(Instant::now() < end, "no compile of {billing}");
        publisher.wake();
    }
    held.open();

    site.writer.wait_for(&billing, LEFT);
    for text in site.writer.calls(&billing) {
        assert!(!text.contains("has an error"), "{text}");
    }
}

#[test]
fn a_list_with_no_good_name_is_still_read_again() {
    let world = World::new();
    let ops = Ops::new(&["Big"]);
    let (site, publisher) = started(&world, &ops.template("1m", "1h"));
    site.writer.wait_for("deploy", "- Big: No page.");
    settle(&publisher);

    ops.list(&["good"]);
    pass(&site, &publisher, 49);

    site.writer.wait_for("deploy", &present("good", 1));
}

#[test]
fn a_page_whose_name_left_is_not_made_again() {
    let world = World::new();
    let ops = Ops::new(&["billing", "search"]);
    let (site, publisher) = started(&world, &ops.template("1m", "1h"));
    site.writer.wait_for("deploy", &present("billing", 1));
    ops.list(&["search"]);
    pass(&site, &publisher, 49);
    let billing = answer_name("billing");
    site.writer.wait_for(&billing, LEFT);
    settle(&publisher);
    let compiled = site.checks.of(&billing);

    publisher.files_changed(vec![site.path("_templates/deploy.mds")]);
    settle(&publisher);
    trust::remove(&site.folder).unwrap();
    publisher.grant(Grant::stored(&site.folder));
    site.writer
        .wait_for(&answer_name("search"), "waits for a yes");
    settle(&publisher);

    assert_eq!(site.checks.of(&billing), compiled);
    assert!(site.writer.file(&billing).unwrap().contains(LEFT));
}

/// End `publisher` as a process that dies now does, while one compile hangs: the note of
/// that compile stays. The other compiles end first, and take their notes away.
fn die(world: &World, publisher: Publisher) {
    let end = Instant::now() + LIMIT;
    let notes: Vec<_> = loop {
        let notes: Vec<_> = world
            .state_files()
            .into_iter()
            .filter(|file| file.parent().and_then(Path::file_name) == Some("notes".as_ref()))
            .collect();
        if notes.len() == 1 {
            break notes;
        }
        assert!(
            Instant::now() < end,
            "{} compiles run, not one",
            notes.len()
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    let aside = world.temp.path().join("aside");
    std::fs::create_dir_all(&aside).unwrap();
    for (number, note) in notes.iter().enumerate() {
        // A copy keeps who may read the file.
        std::fs::copy(note, aside.join(number.to_string())).unwrap();
    }
    publisher.stop();
    for (number, note) in notes.iter().enumerate() {
        std::fs::rename(aside.join(number.to_string()), note).unwrap();
    }
}

#[test]
fn a_service_that_never_answered_comes_back_by_the_clock() {
    let world = World::new();
    let ops = Ops::new(&["billing", "search"]);
    ops.broken.lock().unwrap().insert("/gate/search".to_owned());
    let (site, publisher) = started(&world, &ops.template("1h", "1h"));
    site.writer.wait_for("deploy", &present("billing", 1));
    site.writer.wait_for(
        "deploy",
        "- [search](deploy/service-search.md): No answer now.",
    );
    settle(&publisher);
    ops.broken.lock().unwrap().clear();

    pass(&site, &publisher, 20 * 60);

    site.writer.wait_for("deploy", &present("search", 1));
    site.writer
        .wait_for(&answer_name("search"), "open search 1 for search.");
}

#[test]
fn a_template_with_an_error_keeps_its_list_and_answer_pages_for_one_second() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    let template = |text: &str| format!("---\nask:\n  service: [a]\n---\n{text}\n");
    site.template("deploy", &template("An answer."));
    let publisher = site.start(&["deploy"]);
    site.writer.wait_for("deploy", "An answer.");
    settle(&publisher);
    let pages = ["deploy".to_owned(), answer_name("a")];
    let good = pages.clone().map(|page| site.writer.file(&page));

    site.template("deploy", &template("{{ nothing }}"));
    publisher.files_changed(vec![site.path("_templates/deploy.mds")]);
    settle(&publisher);
    assert_eq!(pages.clone().map(|page| site.writer.file(&page)), good);

    pass(&site, &publisher, 1);
    for page in &pages {
        site.writer.wait_for(page, "an error");
    }
}

#[test]
fn a_long_cache_does_not_keep_the_local_file_of_a_list_past_its_ten_minutes() {
    let world = World::new();
    let server = Server::scripted(|_| {
        reply(
            "200 OK",
            &[("content-type", "application/json")],
            r#"{"state":"open"}"#,
        )
    });
    let site = Site::new(&world, "docs");
    site.template(
        "deploy",
        &format!(
            "---\nask:\n  service: {{from: catalog.services}}\ndata:\n  \
             catalog: ./catalog.json\n  gate: {{url: '{}', cache: 24h}}\n---\n\
             It is {{{{gate.state}}}} for {{{{ask.service}}}}.\n",
            server.url("/gate")
        ),
    );
    // A name with no page: the end of the list is its own, and not that of an answer.
    site.put("_templates/catalog.json", r#"{"services": ["a/b"]}"#);
    site.allow(&["deploy"]);
    let publisher = site.start(&["deploy"]);
    site.writer
        .wait_for("deploy", "Valid until 2030-03-17T17:56:40Z");
    settle(&publisher);

    // The publisher is not told of this change.
    site.put(
        "_templates/catalog.json",
        r#"{"services": ["a/b", "billing"]}"#,
    );
    pass(&site, &publisher, 8 * 60);

    let list = site.writer.wait_for("deploy", "service-billing.md");
    assert!(list.contains("Valid until 2030-03-17T18:04:40Z"), "{list}");
    let answer = site.writer.wait_for("deploy/service-billing", "It is open");
    assert!(
        answer.contains("Valid until 2030-03-17T18:04:40Z"),
        "{answer}"
    );
    assert_eq!(server.count(), 1);
}

#[test]
fn a_list_from_an_address_with_a_local_file_ends_ten_minutes_after_the_last_read() {
    let world = World::new();
    // A name with no page: the end of the list is its own, and not that of an answer.
    let server = Server::scripted(|_| {
        reply(
            "200 OK",
            &[("content-type", "application/json")],
            r#"["a/b"]"#,
        )
    });
    let site = Site::new(&world, "docs");
    site.template(
        "deploy",
        &format!(
            "---\nask:\n  service: {{from: catalog}}\ndata:\n  \
             catalog: {{url: '{}', cache: 24h}}\n---\n\
             @import \"./words.mds\" as words\n\n{{{{words.note()}}}} {{{{ask.service}}}}.\n",
            server.url("/list")
        ),
    );
    site.put(
        "_templates/words.mds",
        "@define note():\nThe rules.\n@end\n",
    );
    site.allow(&["deploy"]);
    let publisher = site.start(&["deploy"]);
    site.writer
        .wait_for("deploy", "Valid until 2030-03-17T17:56:40Z");
    settle(&publisher);

    pass(&site, &publisher, 8 * 60);

    site.writer
        .wait_for("deploy", "Valid until 2030-03-17T18:04:40Z");
    assert_eq!((site.checks.of("deploy") > 2, server.count()), (true, 1));
}

#[test]
fn a_list_from_an_address_with_only_its_template_keeps_the_end_of_the_address() {
    let world = World::new();
    let server = Server::scripted(|_| {
        reply(
            "200 OK",
            &[("content-type", "application/json")],
            r#"["a/b"]"#,
        )
    });
    let site = Site::new(&world, "docs");
    site.template(
        "deploy",
        &format!(
            "---\nask:\n  service: {{from: catalog}}\ndata:\n  \
             catalog: {{url: '{}', cache: 24h}}\n---\nFor {{{{ask.service}}}}.\n",
            server.url("/list")
        ),
    );
    site.allow(&["deploy"]);
    let publisher = site.start(&["deploy"]);

    site.writer
        .wait_for("deploy", "Valid until 2030-03-18T17:46:40Z");
    settle(&publisher);
}
