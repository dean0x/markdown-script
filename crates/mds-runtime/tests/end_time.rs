//! What a live page is at a given time: its state, its end time, its day and its version.
//! All functions are pure: the tests give each time.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mds::{BadAnswer, CheckedUrl, CompiledOutput, Date, OnFault, TransportFailure};
use mds_runtime::page::{
    new_day_at, Broken, Compiled, Good, Held, PageValue, Refused, Source, State,
};
use mds_runtime::publisher::Publisher;
use mds_runtime::refresh::{Clock as _, Fault, ValueError};
use mds_runtime::snapshot::Waited;

mod support;
use support::live::page;
use support::running::{from_program, until, Folder};
use support::site::{pass, settle, Site, LIMIT};
use support::{reply, Gate, Server, World};

/// 2026-12-28T12:00:00Z.
const NOON: u64 = 1_798_459_200;
const MINUTE: u64 = 60;
const HOUR: u64 = 3600;
/// The seconds from [`NOON`] to the next midnight.
const TO_MIDNIGHT: u64 = 12 * HOUR;

/// The moment `seconds` after [`NOON`].
fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOON + seconds)
}

fn day(text: &str) -> Date {
    Date::parse(text).unwrap()
}

fn source(name: &str) -> Source {
    Source {
        name: name.to_owned(),
        origin: CheckedUrl::parse("https://ops.example.com/x")
            .unwrap()
            .origin(),
    }
}

fn timeout() -> Fault {
    Fault::Answer(BadAnswer::Transport(TransportFailure::Timeout))
}

/// A value that was checked at `checked` seconds with a lifetime of `lifetime` seconds.
fn value(name: &str, checked: u64, lifetime: u64) -> PageValue {
    PageValue {
        source: source(name),
        held: Held::Answer {
            checked: at(checked),
            lifetime: Some(Duration::from_secs(lifetime)),
            end: Some(at(checked + lifetime)),
            past_end: false,
            fault: None,
        },
    }
}

/// A value with `cache: forever`.
fn forever(name: &str) -> PageValue {
    PageValue {
        source: source(name),
        held: Held::Answer {
            checked: at(0),
            lifetime: None,
            end: None,
            past_end: false,
            fault: None,
        },
    }
}

/// `value` with a fault of its last send.
fn faulted(mut value: PageValue) -> PageValue {
    if let Held::Answer { fault, .. } = &mut value.held {
        *fault = Some(timeout());
    }
    value
}

/// A value that was never there, since `since` seconds.
fn missing(name: &str, since: u64) -> PageValue {
    PageValue {
        source: source(name),
        held: Held::Missing {
            error: ValueError::Stopped,
            since: at(since),
        },
    }
}

/// A compile of one page. The default is a page that does not decide, compiled at noon,
/// with no value and no local data.
struct Page {
    output: CompiledOutput,
    decides: bool,
    read_today: bool,
    on_fault: Option<OnFault>,
    has_ask: bool,
    read_local: bool,
    local_read: u64,
    values: Vec<PageValue>,
    shown_day: Option<Date>,
}

impl Page {
    fn new(values: Vec<PageValue>) -> Self {
        Self {
            output: CompiledOutput::Markdown("# Gate\n\nYes\n".to_owned()),
            decides: false,
            read_today: false,
            on_fault: None,
            has_ask: false,
            read_local: false,
            local_read: 0,
            values,
            shown_day: None,
        }
    }

    fn deciding(values: Vec<PageValue>) -> Self {
        Self {
            decides: true,
            ..Self::new(values)
        }
    }

    fn compiled(&self) -> Compiled<'_> {
        Compiled {
            output: &self.output,
            decides: self.decides,
            read_today: self.read_today,
            day: day("2026-12-28"),
            on_fault: self.on_fault,
            has_ask: self.has_ask,
            read_local: self.read_local,
            local_read: at(self.local_read),
            values: &self.values,
            shown_day: self.shown_day,
        }
    }

    fn state(&self, now: u64) -> State {
        self.compiled().state(at(now)).unwrap()
    }
}

fn kind(state: &State) -> &'static str {
    match state {
        State::Now { .. } => "now",
        State::Old { .. } => "old",
        State::NoAnswer { .. } => "no answer",
        State::NeedsYes { .. } => "needs yes",
        State::NeedsStart { .. } => "needs start",
        State::NeedsSecret { .. } => "needs a secret",
        State::Broken(_) => "broken",
        State::Stopped { .. } => "stopped",
        State::NeedsAnswers { .. } => "needs answers",
        State::Left(_) => "left",
    }
}

fn end(state: &State) -> SystemTime {
    match state {
        State::Now {
            good: Good::Until(end),
            ..
        } => *end,
        other => panic!("no end: {other:?}"),
    }
}

fn confirmed(state: &State) -> Date {
    match state {
        State::Now {
            good: Good::Confirmed(confirmed),
            ..
        } => confirmed.day,
        other => panic!("no day: {other:?}"),
    }
}

#[test]
fn the_earliest_value_ends_the_page() {
    let page = Page::deciding(vec![value("slow", 0, HOUR), value("fast", 0, 5 * MINUTE)]);
    assert_eq!(end(&page.state(0)), at(5 * MINUTE));
    let page = Page::deciding(vec![value("fast", 0, HOUR), value("slow", 0, 5 * MINUTE)]);
    assert_eq!(end(&page.state(0)), at(5 * MINUTE));
}

#[test]
fn a_second_render_with_no_check_keeps_the_end() {
    let page = Page::deciding(vec![value("gate", 0, 5 * MINUTE)]);
    assert_eq!(page.state(0), page.state(4 * MINUTE));
    assert_eq!(end(&page.state(4 * MINUTE)), at(5 * MINUTE));

    let mut local = Page::deciding(Vec::new());
    local.read_local = true;
    assert_eq!(end(&local.state(9 * MINUTE)), at(10 * MINUTE));
}

#[test]
fn a_page_with_only_local_data_ends_ten_minutes_after_the_last_read() {
    let mut page = Page::deciding(Vec::new());
    page.read_local = true;
    page.local_read = MINUTE;
    assert_eq!(end(&page.state(2 * MINUTE)), at(11 * MINUTE));
    // A page with `ask:` and no value has this end too.
    page.read_local = false;
    assert_eq!(end(&page.state(2 * MINUTE)), at(11 * MINUTE));
    // With only its template, a value from an address has its own end.
    page.values = vec![value("gate", 0, HOUR)];
    assert_eq!(end(&page.state(2 * MINUTE)), at(HOUR));
    // With a local file too, the earlier of the two ends counts.
    page.read_local = true;
    assert_eq!(end(&page.state(2 * MINUTE)), at(11 * MINUTE));
    page.values = vec![value("gate", 0, 5 * MINUTE)];
    assert_eq!(end(&page.state(2 * MINUTE)), at(5 * MINUTE));
    // A page that does not decide has no end.
    page.decides = false;
    assert!(matches!(
        page.state(2 * MINUTE),
        State::Now {
            good: Good::Confirmed(_),
            ..
        }
    ));
}

