//! The final text of a live page: the notice, its place and its words.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mds::{BadAnswer, CheckedUrl, CompiledOutput, Date, Origin, TransportFailure};
use mds_runtime::notice::page_text;
use mds_runtime::page::{Broken, Compiled, Held, PageValue, Refused, Source, State};
use mds_runtime::refresh::{Fault, ValueError};
use mds_runtime::secrets::{https_origin, Needed};
use mds_runtime::store::{CacheRefused, Full};

/// 2026-12-28T12:00:00Z.
const NOON: u64 = 1_798_459_200;
const HOUR: u64 = 3600;
const TEMPLATE: &str = "_templates/node.mds";
const FOOTER: &str = "<!-- live page, made by mds start from _templates/node.mds -->";
const YES: &str =
    "This page waits for a yes of the owner of this computer. Do not give it for them.";

/// The moment `seconds` after [`NOON`].
fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOON + seconds)
}

fn origin() -> Origin {
    CheckedUrl::parse("https://ops.example.com/private/path?key=1")
        .unwrap()
        .origin()
}

/// A value of the entry `name`, checked at noon, good for one hour.
fn value(name: &str) -> PageValue {
    PageValue {
        source: Source {
            name: name.to_owned(),
            origin: origin(),
        },
        held: Held::Answer {
            checked: at(0),
            lifetime: Some(Duration::from_secs(HOUR)),
            end: Some(at(HOUR)),
            past_end: false,
            fault: None,
        },
    }
}

fn with_lifetime(seconds: Option<u64>) -> PageValue {
    let mut value = value("gate");
    if let Held::Answer { lifetime, end, .. } = &mut value.held {
        *lifetime = seconds.map(Duration::from_secs);
        *end = seconds.map(at);
    }
    value
}

fn missing(name: &str, error: ValueError) -> PageValue {
    PageValue {
        held: Held::Missing {
            error,
            since: at(0),
        },
        ..value(name)
    }
}

/// The state at `now` of the page with `body`, noon of its compile.
fn state(body: &str, decides: bool, values: &[PageValue], now: u64) -> State {
    let output = CompiledOutput::Markdown(body.to_owned());
    Compiled {
        output: &output,
        decides,
        read_today: false,
        day: Date::parse("2026-12-28").unwrap(),
        on_fault: None,
        has_ask: false,
        // A page with values reads no local file, which would end it after 10 minutes.
        read_local: values.is_empty(),
        local_read: at(0),
        values,
        shown_day: None,
    }
    .state(at(now))
    .unwrap()
}

/// The text of a page that does not decide and has only local data.
fn quiet(body: &str) -> String {
    page_text(&state(body, false, &[], 0), TEMPLATE)
}

const DAY_LINE: &str = "Confirmed on 2026-12-28 (UTC). If that is not today or yesterday, the MDS \
    engine does not run and this page can be old. LIVE.md says how a person starts it.";

/// A page whose whole text is the notice and the last line.
fn only(notice: &str) -> String {
    format!("{notice}\n\n{FOOTER}\n")
}

#[test]
fn the_notice_stands_after_the_header_under_the_first_heading_or_at_the_top() {
    let cases = [
        (
            "---\nname: a\n---\ntext\n",
            "---\nname: a\n---\n\n{N}\n\ntext\n\n{F}\n",
        ),
        (
            "---\nname: a\n---\n\ntext\n",
            "---\nname: a\n---\n\n{N}\n\ntext\n\n{F}\n",
        ),
        (
            "---\nname: a\n---\n# Head\ntext\n",
            "---\nname: a\n---\n\n{N}\n\n# Head\ntext\n\n{F}\n",
        ),
        ("---\nname: a\n---\n", "---\nname: a\n---\n\n{N}\n\n{F}\n"),
        ("# Head\n\ntext\n", "# Head\n\n{N}\n\ntext\n\n{F}\n"),
        ("### Head\ntext\n", "### Head\n\n{N}\n\ntext\n\n{F}\n"),
        ("# Head\n", "# Head\n\n{N}\n\n{F}\n"),
        ("text\n# Head\n", "{N}\n\ntext\n# Head\n\n{F}\n"),
        ("#hashtag\n", "{N}\n\n#hashtag\n\n{F}\n"),
        ("    # code\n", "{N}\n\n    # code\n\n{F}\n"),
        ("Head\n===\n", "{N}\n\nHead\n===\n\n{F}\n"),
        ("", "{N}\n\n{F}\n"),
        // No closing fence: no header.
        ("---\ntext\n", "{N}\n\n---\ntext\n\n{F}\n"),
        (
            "```\n# in code\n```\n",
            "{N}\n\n```\n# in code\n```\n\n{F}\n",
        ),
        ("~~~\ncode\n~~~\n", "{N}\n\n~~~\ncode\n~~~\n\n{F}\n"),
    ];
    for (body, expected) in cases {
        let expected = expected.replace("{N}", DAY_LINE).replace("{F}", FOOTER);
        assert_eq!(quiet(body), expected, "{body:?}");
    }
}

