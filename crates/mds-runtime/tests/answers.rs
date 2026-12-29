//! A page for each answer: the names, the list page, and how the answer pages live.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mds_runtime::answers::{
    answer_page, answer_text, command, line, link, list_text, no_page, parts_of, summary, BadName,
    NoPage, MAX_SUMMARY,
};
use mds_runtime::snapshot::Shown;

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
        command("ops/deploy", &questions),
        "mds read ops/deploy.md --ask service=VALUE --ask env=VALUE"
    );
    assert_eq!(
        command("a $(x)'s", &questions[..1]),
        "mds read 'a $(x)'\\''s.md' --ask service=VALUE"
    );
}

#[test]
fn an_answer_that_is_not_there_says_why() {
    let now = UNIX_EPOCH + Duration::from_secs(1_798_459_200);
    let (yet, end) = answer_text(None::<&Shown>, false, now);
    assert_eq!((yet.as_str(), end), ("No answer yet.", None::<SystemTime>));
    let (failed, _) = answer_text(None, true, now);
    assert!(failed.contains("mds status"), "{failed}");
}