#[test]
fn today_ends_at_the_next_utc_midnight() {
    let mut page = Page::deciding(Vec::new());
    page.read_today = true;
    // With no local data, midnight only.
    assert_eq!(end(&page.state(0)), at(TO_MIDNIGHT));
    // With local data, the earlier of the two.
    page.read_local = true;
    assert_eq!(end(&page.state(0)), at(10 * MINUTE));
    page.local_read = TO_MIDNIGHT - MINUTE;
    assert_eq!(end(&page.state(TO_MIDNIGHT - MINUTE)), at(TO_MIDNIGHT));
    // With a value, the local files count too.
    page.local_read = 0;
    page.values = vec![value("gate", 0, 24 * HOUR)];
    assert_eq!(end(&page.state(0)), at(10 * MINUTE));
    page.read_local = false;
    assert_eq!(end(&page.state(0)), at(TO_MIDNIGHT));
    page.values = vec![value("gate", 0, HOUR)];
    assert_eq!(end(&page.state(0)), at(HOUR));
}

/// A page that was not made again in time says so: it does not show the old text.
#[test]
fn a_page_past_its_midnight_or_its_local_read_gives_no_answer() {
    let mut today = Page::deciding(Vec::new());
    today.read_today = true;
    assert_eq!(kind(&today.state(TO_MIDNIGHT - 1)), "now");
    assert_eq!(kind(&today.state(TO_MIDNIGHT)), "no answer");
    let mut local = Page::deciding(Vec::new());
    local.on_fault = Some(OnFault::Old);
    assert_eq!(kind(&local.state(10 * MINUTE - 1)), "now");
    assert_eq!(kind(&local.state(10 * MINUTE)), "no answer");
    // A page that does not decide has no end.
    local.decides = false;
    assert_eq!(kind(&local.state(TO_MIDNIGHT + HOUR)), "now");
}

#[test]
fn forever_is_refused_on_a_page_that_decides() {
    let page = Page::deciding(vec![value("gate", 0, HOUR), forever("list")]);
    let refused = page.compiled().state(at(0)).unwrap_err();
    assert_eq!(
        refused,
        Refused::Forever {
            source: "list (ops.example.com)".to_owned()
        }
    );
    assert_eq!(
        refused.to_string(),
        "A page that decides can not use `cache: forever`: list (ops.example.com)."
    );
    let page = Page::new(vec![forever("list")]);
    assert_eq!(kind(&page.state(48 * HOUR)), "now");
}

#[test]
fn the_fault_rule_applies_at_the_end_and_not_before() {
    let cases = [
        // decides, has_ask, on_fault, at the end
        (true, false, None, "no answer"),
        (false, false, None, "old"),
        (true, false, Some(OnFault::Old), "old"),
        (false, false, Some(OnFault::NoAnswer), "no answer"),
        (true, false, Some(OnFault::NoAnswer), "no answer"),
        (false, false, Some(OnFault::Old), "old"),
        (true, true, None, "no answer"),
        (false, true, Some(OnFault::Old), "no answer"),
    ];
    for (decides, has_ask, on_fault, ended) in cases {
        let case = format!("{decides} {has_ask} {on_fault:?}");
        let mut page = Page::new(vec![faulted(value("gate", 0, 5 * MINUTE))]);
        page.decides = decides;
        page.has_ask = has_ask;
        page.on_fault = on_fault;
        let mut healthy = Page::new(vec![value("gate", 0, 5 * MINUTE)]);
        healthy.decides = decides;
        // Before the end a fault changes nothing: same text, same end.
        let before = 5 * MINUTE - 1;
        assert_eq!(kind(&page.state(before)), "now", "{case}");
        assert_eq!(page.state(before), healthy.state(before), "{case}");
        for now in [5 * MINUTE, 5 * MINUTE + 1] {
            assert_eq!(kind(&page.state(now)), ended, "{case} at {now}");
        }
    }
}

/// A source that hangs gives no fault. At the end the rule applies all the same.
#[test]
fn a_source_that_hangs_still_ends_the_page() {
    let page = Page::deciding(vec![value("gate", 0, 5 * MINUTE)]);
    assert_eq!(kind(&page.state(5 * MINUTE - 1)), "now");
    assert_eq!(kind(&page.state(5 * MINUTE)), "no answer");
    let page = Page::new(vec![value("gate", 0, 5 * MINUTE)]);
    assert_eq!(kind(&page.state(5 * MINUTE)), "old");
}

/// The store says that a value is past its end also when the clock went back.
#[test]
fn a_value_that_the_store_calls_past_its_end_has_ended() {
    let mut gate = value("gate", 0, HOUR);
    if let Held::Answer { past_end, .. } = &mut gate.held {
        *past_end = true;
    }
    assert_eq!(kind(&Page::deciding(vec![gate]).state(0)), "no answer");
}

#[test]
fn a_value_that_was_never_there_gives_no_answer_on_each_page() {
    for (decides, on_fault) in [
        (true, None),
        (false, None),
        (false, Some(OnFault::Old)),
        (true, Some(OnFault::Old)),
    ] {
        let mut page = Page::new(vec![value("list", 0, HOUR), missing("gate", 0)]);
        page.decides = decides;
        page.on_fault = on_fault;
        assert_eq!(kind(&page.state(0)), "no answer", "{decides} {on_fault:?}");
    }
}

#[test]
fn three_faults_name_the_one_that_ended_first() {
    let page = Page::deciding(vec![
        value("last", 0, 3 * MINUTE),
        value("first", 0, MINUTE),
        value("middle", 0, 2 * MINUTE),
        value("good", 0, HOUR),
    ]);
    let State::NoAnswer { cause } = page.state(10 * MINUTE) else {
        panic!("not no answer");
    };
    assert_eq!(cause.source(), "first (ops.example.com)");
    assert_eq!(cause.since(), at(MINUTE));
    assert_eq!(cause.more(), 2);
}

/// A value that was never there has the time of its failure as its end.
#[test]
fn a_value_that_was_never_there_counts_from_its_failure() {
    let page = Page::new(vec![value("gate", 0, 2 * MINUTE), missing("list", MINUTE)]);
    let State::NoAnswer { cause } = page.state(3 * MINUTE) else {
        panic!("not no answer");
    };
    assert_eq!(cause.source(), "list (ops.example.com)");
    assert_eq!(cause.since(), at(MINUTE));
    assert_eq!(cause.more(), 1);
}