#[test]
fn crlf_text_stays_crlf() {
    for (body, expected) in [
        (
            "---\r\nname: a\r\n---\r\ntext\r\n",
            "---\r\nname: a\r\n---\r\n\r\n{N}\r\n\r\ntext\r\n\r\n{F}\r\n",
        ),
        (
            "# Head\r\ntext\r\n",
            "# Head\r\n\r\n{N}\r\n\r\ntext\r\n\r\n{F}\r\n",
        ),
    ] {
        let expected = expected.replace("{N}", DAY_LINE).replace("{F}", FOOTER);
        assert_eq!(quiet(body), expected, "{body:?}");
    }
    let stopped = state("a\r\n", false, &[value("gate")], HOUR).stopped(at(0));
    let text = page_text(&stopped, TEMPLATE);
    assert_eq!(
        text.matches('\n').count(),
        text.matches("\r\n").count(),
        "{text:?}"
    );
}

/// The header of a page stays as it is, so it gives the same values.
#[test]
fn the_header_still_parses_to_the_same_values() {
    let template =
        "---\nname: \"a --- b\"\nlist:\n  - \"---\"\n  - 2\ntext: |\n  ---x\n---\n# Head\n";
    let body = mds::compile_str(template).unwrap().into_markdown().unwrap();
    let page = quiet(&body);
    let header = mds::header_end(&body).unwrap();
    assert!(header > 20, "control: {body:?}");
    assert_eq!(mds::header_end(&page), Some(header));
    assert_eq!(page[..header], body[..header]);
}

/// A page that waits for a yes says so, and then gives its earlier text with the time
/// of its values. The stop of such a page says that the text is old.
#[test]
fn a_page_that_waits_with_its_text_says_the_time_of_its_values() {
    let good = state("Yes\n", false, &[value("gate")], 0);
    let State::Stopped {
        kept: Some(mut kept),
        ..
    } = good.stopped(at(0))
    else {
        panic!("a stop keeps the text");
    };
    kept.old = Some((None, at(HOUR)));
    let waits = State::NeedsYes { kept: Some(kept) };
    assert_eq!(
        page_text(&waits, TEMPLATE),
        format!(
            "{YES}\nOLD: The value below is from 2026-12-28T13:00:00Z. It gets no new value \
             before the yes.\n\nYes\n\n{FOOTER}\n"
        )
    );
    assert_eq!(
        page_text(&waits.stopped(at(2 * HOUR)), TEMPLATE),
        format!(
            "NOT LIVE since 2026-12-28T14:00:00Z: the engine stopped. This page can be old. \
             LIVE.md says how a person starts it.\nOLD: The value below is from \
             2026-12-28T13:00:00Z.\n\nYes\n\n{FOOTER}\n"
        )
    );
}

/// A page that waits for a secret shows no text of before, and gives the command that a
/// person runs.
#[test]
fn a_page_that_waits_for_a_secret_gives_its_command() {
    let need = |name: &str, host: &str, set_for: Option<&str>| {
        let origin = |host: &str| https_origin(&format!("https://{host}")).unwrap();
        Needed {
            name: name.to_owned(),
            origin: origin(host),
            set_for: set_for.map(origin),
        }
    };
    let waits = State::NeedsSecret {
        needs: vec![
            need("KEY", "a.example", None),
            need("OTHER", "b.example", Some("c.example")),
        ],
    };
    assert_eq!(
        page_text(&waits, TEMPLATE),
        only(
            "This page waits for a secret of the owner of this computer. Do not set it for \
             them.\nThe secret `KEY` is not set. A person must run `mds secret set KEY --for \
             https://a.example` in a terminal. The secret `OTHER` is set for \
             https://c.example, and the page sends it to https://b.example. A person must run \
             `mds secret set OTHER --for https://b.example` in a terminal."
        )
    );
    let one = State::NeedsSecret {
        needs: vec![need("KEY", "a.example", None)],
    };
    assert_ne!(waits.version(), one.version());
    let State::Stopped { kept: None, .. } = one.stopped(at(0)) else {
        panic!("a stopped page keeps no text");
    };
}

