//! What a live page is at a given time: its state, its end time, its day and its version.
//! All functions are pure: the tests give each time.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mds::{BadAnswer, CheckedUrl, CompiledOutput, Date, OnFault, TransportFailure};
use mds_runtime::page::{
    new_day_at, Broken, Compiled, Good, Held, PageValue, Refused, Source, State,
};
use mds_runtime::refresh::{Fault, ValueError};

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
        State::NeedsYes => "needs yes",
        State::Broken(_) => "broken",
        State::Stopped { .. } => "stopped",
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
    // A value from an address has its own end.
    page.values = vec![value("gate", 0, HOUR)];
    page.read_local = true;
    assert_eq!(end(&page.state(2 * MINUTE)), at(HOUR));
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
    // With a value: the local files do not count.
    page.local_read = 0;
    page.values = vec![value("gate", 0, 24 * HOUR)];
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
        ("removed yes", quiet.state(0), State::NeedsYes),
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
    assert_eq!(kept(quiet.state(HOUR)), Some((text, true)));

    let mut deciding = Page::deciding(vec![value("gate", 0, HOUR)]);
    assert_eq!(kept(deciding.state(0)), None);
    deciding.on_fault = Some(OnFault::Old);
    assert_eq!(kind(&deciding.state(HOUR)), "old");
    assert_eq!(kept(deciding.state(HOUR)), None);
    assert_eq!(kept(State::NeedsYes), None);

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