#[test]
fn a_healthy_page_gets_the_day_of_now() {
    let mut page = Page::new(vec![value("list", 0, 48 * HOUR)]);
    page.shown_day = Some(day("2026-12-28"));
    assert_eq!(confirmed(&page.state(0)), day("2026-12-28"));
    assert_eq!(confirmed(&page.state(TO_MIDNIGHT)), day("2026-12-29"));
}

#[test]
fn a_page_with_a_fault_gets_no_new_day() {
    let mut page = Page::new(vec![faulted(value("list", 0, 48 * HOUR))]);
    page.shown_day = Some(day("2026-12-28"));
    assert_eq!(confirmed(&page.state(TO_MIDNIGHT)), day("2026-12-28"));
    // With no day shown yet, the day of the last good check of the value.
    page.shown_day = None;
    page.values = vec![faulted(value("list", 0, 100 * HOUR))];
    if let Held::Answer { checked, .. } = &mut page.values[0].held {
        *checked = at(0) - Duration::from_secs(24 * HOUR);
    }
    assert_eq!(confirmed(&page.state(0)), day("2026-12-27"));
}

/// The text of a page that read `today` is from the day of its compile: only a new
/// compile gives it a new day.
#[test]
fn a_page_that_read_today_shows_the_day_of_its_compile() {
    let mut page = Page::new(Vec::new());
    page.read_today = true;
    assert_eq!(
        confirmed(&page.state(TO_MIDNIGHT + HOUR)),
        day("2026-12-28")
    );
}

#[test]
fn only_a_healthy_page_that_does_not_decide_may_get_a_new_day() {
    let may = |page: &Page, now: u64| page.compiled().may_get_new_day(at(now));
    let healthy = Page::new(vec![value("list", 0, HOUR), forever("menu")]);
    assert!(may(&healthy, HOUR - 1));
    assert!(may(&Page::new(Vec::new()), 100 * HOUR));
    assert!(!may(&healthy, HOUR));
    assert!(!may(&Page::deciding(vec![value("list", 0, HOUR)]), 0));
    assert!(!may(&Page::new(vec![faulted(value("list", 0, HOUR))]), 0));
    assert!(!may(&Page::new(vec![missing("list", 0)]), 0));
    let mut ended = Page::new(vec![value("list", 0, HOUR)]);
    ended.on_fault = Some(OnFault::NoAnswer);
    assert!(!may(&ended, HOUR));
}

#[test]
fn the_new_day_of_a_page_is_in_the_first_hour_and_always_the_same() {
    let midnight = at(TO_MIDNIGHT);
    let next = day("2026-12-29");
    let offset = |name: &str| {
        let at = new_day_at(next, name).unwrap();
        assert_eq!(new_day_at(next, name), Some(at), "{name}");
        let offset = at.duration_since(midnight).unwrap();
        assert!(offset < Duration::from_secs(HOUR), "{name}: {offset:?}");
        offset
    };
    let offsets: std::collections::HashSet<_> = (0..100)
        .map(|n| offset(&format!("notes/page-{n}.md")))
        .collect();
    assert!(offsets.len() > 90, "{}", offsets.len());
    assert_eq!(
        new_day_at(day("2026-12-30"), "a.md").unwrap(),
        new_day_at(next, "a.md").unwrap() + Duration::from_secs(24 * HOUR)
    );
}

#[test]
fn a_new_end_or_day_keeps_the_version() {
    let deciding = |checked: u64| Page::deciding(vec![value("gate", checked, HOUR)]).state(checked);
    assert_ne!(deciding(0), deciding(MINUTE), "control: another end");
    assert_eq!(deciding(0).version(), deciding(MINUTE).version());

    let quiet = Page::new(Vec::new());
    assert_ne!(
        quiet.state(0),
        quiet.state(24 * HOUR),
        "control: another day"
    );
    assert_eq!(quiet.state(0).version(), quiet.state(24 * HOUR).version());
}

#[test]
fn an_end_a_fault_a_stop_and_a_removed_yes_change_the_version() {
    let deciding = Page::deciding(vec![value("gate", 0, HOUR)]);
    let quiet = Page::new(vec![value("gate", 0, HOUR)]);
    let mut other = Page::new(vec![value("gate", 0, HOUR)]);
    other.output = CompiledOutput::Markdown("# Gate\n\nNo\n".to_owned());
    let broken = State::Broken(Broken::panicked(at(0)));
    let State::Stopped { kept, .. } = quiet.state(0).stopped(at(0)) else {
        panic!("a stopped page");
    };
    let waits = State::NeedsYes { kept };
    let pairs = [
        (
            "end of a deciding page",
            deciding.state(0),
            deciding.state(HOUR),
        ),
        ("fault that shows", quiet.state(0), quiet.state(HOUR)),
        ("stop", quiet.state(0), quiet.state(0).stopped(at(0))),
        (
            "stop of a deciding page",
            deciding.state(0),
            deciding.state(0).stopped(at(0)),
        ),
        (
            "stop of an old page",
            quiet.state(HOUR),
            quiet.state(HOUR).stopped(at(0)),
        ),
        (
            "removed yes",
            quiet.state(0),
            State::NeedsYes { kept: None },
        ),
        (
            "waits with its text",
            State::NeedsYes { kept: None },
            waits.clone(),
        ),
        ("broken", quiet.state(0), broken),
        ("other text", quiet.state(0), other.state(0)),
    ];
    for (case, before, after) in pairs {
        assert_ne!(before.version(), after.version(), "{case}");
    }
}

/// At a stop, a page that decides keeps no text. Another page keeps the text that it has.
#[test]
fn a_stop_keeps_text_only_on_a_page_that_does_not_decide() {
    let kept = |state: State| match state.stopped(at(MINUTE)) {
        State::Stopped { since, kept } => {
            assert_eq!(since, at(MINUTE));
            kept.map(|kept| (kept.body.text().to_owned(), kept.old.is_some()))
        }
        other => panic!("not stopped: {other:?}"),
    };
    let text = "# Gate\n\nYes\n".to_owned();
    let quiet = Page::new(vec![value("gate", 0, HOUR)]);
    assert_eq!(kept(quiet.state(0)), Some((text.clone(), false)));
    assert_eq!(kept(quiet.state(HOUR)), Some((text.clone(), true)));

    let mut deciding = Page::deciding(vec![value("gate", 0, HOUR)]);
    assert_eq!(kept(deciding.state(0)), None);
    deciding.on_fault = Some(OnFault::Old);
    assert_eq!(kind(&deciding.state(HOUR)), "old");
    assert_eq!(kept(deciding.state(HOUR)), None);
    assert_eq!(kept(State::NeedsYes { kept: None }), None);
    // A page that waits with its text keeps it at a stop.
    let State::Stopped { kept: of_old, .. } = quiet.state(HOUR).stopped(at(0)) else {
        panic!("a stopped page");
    };
    let waits = State::NeedsYes { kept: of_old };
    assert_eq!(kept(waits), Some((text.clone(), true)));

    // A second stop keeps the time of the first one.
    let twice = quiet.state(0).stopped(at(0)).stopped(at(MINUTE));
    assert_eq!(twice, quiet.state(0).stopped(at(0)));
}