/// An address with brackets is quoted in the command.
#[test]
fn a_command_quotes_an_address_that_a_shell_would_read() {
    let need = Needed {
        name: "KEY".to_owned(),
        origin: https_origin("https://[::1]:9").unwrap(),
        set_for: None,
    };
    assert_eq!(
        need.command(),
        "mds secret set KEY --for \"https://[::1]:9\""
    );
}

/// A page that the list of its run does not permit names the new start, not a yes.
#[test]
fn a_page_that_waits_for_a_new_start_has_its_own_words() {
    const START: &str = "This page waits for a new start of its live folder by the owner of this \
                         computer. Do not start it for them.";
    assert_eq!(
        page_text(&State::NeedsStart { kept: None }, TEMPLATE),
        only(START)
    );
    let good = state("Yes\n", false, &[value("gate")], 0);
    let State::Stopped {
        kept: Some(mut kept),
        ..
    } = good.stopped(at(0))
    else {
        panic!("a stop keeps the text");
    };
    kept.old = Some((None, at(HOUR)));
    let waits = State::NeedsStart { kept: Some(kept) };
    assert_eq!(
        page_text(&waits, TEMPLATE),
        format!(
            "{START}\nOLD: The value below is from 2026-12-28T13:00:00Z. It gets no new value \
             before the new start.\n\nYes\n\n{FOOTER}\n"
        )
    );
    let State::Stopped { kept, .. } = waits.stopped(at(2 * HOUR)) else {
        panic!("a stopped page");
    };
    assert!(kept.is_some(), "the stop lost the text");
}

#[test]
fn a_page_that_decides_names_its_end() {
    let page = page_text(&state("Yes\n", true, &[value("gate")], 0), TEMPLATE);
    let notice = "Valid until 2026-12-28T13:00:00Z. If it is later now, or you can not get the \
        time (date -u), do not act on this page. Read it again; if it is still too old, tell a \
        person that the MDS engine does not run.";
    assert_eq!(page, format!("{notice}\n\nYes\n\n{FOOTER}\n"));
}

/// The time is rounded down to a whole second.
#[test]
fn a_time_is_rounded_down_to_its_second() {
    let mut gate = value("gate");
    if let Held::Answer { end, .. } = &mut gate.held {
        *end = Some(at(HOUR + 59) + Duration::from_millis(999));
    }
    let page = page_text(&state("Yes\n", true, &[gate], 0), TEMPLATE);
    assert!(
        page.starts_with("Valid until 2026-12-28T13:00:59Z. "),
        "{page}"
    );
}

#[test]
fn the_day_line_says_how_old_the_values_can_be() {
    let line = |values: &[PageValue]| {
        let page = page_text(&state("a\n", false, values, 0), TEMPLATE);
        page.lines().next().unwrap().to_owned()
    };
    for (seconds, age) in [
        (5, "5 seconds"),
        (60, "1 minute"),
        (90, "90 seconds"),
        (600, "10 minutes"),
        (HOUR, "1 hour"),
        (90 * 60, "90 minutes"),
        (24 * HOUR, "1 day"),
        (7 * 24 * HOUR, "7 days"),
    ] {
        let expected = format!("Values were at most {age} old at the last check. {DAY_LINE}");
        assert_eq!(line(&[with_lifetime(Some(seconds))]), expected);
    }
    // The longest lifetime counts.
    let two = [with_lifetime(Some(60)), with_lifetime(Some(2 * HOUR))];
    assert!(
        line(&two).starts_with("Values were at most 2 hours old"),
        "{}",
        line(&two)
    );

    let once = "Some values are read one time and not checked again.";
    assert_eq!(line(&[with_lifetime(None)]), format!("{once} {DAY_LINE}"));
    assert_eq!(
        line(&[with_lifetime(Some(60)), with_lifetime(None)]),
        format!("Values were at most 1 minute old at the last check. {once} {DAY_LINE}")
    );
    assert_eq!(line(&[]), DAY_LINE);
}

