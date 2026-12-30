//! The title of a template and the lines that use each question, from the source alone.

#![cfg(not(target_arch = "wasm32"))]

use mds::{ask_outline, AskOutline};

#[track_caller]
fn outline(source: &str) -> AskOutline {
    ask_outline(source).unwrap()
}

/// The uses of `question`, each as `line:text`, and the number of the others.
fn uses(outline: &AskOutline, question: &str) -> (Vec<String>, usize) {
    outline
        .uses
        .get(question)
        .map_or_else(Default::default, |uses| {
            let lines = uses.lines.iter();
            let lines = lines.map(|(line, text)| format!("{line}:{text}"));
            (lines.collect(), uses.more)
        })
}

const HEAD: &str = "---\nask:\n  team: [a, b]\n  other: text\n---\n";

#[test]
fn a_use_is_a_line_of_the_template_as_the_source_has_it() {
    let got = outline(&format!(
        "{HEAD}# Ticket note\n\n  Review team: {{{{ ask.team }}}}  \nfor {{{{ask.other}}}} and {{{{ask.team}}}}\n"
    ));

    assert_eq!(got.title.as_deref(), Some("Ticket note"));
    assert_eq!(
        uses(&got, "team"),
        (
            vec![
                "8:Review team: {{ ask.team }}".to_owned(),
                "9:for {{ask.other}} and {{ask.team}}".to_owned(),
            ],
            0
        )
    );
    assert_eq!(
        uses(&got, "other"),
        (vec!["9:for {{ask.other}} and {{ask.team}}".to_owned()], 0)
    );
}

#[test]
fn a_condition_gives_its_line_and_the_first_line_of_text_below_it() {
    let got = outline(&format!(
        "{HEAD}@if ask.team == \"a\":\n\n@if ask.other:\nCall the first team.\n@end\n@elseif ask.team == \"b\":\nWrite to them.\n@end\n@for c in ask.other:\n- {{{{c}}}}\n@end\n"
    ));

    assert_eq!(
        uses(&got, "team"),
        (
            vec![
                "6:@if ask.team == \"a\":".to_owned(),
                "9:Call the first team.".to_owned(),
                "11:@elseif ask.team == \"b\":".to_owned(),
                "12:Write to them.".to_owned(),
            ],
            0
        )
    );
    assert_eq!(
        uses(&got, "other").0,
        [
            "8:@if ask.other:",
            "9:Call the first team.",
            "14:@for c in ask.other:",
            "15:- {{c}}",
        ]
    );
}

#[test]
fn a_function_a_definition_and_a_message_role_are_uses() {
    let got = outline(&format!(
        "{HEAD}@define who(x):\n{{{{x}}}} or {{{{ask.team}}}}\n@end\n{{{{who(ask.other)}}}}\n{{{{upper(lower(ask.team))}}}}\n"
    ));

    assert_eq!(
        uses(&got, "team").0,
        ["7:{{x}} or {{ask.team}}", "10:{{upper(lower(ask.team))}}"]
    );
    assert_eq!(uses(&got, "other").0, ["9:{{who(ask.other)}}"]);
}

#[test]
fn a_code_fence_a_comment_and_a_longer_name_are_no_use_and_no_title() {
    let got = outline(&format!(
        "{HEAD}```\n# not a title\n{{{{ask.team}}}}\n```\n@# {{{{ask.team}}}} in a comment\n\\{{{{ask.team}}}} is escaped\n{{{{ask.teams}}}}\nask.team in plain text\n## Real title ##\n"
    ));

    assert_eq!(uses(&got, "team"), (Vec::new(), 0));
    assert_eq!(got.title.as_deref(), Some("Real title"));
}

#[test]
fn a_template_with_no_heading_has_no_title_and_a_heading_keeps_its_source() {
    assert_eq!(outline(&format!("{HEAD}text\n")).title, None);
    assert_eq!(outline(&format!("{HEAD}#tag\n")).title, None);
    let got = outline(&format!(
        "{HEAD}@if ask.team:\n# For {{{{ ask.team }}}}\n@end\n"
    ));
    assert_eq!(got.title.as_deref(), Some("For {{ ask.team }}"));
}

#[test]
fn a_data_entry_gives_only_its_name() {
    let got = outline(
        "---\nask:\n  team: [a, b]\n  other: text\ndata:\n  plain: ./x.json\n  tickets:\n    url: https://host.example/{{ask.team}}/{{ask.team}}\n    headers:\n      authorization: {secret: TOKEN_NAME, prefix: 'Bearer '}\n      x-who: '{{ask.other}}'\n---\n{{tickets.id}}\n",
    );

    assert_eq!(
        uses(&got, "team"),
        (vec!["7:data entry `tickets`".to_owned()], 0)
    );
    assert_eq!(
        uses(&got, "other"),
        (vec!["7:data entry `tickets`".to_owned()], 0)
    );
    let all = format!("{got:?}");
    for part in ["host.example", "TOKEN_NAME", "Bearer", "x-who"] {
        assert!(!all.contains(part), "{part}: {all}");
    }
}

#[test]
fn each_question_has_at_most_5_uses_of_at_most_200_characters() {
    let long = format!("{}{{{{ask.other}}}}", "é".repeat(300));
    let got = outline(&format!("{HEAD}{}{long}\n", "{{ask.team}}\n".repeat(8)));

    let (lines, more) = uses(&got, "team");
    assert_eq!(lines.len(), 5);
    assert_eq!(lines[4], "10:{{ask.team}}");
    assert_eq!(more, 3);
    let (lines, _) = uses(&got, "other");
    assert_eq!(lines, [format!("14:{}...", "é".repeat(200))]);
    let title = outline(&format!("{HEAD}# {}\n", "t".repeat(300))).title;
    assert_eq!(title, Some(format!("{}...", "t".repeat(200))));
}

#[test]
fn line_numbers_hold_with_windows_line_ends_and_in_a_child_template() {
    let got = outline("---\r\nask:\r\n  team: [a, b]\r\n---\r\n# T\r\n{{ask.team}}\r\n");
    assert_eq!(got.title.as_deref(), Some("T"));
    assert_eq!(uses(&got, "team").0, ["6:{{ask.team}}"]);

    let got = outline(
        "---\nask:\n  team: [a, b]\n---\n@extends \"./base.mds\"\n\n@block body:\n{{ask.team}}\n@end\n",
    );
    assert_eq!(uses(&got, "team").0, ["8:{{ask.team}}"]);
}

#[test]
fn a_source_with_a_fault_is_an_error() {
    assert!(ask_outline("@if x:\n").is_err());
}