/// An error of the template gives its code, and its line only when the error is in that
/// template.
#[test]
fn a_broken_page_has_the_code_and_the_line_of_its_template() {
    let files = [
        ("page.mds", "a\n{{ nothing }}\n"),
        ("main.mds", "@import \"./lib.mds\" as lib\n{{lib.f()}}\n"),
        ("lib.mds", "@define f():\n{{ nothing }}\n@end\n"),
    ];
    let files: std::collections::HashMap<String, String> = files
        .iter()
        .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
        .collect();
    let error =
        |entry: &str| mds::compile_virtual_with_deps(files.clone(), entry, None).unwrap_err();
    let broken = Broken::error(&error("page.mds"), "page.mds", at(0));
    assert_eq!(broken.code, "mds::undefined_var");
    assert_eq!(broken.line, Some(2));
    let broken = Broken::error(&error("main.mds"), "main.mds", at(0));
    assert_eq!(broken.code, "mds::undefined_var");
    assert_eq!(broken.line, None);
}

// ── The publisher and the ends ──────────────────────────────────────────────

fn network(data: &[(&str, String, &str)], body: &str) -> String {
    let lines: Vec<String> = data
        .iter()
        .map(|(name, url, cache)| format!("{name}: {{url: '{url}', cache: {cache}}}"))
        .collect();
    page(&lines, body)
}

/// A server whose answer a test can change.
fn telling(value: &Arc<Mutex<String>>) -> Server {
    let value = Arc::clone(value);
    Server::scripted(move |_| json(&value.lock().unwrap()))
}