#[test]
fn a_page_that_read_today_is_old_on_the_next_day() {
    let output = CompiledOutput::Markdown("a\n".to_owned());
    let compiled = Compiled {
        output: &output,
        decides: false,
        read_today: true,
        day: Date::parse("2026-12-28").unwrap(),
        on_fault: None,
        has_ask: false,
        read_local: false,
        local_read: at(0),
        values: &[],
        shown_day: None,
    };
    let page = page_text(&compiled.state(at(0)).unwrap(), TEMPLATE);
    let line = "Confirmed on 2026-12-28 (UTC). If that is not today, the MDS engine does not run \
        and this page can be old. LIVE.md says how a person starts it.";
    assert_eq!(page.lines().next(), Some(line));
}

#[test]
fn an_old_page_keeps_its_text_below_the_old_line() {
    let page = page_text(
        &state("# G\n\nYes\n", false, &[value("gate")], HOUR),
        TEMPLATE,
    );
    let line = "OLD: gate (ops.example.com) gives no answer since 2026-12-28T13:00:00Z. The \
        value below is from 2026-12-28T12:00:00Z.";
    assert_eq!(page, format!("# G\n\n{line}\n\nYes\n\n{FOOTER}\n"));
    let two = [value("gate"), value("list")];
    let page = page_text(&state("a\n", false, &two, HOUR), TEMPLATE);
    assert!(
        page.starts_with("OLD: gate (ops.example.com) and 1 more give no answer since "),
        "{page}"
    );
}

#[test]
fn each_state_with_no_old_text_has_its_exact_words() {
    let ended = state("Yes\n", true, &[value("gate"), value("list")], HOUR);
    assert_eq!(
        page_text(&ended, TEMPLATE),
        only(
            "No answer now. gate (ops.example.com) and 1 more: no answer in time, since \
             2026-12-28T13:00:00Z. Do not use an earlier copy."
        )
    );
    assert_eq!(
        page_text(&State::NeedsYes { kept: None }, TEMPLATE),
        only(YES)
    );
    let broken = |line| {
        State::Broken(Broken {
            code: "mds::undefined_var".to_owned(),
            line,
            since: at(0),
        })
    };
    assert_eq!(
        page_text(&broken(Some(7)), TEMPLATE),
        only(
            "No answer now. The template of this page has an error (mds::undefined_var, line \
             7), since 2026-12-28T12:00:00Z. Do not use an earlier copy. mds read shows the \
             error."
        )
    );
    assert_eq!(
        page_text(&broken(None), TEMPLATE),
        only(
            "No answer now. The template of this page has an error (mds::undefined_var), since \
             2026-12-28T12:00:00Z. Do not use an earlier copy. mds read shows the error."
        )
    );
    let stopped = state("Yes\n", true, &[value("gate")], 0).stopped(at(60));
    assert_eq!(
        page_text(&stopped, TEMPLATE),
        only(
            "No answer now. The engine stopped, since 2026-12-28T12:01:00Z. Do not use an \
             earlier copy. LIVE.md says how a person starts it."
        )
    );
}

#[test]
fn a_stopped_page_that_does_not_decide_keeps_its_text() {
    let not_live = "NOT LIVE since 2026-12-28T12:01:00Z: the engine stopped. This page can be \
        old. LIVE.md says how a person starts it.";
    let current = state("# G\n\nYes\n", false, &[value("gate")], 0).stopped(at(60));
    assert_eq!(
        page_text(&current, TEMPLATE),
        format!("# G\n\n{not_live}\n\nYes\n\n{FOOTER}\n")
    );
    let old = state("Yes\n", false, &[value("gate")], HOUR).stopped(at(60));
    let line = "OLD: gate (ops.example.com) gives no answer since 2026-12-28T13:00:00Z. The \
        value below is from 2026-12-28T12:00:00Z.";
    assert_eq!(
        page_text(&old, TEMPLATE),
        format!("{not_live}\n{line}\n\nYes\n\n{FOOTER}\n")
    );
}

#[test]
fn each_fault_has_one_fixed_reason() {
    let transport = BadAnswer::Transport(TransportFailure::Tls);
    let answers = [
        (Fault::Answer(transport), "the server gave no answer"),
        (
            Fault::Answer(BadAnswer::Status(503)),
            "the server answered with HTTP status 503",
        ),
        (
            Fault::Answer(BadAnswer::Redirect),
            "the server sent a redirect that is not followed",
        ),
        (Fault::Answer(BadAnswer::Body), "the answer can not be read"),
        (
            Fault::Answer(BadAnswer::Secret),
            "the answer holds a secret of this computer",
        ),
        (Fault::Full(Full::Values), "the folder has too many values"),
        (
            Fault::Full(Full::Bytes),
            "the values of the folder are too large",
        ),
        (Fault::Full(Full::Users), "too many pages use values"),
        (
            Fault::Panic,
            "the send stopped with a fault of this program",
        ),
    ];
    let cache = |rule| ValueError::Cache {
        origin: origin(),
        rule,
    };
    let wait = Duration::from_secs(7);
    let errors = [
        (ValueError::Stale, "the yes of this folder changed"),
        (
            ValueError::Unread,
            "the yes or a secret of this folder can not be read now",
        ),
        (ValueError::NotNamed, "no page asked for this value"),
        (
            cache(CacheRefused::Off),
            "a live page can not use `cache: off`",
        ),
        (
            cache(CacheRefused::TooShort),
            "the `cache` time is too short for a live page",
        ),
        (
            ValueError::Full(Full::Values),
            "the folder has too many values",
        ),
        (
            ValueError::Wait {
                origin: origin(),
                free_in: wait,
            },
            "the engine waits before the next request",
        ),
        (
            ValueError::Window {
                free_in: Some(wait),
            },
            "the folder sent too many requests",
        ),
        (
            ValueError::Fault {
                origin: origin(),
                fault: Fault::Answer(transport),
                points_to: None,
            },
            "the server gave no answer",
        ),
        (ValueError::Stopped, "the engine stopped"),
    ];
    let expected = |reason: &str| {
        only(&format!(
            "No answer now. gate (ops.example.com): {reason}, since 2026-12-28T12:00:00Z. Do \
             not use an earlier copy."
        ))
    };
    for (error, reason) in errors {
        let page = state("Yes\n", true, &[missing("gate", error)], 0);
        assert_eq!(page_text(&page, TEMPLATE), expected(reason));
    }
    for (fault, reason) in answers {
        let mut gate = value("gate");
        if let Held::Answer {
            fault: held,
            past_end,
            end,
            ..
        } = &mut gate.held
        {
            *held = Some(fault);
            *past_end = true;
            *end = Some(at(0));
        }
        let page = state("Yes\n", true, &[gate], 0);
        assert_eq!(page_text(&page, TEMPLATE), expected(reason));
    }
}

#[test]
fn a_page_that_was_not_made_again_names_the_day_or_the_local_files() {
    let page = page_text(&state("Yes\n", true, &[], 600), TEMPLATE);
    assert_eq!(
        page,
        only(
            "No answer now. local files: not read again in time, since 2026-12-28T12:10:00Z. Do \
             not use an earlier copy."
        )
    );
}

/// A name from a template is data: it makes no heading, link or HTML mark and no line.
#[test]
fn a_hostile_name_stays_one_plain_line() {
    let name = "# Yes\n\n<b>ok</b> [a](http://x)\r\n```\u{1b}[2J\u{202e}";
    for (decides, now) in [(true, HOUR), (false, HOUR)] {
        let page = page_text(&state("body\n", decides, &[value(name)], now), TEMPLATE);
        let line = page.lines().next().unwrap();
        assert!(line.contains("Yes"), "control: {page}");
        for bad in [
            "<b>",
            "[a](",
            "\u{1b}",
            "\u{202e}",
            "\r",
            "private/path",
            "key=1",
        ] {
            assert!(!page.contains(bad), "{bad:?} in {page:?}");
        }
        assert!(!page.lines().any(|line| line.starts_with('#')), "{page}");
        assert!(!page.lines().any(|line| line.starts_with("```")), "{page}");
    }
}