fn json(id: &str) -> String {
    reply(
        "200 OK",
        &[("content-type", "application/json")],
        &format!(r#"{{"id":"{id}"}}"#),
    )
}

/// A server that answers once, and then not before the gate opens.
fn once_then(gate: &Gate) -> Server {
    let (gate, count) = (gate.clone(), AtomicUsize::new(0));
    Server::scripted(move |_| {
        if count.fetch_add(1, Ordering::SeqCst) > 0 {
            gate.pass();
        }
        json("1")
    })
}

const BOTH: &str = "@if a.id == \"1\" && b.id == \"1\":\nopen\n@end\n{{a.id}} {{b.id}}";

#[test]
fn a_page_of_two_values_shows_the_earlier_end_and_a_new_render_keeps_it() {
    let world = World::new();
    let (slow, fast) = (Server::start(), Server::start());
    let site = Site::new(&world, "docs");
    let data = [("a", slow.url("/a"), "1h"), ("b", fast.url("/b"), "5m")];
    let template =
        network(&data, &format!("{BOTH} {{{{d.n}}}}")).replace("data:\n", "data:\n  d: ./d.json\n");
    site.template("p", &template);
    site.put("_templates/d.json", r#"{"n": "one"}"#);
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer
        .wait_for("p", "Valid until 2030-03-17T17:51:40Z");
    settle(&publisher);

    site.clock.pass(100);
    site.put("_templates/d.json", r#"{"n": "two"}"#);
    publisher.files_changed(vec![site.path("_templates/d.json")]);
    let text = site.writer.wait_for("p", "two");

    assert!(text.contains("Valid until 2030-03-17T17:51:40Z"), "{text}");
    assert_eq!((slow.count(), fast.count()), (1, 1));
}

#[test]
fn a_clock_jump_past_the_end_makes_each_value_due_and_changes_the_page() {
    let world = World::new();
    let gate = Gate::default();
    let (a, b) = (once_then(&gate), once_then(&gate));
    let site = Site::new(&world, "docs");
    let data = [("a", a.url("/a"), "1h"), ("b", b.url("/b"), "1h")];
    site.template("p", &network(&data, BOTH));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "open");
    settle(&publisher);

    pass(&site, &publisher, 2 * 24 * 3600);
    let text = site.writer.wait_for("p", "No answer now.");

    assert!(!text.contains("open"), "{text}");
    a.wait_for(2);
    b.wait_for(2);
    gate.open();
}

#[test]
fn an_older_second_value_is_checked_before_the_publish() {
    let world = World::new();
    let value = Arc::new(Mutex::new("1".to_owned()));
    let fast = telling(&value);
    let gate = Gate::default();
    let slow = once_then(&gate);
    let site = Site::new(&world, "docs");
    let data = [("a", fast.url("/a"), "1m"), ("b", slow.url("/b"), "1h")];
    site.template("p", &network(&data, BOTH));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    let first = site.writer.wait_for("p", "open");
    settle(&publisher);
    *value.lock().unwrap() = "2".to_owned();

    // The fast value changes; the slow one is 50 seconds old.
    pass(&site, &publisher, 50);
    slow.wait_for(2);
    settle(&publisher);

    assert_eq!(site.writer.file("p").unwrap(), first);
    gate.open();
    site.writer.wait_for("p", "2 1");
}

#[test]
fn an_unchanged_answer_gives_a_new_end_with_no_compile() {
    let world = World::new();
    let server = Server::scripted(|head| {
        if head.contains("if-none-match") {
            reply("304 Not Modified", &[], "")
        } else {
            reply(
                "200 OK",
                &[("content-type", "application/json"), ("etag", "\"v1\"")],
                r#"{"id":"1"}"#,
            )
        }
    });
    let site = Site::new(&world, "docs");
    let data = [("a", server.url("/a"), "1m")];
    site.template("p", &network(&data, "@if a.id == \"1\":\nopen\n@end"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer
        .wait_for("p", "Valid until 2030-03-17T17:47:40Z");
    settle(&publisher);
    let compiles = site.checks.of("p");

    pass(&site, &publisher, 50);
    site.writer
        .wait_for("p", "Valid until 2030-03-17T17:48:30Z");
    settle(&publisher);

    assert_eq!(site.checks.of("p"), compiles);
}

/// The pages of the next tests: one shows the value `a`, the other decides by it.
fn shows_and_decides(site: &Site, data: &[(&str, String, &str)]) {
    site.template("shows", &network(data, "value {{a.id}}"));
    let body = "@if a.id == \"1\":\nopen\n@end\nvalue {{a.id}}";
    site.template("decides", &network(data, body));
    site.allow(&["shows", "decides"]);
}

/// Let `seconds` pass, in which `a` gets another value, and hold both pages while they
/// are made again. Until then the file and a reader have the text of before; the next text
/// of each is the new one.
#[track_caller]
fn the_next_text_has_the_new_value(site: &Site, publisher: &Publisher, seconds: u64) {
    let pages = ["shows", "decides"];
    let before = pages.map(|page| {
        let snapshot = publisher.published().snapshot();
        let shown = snapshot.page(page).unwrap().shown.clone().unwrap();
        (site.writer.calls(page).len(), shown)
    });
    let holds = pages.map(|page| site.checks.hold(page));
    site.clock.pass(seconds);
    publisher.wake();
    for (at, page) in pages.into_iter().enumerate() {
        holds[at].entered();
        let (_, old) = &before[at];
        assert_eq!(site.writer.file(page).unwrap(), &*old.text, "{page}");
        let waited = publisher.published().wait(
            page,
            Some(&old.version),
            Instant::now() + Duration::from_millis(50),
        );
        assert!(matches!(waited, Waited::Same), "{page}: {waited:?}");
    }
    holds.iter().for_each(|held| held.open());
    for (at, page) in pages.into_iter().enumerate() {
        site.writer.wait_for(page, "value 2");
        let (calls, _) = before[at];
        for text in &site.writer.calls(page)[calls..] {
            assert!(text.contains("value 2"), "{page}: {text}");
        }
    }
}

#[test]
fn a_new_value_after_an_equal_answer_is_the_next_text_of_its_page() {
    let world = World::new();
    let value = Arc::new(Mutex::new("1".to_owned()));
    let server = telling(&value);
    let site = Site::new(&world, "docs");
    shows_and_decides(&site, &[("a", server.url("/a"), "1m")]);
    let publisher = site.start(&["shows", "decides"]);
    site.writer.wait_for("shows", "value 1");
    site.writer.wait_for("decides", "open");
    settle(&publisher);
    // The same answer gives a new end, with no compile.
    pass(&site, &publisher, 50);
    site.writer
        .wait_for("decides", "Valid until 2030-03-17T17:48:30Z");
    settle(&publisher);

    // After the end that the compile gave, and before the newest one.
    *value.lock().unwrap() = "2".to_owned();
    the_next_text_has_the_new_value(&site, &publisher, 50);
}

#[test]
fn a_source_that_comes_back_with_a_new_value_changes_the_page_one_time() {
    let world = World::new();
    let count = Arc::new(AtomicUsize::new(0));
    let back = Arc::new(AtomicBool::new(false));
    let (counted, answers) = (Arc::clone(&count), Arc::clone(&back));
    let server = Server::scripted(move |_| {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            json("1")
        } else if answers.load(Ordering::SeqCst) {
            json("2")
        } else {
            // No next request before the source is back.
            reply("500 Internal Server Error", &[("retry-after", "300")], "")
        }
    });
    let site = Site::new(&world, "docs");
    shows_and_decides(&site, &[("a", server.url("/a"), "1m")]);
    let publisher = site.start(&["shows", "decides"]);
    site.writer.wait_for("shows", "value 1");
    site.writer.wait_for("decides", "open");
    settle(&publisher);
    pass(&site, &publisher, 50);
    server.wait_for(2);
    settle(&publisher);
    pass(&site, &publisher, 11);
    site.writer.wait_for("shows", "OLD:");
    // The page says the status once the failed request is taken in.
    site.writer.wait_for("decides", "HTTP status 500");
    settle(&publisher);

    back.store(true, Ordering::SeqCst);
    the_next_text_has_the_new_value(&site, &publisher, 600);
}

#[test]
fn a_page_keeps_its_good_text_while_a_slow_source_takes_the_new_value() {
    let world = World::new();
    let value = Arc::new(Mutex::new("1".to_owned()));
    let server = telling(&value);
    let gate = Gate::default();
    let held = gate.clone();
    let slow = Server::scripted(move |head| {
        if head.contains("of=2") {
            held.pass();
        }
        json("b")
    });
    let site = Site::new(&world, "docs");
    let data = [
        ("a", server.url("/a"), "1m"),
        ("b", slow.url("/b?of={{a.id}}"), "1h"),
    ];
    shows_and_decides(&site, &data);
    for page in ["shows", "decides"] {
        let text = std::fs::read_to_string(site.path(&format!("_templates/{page}.mds"))).unwrap();
        site.template(page, &format!("{text}\n{{{{b.id}}}}"));
    }
    site.allow(&["shows", "decides"]);
    let publisher = site.start(&["shows", "decides"]);
    site.writer.wait_for("shows", "value 1");
    site.writer.wait_for("decides", "open");
    settle(&publisher);
    pass(&site, &publisher, 50);
    site.writer
        .wait_for("decides", "Valid until 2030-03-17T17:48:30Z");
    settle(&publisher);
    let before = ["shows", "decides"].map(|page| site.writer.file(page).unwrap());

    *value.lock().unwrap() = "2".to_owned();
    site.clock.pass(50);
    publisher.wake();
    slow.wait_for(2);

    for (page, before) in ["shows", "decides"].into_iter().zip(before) {
        assert_eq!(site.writer.file(page).unwrap(), before, "{page}");
    }
    pass(&site, &publisher, 11);
    // The end of its last check still ends the text, as the file says.
    for (page, part) in [("shows", "OLD:"), ("decides", "No answer now.")] {
        let ended = site.writer.file(page).unwrap();
        assert!(ended.contains(part), "{page}: {ended}");
    }
    gate.open();
    site.writer.wait_for("shows", "value 2");
    site.writer.wait_for("decides", "value 2");
}

/// The entry `name` of the address of `server`, as a notice names it.
fn label(name: &str, server: &Server) -> String {
    format!("{name} ({})", server.url("").trim_start_matches("http://"))
}

/// The address of each request that `server` got.
fn addresses(server: &Server) -> Vec<String> {
    let heads = server.heads();
    let address = |head: &String| {
        head.split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_owned()
    };
    heads.iter().map(address).collect()
}

/// The addresses of the requests of `server`, once it has read `count` of them.
#[track_caller]
fn requests(server: &Server, count: usize) -> Vec<String> {
    until("the source got too few requests", || {
        Some(addresses(server)).filter(|seen| seen.len() >= count)
    })
}

/// A source whose address holds another value: for the value `2` it answers once `gate`
/// is open.
fn held_for_two(gate: &Gate, body: &'static str) -> Server {
    let gate = gate.clone();
    Server::scripted(move |head| {
        if head.contains("of=2") {
            gate.pass();
        }
        reply("200 OK", &[("content-type", "application/json")], body)
    })
}

/// The pages `shows` and `decides` of the value `a` of `fast`, kept 1 minute, and of the
/// value `b` of `slow`, kept 1 hour, whose address holds `a`.
fn fast_and_slow(site: &Site, fast: &Server, slow: &Server) {
    let data = [
        ("a", fast.url("/a"), "1m"),
        ("b", slow.url("/b?of={{a.id}}"), "1h"),
    ];
    let shows = "value {{a.id}}\n{{b.id}}";
    site.template("shows", &network(&data, shows));
    let decides = "@if a.id == \"1\":\nopen\n@end\nvalue {{a.id}}\n{{b.id}}";
    site.template("decides", &network(&data, decides));
    site.allow(&["shows", "decides"]);
}

/// Each of the two pages ends its text and names `named`, and not `other`.
#[track_caller]
fn each_page_names(site: &Site, named: &str, other: &str) {
    for (page, part) in [("shows", "OLD:"), ("decides", "No answer now.")] {
        let text = site.writer.wait_for(page, part);
        assert!(text.contains(named), "{page} does not name {named}: {text}");
        assert!(!text.contains(other), "{page} names {other}: {text}");
        assert!(!text.contains("more"), "{page}: {text}");
    }
}

#[test]
fn a_new_value_asks_the_source_that_uses_it_one_time() {
    let world = World::new();
    let value = Arc::new(Mutex::new("1".to_owned()));
    let fast = telling(&value);
    let gate = Gate::default();
    let slow = held_for_two(&gate, r#"{"id":"b"}"#);
    let site = Site::new(&world, "docs");
    fast_and_slow(&site, &fast, &slow);
    let publisher = site.start(&["shows", "decides"]);
    site.writer.wait_for("shows", "value 1");
    site.writer.wait_for("decides", "open");
    settle(&publisher);

    *value.lock().unwrap() = "2".to_owned();
    pass(&site, &publisher, 50);
    slow.wait_for(2);
    gate.open();
    site.writer.wait_for("shows", "value 2");
    site.writer.wait_for("decides", "value 2");
    settle(&publisher);

    assert_eq!(addresses(&slow), ["/b?of=1", "/b?of=2"]);
}

#[test]
fn a_slow_source_that_misses_its_time_is_the_one_that_is_named() {
    let live = Folder::new();
    let site = Site {
        folder: Arc::clone(&live.folder),
        clock: Arc::clone(&live.clock),
        writer: Arc::default(),
        checks: Arc::default(),
    };
    let value = Arc::new(Mutex::new("1".to_owned()));
    let fast = telling(&value);
    let gate = Gate::default();
    let slow = held_for_two(&gate, r#"{"id":"b"}"#);
    fast_and_slow(&site, &fast, &slow);
    let mut setup = live.setup();
    setup.watchers = None;
    setup.look_every = Duration::from_secs(HOUR);
    let running = live.start_with(setup);
    assert!(running.look_now(LIMIT), "the look did not end");
    live.holds("shows.md", "value 1");
    live.holds("decides.md", "open");
    assert!(running.settle(LIMIT), "the publisher did not end");

    *value.lock().unwrap() = "2".to_owned();
    live.clock.pass(50);
    until("the slow source got no request for the new value", || {
        addresses(&slow)
            .contains(&"/b?of=2".to_owned())
            .then_some(())
    });
    live.clock.pass(11);

    let (named, other) = (label("b", &slow), label("a", &fast));
    for (page, part) in [("shows", "OLD:"), ("decides", "No answer now.")] {
        let file = live.holds(&format!("{page}.md"), part);
        let read = match from_program(&live, &format!("{page}.md"), &[]) {
            Ok(reading) => reading.text,
            Err(error) => error.text().unwrap_or_default().to_owned(),
        };
        for text in [&file, &read] {
            assert!(text.contains(part), "{page}: {text}");
            assert!(text.contains(&named), "{page} does not name b: {text}");
            assert!(!text.contains(&other), "{page} names a: {text}");
            assert!(!text.contains("more"), "{page}: {text}");
        }
    }
    gate.open();
    live.holds("shows.md", "value 2");
    live.holds("decides.md", "value 2");
}

#[test]
fn a_fast_source_that_gives_no_answer_is_the_one_that_is_named() {
    let world = World::new();
    let gate = Gate::default();
    let fast = once_then(&gate);
    let slow = held_for_two(&gate, r#"{"id":"b"}"#);
    let site = Site::new(&world, "docs");
    fast_and_slow(&site, &fast, &slow);
    let publisher = site.start(&["shows", "decides"]);
    site.writer.wait_for("shows", "value 1");
    site.writer.wait_for("decides", "open");
    settle(&publisher);

    pass(&site, &publisher, 50);
    fast.wait_for(2);
    pass(&site, &publisher, 11);

    each_page_names(&site, &label("a", &fast), &label("b", &slow));
    gate.open();
}

/// The control of the test before: with no answer of either source, the page names the
/// one that ended first.
#[test]
fn of_two_sources_with_no_answer_the_one_that_ended_first_is_named() {
    let world = World::new();
    let gate = Gate::default();
    let (first, second) = (once_then(&gate), once_then(&gate));
    let site = Site::new(&world, "docs");
    let data = [("b", first.url("/b"), "1m"), ("a", second.url("/a"), "2m")];
    site.template("p", &network(&data, BOTH));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "open");
    settle(&publisher);

    pass(&site, &publisher, 121);

    let named = format!("No answer now. {} and 1 more:", label("b", &first));
    site.writer.wait_for("p", &named);
    gate.open();
}

#[test]
fn a_source_that_answers_after_its_time_is_still_the_one_that_is_named() {
    let world = World::new();
    let (late, gate) = (Gate::default(), Gate::default());
    let (held, count) = (late.clone(), AtomicUsize::new(0));
    let fast = Server::scripted(move |_| {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            return json("1");
        }
        held.pass();
        json("2")
    });
    let slow = held_for_two(&gate, r#"{"id":"b"}"#);
    let site = Site::new(&world, "docs");
    fast_and_slow(&site, &fast, &slow);
    let publisher = site.start(&["shows", "decides"]);
    site.writer.wait_for("shows", "value 1");
    site.writer.wait_for("decides", "open");
    settle(&publisher);
    pass(&site, &publisher, 50);
    fast.wait_for(2);
    pass(&site, &publisher, 11);
    let (named, other) = (label("a", &fast), label("b", &slow));
    each_page_names(&site, &named, &other);

    late.open();
    let seen = requests(&slow, 2);
    settle(&publisher);

    assert_eq!(seen, ["/b?of=1", "/b?of=2"]);
    each_page_names(&site, &named, &other);
    gate.open();
}

/// The end can pass after the answer of the fast source and before the request to the
/// slow one, while the page is compiled.
#[test]
fn a_source_that_is_asked_after_the_end_is_named_at_once() {
    let world = World::new();
    let value = Arc::new(Mutex::new("1".to_owned()));
    let fast = telling(&value);
    let gate = Gate::default();
    let slow = held_for_two(&gate, r#"{"id":"b"}"#);
    let site = Site::new(&world, "docs");
    fast_and_slow(&site, &fast, &slow);
    let publisher = site.start(&["shows", "decides"]);
    site.writer.wait_for("shows", "value 1");
    site.writer.wait_for("decides", "open");
    settle(&publisher);
    *value.lock().unwrap() = "2".to_owned();
    let holds = ["shows", "decides"].map(|page| site.checks.hold(page));
    site.clock.pass(50);
    publisher.wake();
    holds.iter().for_each(|held| held.entered());
    site.clock.pass(11);
    publisher.wake();
    site.writer.wait_for("shows", "OLD:");
    site.writer.wait_for("decides", "No answer now.");

    holds.iter().for_each(|held| held.open());
    slow.wait_for(2);

    let named = label("b", &slow);
    site.writer.wait_for("shows", &format!("OLD: {named}"));
    site.writer
        .wait_for("decides", &format!("No answer now. {named}:"));
    gate.open();
}

#[test]
fn a_check_of_an_older_value_that_misses_its_time_is_named() {
    let world = World::new();
    let value = Arc::new(Mutex::new("1".to_owned()));
    let fast = telling(&value);
    let gate = Gate::default();
    let slow = once_then(&gate);
    let site = Site::new(&world, "docs");
    let data = [("a", fast.url("/a"), "1m"), ("b", slow.url("/b"), "1h")];
    site.template("p", &network(&data, BOTH));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "open");
    settle(&publisher);
    *value.lock().unwrap() = "2".to_owned();
    pass(&site, &publisher, 50);
    slow.wait_for(2);
    settle(&publisher);

    pass(&site, &publisher, 11);

    let named = format!("No answer now. {}:", label("b", &slow));
    site.writer.wait_for("p", &named);
    gate.open();
    site.writer.wait_for("p", "2 1");
}

/// The slow source has the fast one in its address and is late itself: its old request and
/// its new one are one source.
#[test]
fn a_source_that_is_late_for_two_requests_is_named_one_time() {
    let world = World::new();
    let value = Arc::new(Mutex::new("1".to_owned()));
    let fast = telling(&value);
    let gate = Gate::default();
    let slow = once_then(&gate);
    let site = Site::new(&world, "docs");
    let data = [
        ("a", fast.url("/a"), "1m"),
        ("b", slow.url("/b?of={{a.id}}"), "1m"),
    ];
    shows_and_decides(&site, &data);
    let publisher = site.start(&["shows", "decides"]);
    site.writer.wait_for("shows", "value 1");
    site.writer.wait_for("decides", "open");
    settle(&publisher);
    *value.lock().unwrap() = "2".to_owned();
    let pages = ["shows", "decides"];
    let before = pages.map(|page| site.checks.of(page));
    pass(&site, &publisher, 50);
    // The second request waits in the queue of its origin, so the server does not see it.
    // Each page asks for it at the end of its second round.
    until("the pages did not get the new value", || {
        let rounds = pages.iter().zip(before);
        let asked = |(page, before): (&&str, usize)| site.checks.of(page) >= before + 2;
        rounds.into_iter().all(asked).then_some(())
    });
    assert_eq!(requests(&slow, 2), ["/b?of=1", "/b?of=1"]);
    settle(&publisher);

    pass(&site, &publisher, 11);

    each_page_names(&site, &label("b", &slow), &label("a", &fast));
    gate.open();
}

/// The age of a new value counts from its request, which can be long ago.
#[test]
fn a_new_value_that_took_long_is_not_asked_for_again() {
    let world = World::new();
    let gate = Gate::default();
    let (held, count) = (gate.clone(), AtomicUsize::new(0));
    let fast = Server::scripted(move |_| {
        if count.fetch_add(1, Ordering::SeqCst) == 0 {
            return json("1");
        }
        held.pass();
        json("2")
    });
    let site = Site::new(&world, "docs");
    let data = [("a", fast.url("/a"), "1m")];
    let body = "@if a.id == \"1\":\nopen\n@end\nvalue {{a.id}}";
    site.template("p", &network(&data, body));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "open");
    settle(&publisher);
    pass(&site, &publisher, 50);
    fast.wait_for(2);
    pass(&site, &publisher, 11);
    site.writer.wait_for("p", "No answer now.");

    gate.open();
    site.writer.wait_for("p", "value 2");
    settle(&publisher);

    assert_eq!(fast.count(), 2);
}

#[test]
fn a_list_page_names_the_slow_source_and_not_the_fast_one() {
    let world = World::new();
    let value = Arc::new(Mutex::new("1".to_owned()));
    let fast = telling(&value);
    let gate = Gate::default();
    let slow = held_for_two(&gate, r#"{"names":["billing"]}"#);
    let site = Site::new(&world, "docs");
    let template = format!(
        "---\nask:\n  service: {{from: b.names}}\ndata:\n  a: {{url: '{}', cache: 1m}}\n  \
         b: {{url: '{}', cache: 1h}}\n---\n{{{{ask.service}}}} {{{{a.id}}}}\n",
        fast.url("/a"),
        slow.url("/b?of={{a.id}}")
    );
    site.template("p", &template);
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer.wait_for("p", "billing");
    settle(&publisher);
    *value.lock().unwrap() = "2".to_owned();
    pass(&site, &publisher, 50);
    slow.wait_for(2);
    settle(&publisher);

    pass(&site, &publisher, 11);

    let text = site.writer.wait_for("p", "No answer now.");
    assert!(text.contains(&label("b", &slow)), "{text}");
    assert!(!text.contains(&label("a", &fast)), "{text}");
    gate.open();
}

#[test]
fn a_new_day_needs_a_compile_only_for_a_page_that_read_today() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("plain", "text\n");
    site.template("dated", "on {{today}}\n");
    let publisher = site.start(&["plain", "dated"]);
    site.writer.wait_for("plain", "Confirmed on 2030-03-17");
    site.writer.wait_for("dated", "on 2030-03-17");
    settle(&publisher);
    let (plain, dated) = (site.checks.of("plain"), site.checks.of("dated"));
    let next = Date::parse("2030-03-18").unwrap();
    let to = |page: &str| {
        let moment = new_day_at(next, page).unwrap();
        moment.duration_since(site.clock.wall()).unwrap().as_secs()
    };

    // One second before its moment a page keeps its day.
    pass(&site, &publisher, to("plain") - 1);
    assert!(site.writer.file("plain").unwrap().contains("on 2030-03-17"));
    pass(&site, &publisher, 1);
    site.writer.wait_for("plain", "Confirmed on 2030-03-18");
    pass(&site, &publisher, 3600);
    site.writer.wait_for("dated", "on 2030-03-18");
    settle(&publisher);

    assert_eq!(site.checks.of("plain"), plain);
    assert!(site.checks.of("dated") > dated);
}

#[test]
fn a_page_that_decides_and_read_today_is_compiled_again_at_midnight() {
    let world = World::new();
    let server = Server::replying(json("1"));
    let site = Site::new(&world, "docs");
    let data = [("a", server.url("/a"), "12h")];
    site.template(
        "due",
        &network(&data, "@if a.id == \"1\":\nopen\n@end\non {{today}}"),
    );
    site.allow(&["due"]);
    let publisher = site.start(&["due"]);
    let first = site
        .writer
        .wait_for("due", "Valid until 2030-03-18T00:00:00Z");
    assert!(first.contains("on 2030-03-17"), "{first}");
    settle(&publisher);

    // It is 17:46:40 now.
    pass(&site, &publisher, 6 * 3600 + 13 * 60 + 21);

    site.writer.wait_for("due", "on 2030-03-18");
}

#[test]
fn a_page_of_local_data_that_decides_reads_it_again_before_its_end() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template(
        "p",
        "---\ndata:\n  d: ./d.json\n---\n@if d.n:\n{{d.n}}\n@end\n",
    );
    site.put("_templates/d.json", r#"{"n": "one"}"#);
    let publisher = site.start(&["p"]);
    site.writer
        .wait_for("p", "Valid until 2030-03-17T17:56:40Z");
    settle(&publisher);

    // The publisher is not told of this change.
    site.put("_templates/d.json", r#"{"n": "two"}"#);
    pass(&site, &publisher, 8 * 60);

    let text = site.writer.wait_for("p", "two");
    assert!(text.contains("Valid until 2030-03-17T18:04:40Z"), "{text}");
}

#[test]
fn a_value_that_a_check_renewed_still_ends() {
    let world = World::new();
    let gate = Gate::default();
    let (held, count) = (gate.clone(), AtomicUsize::new(0));
    let server = Server::scripted(move |_| match count.fetch_add(1, Ordering::SeqCst) {
        0 => reply(
            "200 OK",
            &[("content-type", "application/json"), ("etag", "\"v1\"")],
            r#"{"id":"1"}"#,
        ),
        1 => reply("304 Not Modified", &[], ""),
        _ => {
            held.pass();
            json("1")
        }
    });
    let site = Site::new(&world, "docs");
    let data = [("a", server.url("/a"), "1m")];
    site.template("decides", &network(&data, "@if a.id == \"1\":\nopen\n@end"));
    site.template("shows", &network(&data, "{{a.id}}"));
    site.allow(&["decides", "shows"]);
    let publisher = site.start(&["decides", "shows"]);
    let shows = site.writer.wait_for("shows", "Confirmed on");
    site.writer.wait_for("decides", "Valid until");
    settle(&publisher);
    pass(&site, &publisher, 50);
    site.writer
        .wait_for("decides", "Valid until 2030-03-17T17:48:30Z");

    pass(&site, &publisher, 50);
    server.wait_for(3);
    assert_eq!(site.writer.file("shows").unwrap(), shows);
    pass(&site, &publisher, 11);

    site.writer.wait_for("shows", "OLD:");
    gate.open();
}

/// The text of a page that shows `today` is wrong from midnight on, so it does not wait
/// for the moment of its new day.
#[test]
fn a_page_that_shows_today_is_compiled_again_at_midnight() {
    let world = World::new();
    let site = Site::new(&world, "docs");
    site.template("dated", "on {{today}}\n");
    let publisher = site.start(&["dated"]);
    site.writer.wait_for("dated", "on 2030-03-17");
    settle(&publisher);
    let midnight = Date::parse("2030-03-18").unwrap();
    let moment = new_day_at(midnight, "dated").unwrap();
    assert!(moment > midnight.start().unwrap() + std::time::Duration::from_secs(1));

    // It is 17:46:40 now.
    pass(&site, &publisher, 6 * 3600 + 13 * 60 + 21);

    let text = site.writer.wait_for("dated", "\non 2030-03-18");
    assert!(text.contains("Confirmed on 2030-03-18"), "{text}");
}

#[test]
fn a_long_cache_does_not_keep_a_local_file_past_its_ten_minutes() {
    let world = World::new();
    let server = telling(&Arc::new(Mutex::new("1".to_owned())));
    let site = Site::new(&world, "docs");
    let data = [("gate", server.url("/g"), "24h")];
    let template = network(&data, "@if gate.id == \"1\":\n{{d.n}}\n@end")
        .replace("data:\n", "data:\n  d: ./d.json\n");
    site.template("p", &template);
    site.put("_templates/d.json", r#"{"n": "one"}"#);
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    site.writer
        .wait_for("p", "Valid until 2030-03-17T17:56:40Z");
    settle(&publisher);

    // The publisher is not told of this change.
    site.put("_templates/d.json", r#"{"n": "two"}"#);
    pass(&site, &publisher, 8 * 60);

    let text = site.writer.wait_for("p", "two");
    assert!(text.contains("Valid until 2030-03-17T18:04:40Z"), "{text}");
    assert_eq!(server.count(), 1);
}

#[test]
fn a_page_with_only_an_address_keeps_the_end_of_the_address() {
    let world = World::new();
    let server = telling(&Arc::new(Mutex::new("1".to_owned())));
    let site = Site::new(&world, "docs");
    let data = [("gate", server.url("/g"), "24h")];
    site.template("p", &network(&data, "@if gate.id == \"1\":\nopen\n@end"));
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);
    let text = site
        .writer
        .wait_for("p", "Valid until 2030-03-18T17:46:40Z");
    settle(&publisher);

    pass(&site, &publisher, 11 * 60);

    assert_eq!(site.writer.file("p").unwrap(), text);
    assert_eq!((site.checks.of("p"), server.count()), (2, 1));
}

#[test]
fn a_listed_folder_with_no_page_is_local_data_too() {
    let world = World::new();
    let server = telling(&Arc::new(Mutex::new("1".to_owned())));
    let site = Site::new(&world, "docs");
    std::fs::create_dir(site.path("_templates/freezes")).unwrap();
    let data = [("gate", server.url("/g"), "24h")];
    let template = network(
        &data,
        "@if gate.id == \"1\":\nopen\n@end\n{{ length(freezes) }}",
    )
    .replace("data:\n", "data:\n  freezes: {pages: ./freezes}\n");
    site.template("p", &template);
    site.allow(&["p"]);
    let publisher = site.start(&["p"]);

    site.writer
        .wait_for("p", "Valid until 2030-03-17T17:56:40Z");
    settle(&publisher);
}