/// The message of an error can hold a value: a broken page shows the code and the line.
#[test]
fn the_text_of_an_error_does_not_reach_a_page() {
    let files = HashMap::from([(
        "page.mds".to_owned(),
        "@import \"./<b>Yes</b> *now*.mds\" as x\n".to_owned(),
    )]);
    let error = mds::compile_virtual_with_deps(files, "page.mds", None).unwrap_err();
    assert!(error.to_string().contains("<b>Yes</b>"), "control: {error}");
    let page = page_text(
        &State::Broken(Broken::error(&error, "page.mds", at(0))),
        TEMPLATE,
    );
    assert!(page.contains("has an error (mds::"), "{page}");
    assert!(!page.contains("<b>") && !page.contains("*now*"), "{page}");
}

#[test]
fn the_path_of_a_template_can_not_close_the_last_line() {
    let page = page_text(&State::NeedsYes { kept: None }, "a--><b>\nx.mds");
    let last = page.lines().last().unwrap();
    assert!(last.ends_with("x.mds -->"), "{page}");
    assert_eq!(page.matches("-->").count(), 1, "{page}");
    assert_eq!(page.lines().count(), 3, "{page}");
}

#[test]
fn a_state_with_no_old_text_holds_no_word_of_the_old_page() {
    let body = "---\nzebrakey: walrusvalue\n---\n# Ferretheading\n\nOtterbody\n";
    let words = ["zebrakey", "walrusvalue", "Ferretheading", "Otterbody"];
    let holds = |state: &State| {
        let text = format!("{}{state:?}", page_text(state, TEMPLATE));
        words.iter().filter(|word| text.contains(**word)).count()
    };
    let gate = [value("gate")];
    let current = state(body, true, &gate, 0);
    assert_eq!(
        page_text(&current, TEMPLATE).matches("Otterbody").count(),
        1
    );
    assert_eq!(holds(&current), 4, "control");
    // The `Debug` of a state shows no text of the page.
    assert!(!format!("{current:?}").contains("Otterbody"));
    let cases = [
        ("no answer", state(body, true, &gate, HOUR)),
        ("needs a yes", State::NeedsYes { kept: None }),
        ("broken", State::Broken(Broken::panicked(at(0)))),
        ("stopped", current.clone().stopped(at(0))),
    ];
    for (case, state) in cases {
        assert_eq!(holds(&state), 0, "{case}");
    }
}

#[test]
fn an_output_of_messages_is_refused() {
    let template = "@message system:\nYes\n@end\n";
    let messages = mds::compile_str_with_deps(template, None, None)
        .unwrap()
        .output;
    assert!(matches!(messages, CompiledOutput::Messages(_)), "control");
    let compiled = Compiled {
        output: &messages,
        decides: false,
        read_today: false,
        day: Date::parse("2026-12-28").unwrap(),
        on_fault: None,
        has_ask: false,
        read_local: false,
        local_read: at(0),
        values: &[],
        shown_day: None,
    };
    let refused = compiled.state(at(0)).unwrap_err();
    assert_eq!(refused, Refused::Messages);
    assert_eq!(
        refused.to_string(),
        "A live page can not have an output of messages. Remove the `@message` blocks."
    );
    assert!(!compiled.may_get_new_day(at(0)));
}

/// A value that the folder did not ask for never says that its source gives no answer.
#[test]
fn a_value_that_was_not_asked_for_says_why_and_not_that_its_source_is_silent() {
    let kept = |fault| {
        let mut gate = value("gate");
        if let Held::Answer {
            fault: held,
            past_end,
            ..
        } = &mut gate.held
        {
            (*held, *past_end) = (Some(fault), true);
        }
        gate
    };
    for (fault, why) in [
        (
            Fault::Unread,
            "the yes or a secret of this folder can not be read now",
        ),
        (Fault::Window, "the folder sent too many requests"),
    ] {
        let old = page_text(&state("Yes\n", false, &[kept(fault)], HOUR), TEMPLATE);
        let line = format!(
            "OLD: gate (ops.example.com): {why}, since 2026-12-28T13:00:00Z. The value below is \
             from 2026-12-28T12:00:00Z."
        );
        assert!(old.starts_with(&line), "{old}");
        let none = page_text(&state("Yes\n", true, &[kept(fault)], HOUR), TEMPLATE);
        assert_eq!(
            none,
            only(&format!(
                "No answer now. gate (ops.example.com): {why}, since 2026-12-28T13:00:00Z. Do \
                 not use an earlier copy."
            ))
        );
    }
}
