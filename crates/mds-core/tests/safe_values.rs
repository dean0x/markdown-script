use std::collections::HashMap;

use mds::{
    AllowItem, CompileOptions, CompileResult, FetchContext, FetchState, NetworkPolicy, Response,
    RunKey, Step, Value, VirtualFs,
};
use serde_json::json;

const HEAD: &str = "---\ndata: {x: ./value.json}\n---\n";
const RAW: &str = "\n# New\nline";
const SAFE: &str = "\\# New line";

fn compile(body: &str, value: serde_json::Value) -> CompileResult {
    let fs = VirtualFs::new(HashMap::from([
        ("main.mds".into(), format!("{HEAD}{body}")),
        ("value.json".into(), value.to_string()),
    ]));
    mds::compile_virtual_fs(fs, "main.mds", None, CompileOptions::default()).unwrap()
}

fn check(body: &str, value: serde_json::Value, expected: &str) {
    assert_eq!(
        compile(body, value).into_markdown().unwrap(),
        format!("{expected}\n"),
        "{body}"
    );
}

#[test]
fn markdown_marks_at_the_start_and_in_the_middle() {
    for (raw, safe) in [
        (" \t\n# New\r\nline", SAFE),
        ("###### Head", r"\###### Head"),
        ("- Item", r"\- Item"),
        ("+ Item", r"\+ Item"),
        ("* Item", r"\* Item"),
        ("123456789. Item", r"123456789\. Item"),
        ("1) Item", r"1\) Item"),
        (". Item", r"\. Item"),
        (") Item", r"\) Item"),
        ("---", r"\---"),
        ("* * *", r"\* * *"),
        ("_ _ _", r"\_ _ _"),
        ("===", r"\==="),
        (":-:", r"\:-:"),
        (">Quote", r"\>Quote"),
        ("~~~lang", r"\~~~lang"),
        ("~~", r"\~~"),
    ] {
        check("{{x}}", json!(raw), safe);
        let middle = if safe == SAFE { "# New line" } else { raw };
        check(
            "Start {{x}} end",
            json!(raw),
            &format!("Start {middle} end"),
        );
    }
    for (raw, safe, middle) in [
        ("a\r\nb\nc", "a b c", "a b c"),
        ("[ref]: place", r"\[ref]: place", r"\[ref]: place"),
        ("```lang", r"\`\`\`lang", r"\`\`\`lang"),
        ("[open", r"\[open", r"\[open"),
        (
            "[link](place) [x][ref",
            r"[link]\(place) [x]\[ref",
            r"[link]\(place) [x]\[ref",
        ),
        ("close]", "close]", "close]"),
        (
            "a|b `x` <tag> <1@example.org> x < y <",
            "a|b `x` &lt;tag> &lt;1@example.org> x < y &lt;",
            "a|b `x` &lt;tag> &lt;1@example.org> x < y &lt;",
        ),
        (r"a\<tag> z\", r"a\\&lt;tag> z\\", r"a\\&lt;tag> z\"),
    ] {
        check("{{x}}", json!(raw), safe);
        check(
            "Start {{x}} end",
            json!(raw),
            &format!("Start {middle} end"),
        );
    }
}

fn compile_error(body: &str, value: serde_json::Value) -> mds::SerializedError {
    let fs = VirtualFs::new(HashMap::from([
        ("main.mds".into(), format!("{HEAD}{body}")),
        ("value.json".into(), value.to_string()),
    ]));
    mds::compile_virtual_fs(fs, "main.mds", None, CompileOptions::default())
        .unwrap_err()
        .serialize()
}

#[test]
fn quote_preserves_lines_and_uses_the_data_rules_on_each_line() {
    check(
        "{{quote(x)}}",
        json!("---\n\n# LF\n<img src=q>"),
        "> \\---\n> \n> \\# LF\n> &lt;img src=q>",
    );
    let source = "---\nlocal: |-\n  # Local\n  **keep**\n---\n{{quote(local)}}";
    let fs = VirtualFs::new(HashMap::from([("main.mds".into(), source.into())]));
    let result = mds::compile_virtual_fs(fs, "main.mds", None, CompileOptions::default()).unwrap();
    assert_eq!(
        result.into_markdown().unwrap(),
        source.replace("{{quote(local)}}", "> # Local\n> **keep**\n")
    );

    let raw = "# LF\n# CR\r# CRLF\r\n# VT\u{b}# FF\u{c}# NEL\u{85}# LS\u{2028}# PS\u{2029}end";
    let fs = VirtualFs::new(HashMap::from([(
        "main.mds".into(),
        "{{quote(host)}}".into(),
    )]));
    let vars = HashMap::from([("host".into(), Value::from(raw))]);
    let result =
        mds::compile_virtual_fs(fs, "main.mds", Some(vars), CompileOptions::default()).unwrap();
    assert_eq!(
        result.into_markdown().unwrap(),
        "> # LF\n> # CR\n> # CRLF\n> # VT\n> # FF\n> # NEL\n> # LS\n> # PS\n> end\n"
    );
    check("{{trim(quote(x))}}", json!("one\n# Two"), r"\> one > # Two");
    check("{{trim(quote(\"# Local\"))}}", json!(null), r"\> # Local");
    check("{{quote(x)}}", json!("left | right"), "> left | right");
    check(
        "{{quote(x)}}",
        json!("a | b\n---|---"),
        "> a | b\n> \\---|---",
    );
}

#[test]
fn boundary_regression_quote_keeps_data_from_opening_a_link_definition() {
    let data = json!({"ref": "[a]", "url": "https://evil.example"});
    check(
        "{{quote(x.ref)}}\n{{x.url}}",
        data.clone(),
        "> [a]\nhttps://evil.example",
    );
    check("{{quote(x.ref)}}", data.clone(), "> [a]");
    check(
        "{{quote(x.ref)}}: {{x.url}}",
        data.clone(),
        r"> [a\]: https://evil.example",
    );
    check(
        "@define q(p):\n{{quote(p)}}\n@end\n{{q(x.ref)}}: {{x.url}}",
        data,
        r"> [a\]: https://evil.example",
    );
    check(
        "@define q(p):\n{{quote(p)}}\n@end\n{{q(x)}}(path)",
        json!("[a]  "),
        r"> [a\](path)",
    );
    check("{{quote(x)}}`end", json!("`a`"), r"> \`a\``end");
}

#[test]
fn boundary_regression_a_normal_list_keeps_its_pipe() {
    check(
        "- {{x.title}}\n- {{x.wiki}}",
        json!({"title": "[Bug] Login `x` fails | a < 5", "wiki": "[a]"}),
        "- [Bug] Login `x` fails | a < 5\n- [a]",
    );
    check("{{x}}\n---|---", json!("a | b"), "a \\| b\n---|---");
}

#[test]
fn boundary_regression_data_cannot_open_a_wiki_link() {
    check("{{x}}", json!("[[name]]"), r"\[[name]]");
    check("{{x}}", json!("[name]"), "[name]");
}

#[test]
fn code_uses_the_longest_tick_run_and_keeps_the_payload_verbatim() {
    for raw in ["```\ntext", "`````\ntext", "~~~\ntext", "ends with ````"] {
        let width = raw.split(|ch| ch != '`').map(str::len).max().unwrap_or(0) + 1;
        let fence = "`".repeat(width.max(3));
        check(
            "Before\n{{code(x, \"c++\")}}\nAfter",
            json!(raw),
            &format!("Before\n\n{fence}c++\n{raw}\n{fence}\nAfter"),
        );
    }
    check(
        "{{code(date(\"2026-12-28\"))}}",
        json!(null),
        "```\n2026-12-28\n```",
    );
    assert!(compile_error("{{code(x, x)}}", json!("x y"))
        .message
        .contains("lang"));
}

#[test]
fn code_checks_where_a_block_is_printed_but_not_where_it_is_held() {
    for body in [
        "- {{code(x)}}",
        "> {{code(x)}}",
        "{{code(x)}} tail",
        "{{code(x)}}{{x}}",
        "@for item in x:\n- {{code(item)}}\n@end",
        "@if x:\n> {{code(x)}}\n@end",
        "@message user:\n- {{code(x)}}\n@end",
        "@define f(p):\n{{code(p)}}\n@end\n> {{f(x)}}",
        "@define inner(p):\n{{code(p)}}\n@end\n@define outer(p):\n{{inner(p)}}\n@end\n- {{outer(x)}}",
    ] {
        let error = compile_error(body, json!(["text"]));
        assert!(error.message.contains("alone on its line"), "{body}: {error:?}");
    }
    check("@if code(x):\n{{length(code(x))}}\n@end", json!("q"), "9");
    check(
        "@define f(p):\n{{code(p)}}\n@end\nStart\n{{f(x)}}\nEnd",
        json!("q"),
        "Start\n\n```\nq\n```\nEnd",
    );
    check(
        "@define code(p):\n{{p}}\n@end\n- {{code(x)}}",
        json!("value"),
        "- value",
    );
    check(
        "@define quote(p):\n{{p}}\n@end\n{{quote(x)}}",
        json!(RAW),
        SAFE,
    );
}

#[test]
fn code_checks_included_pages_and_counts_its_extra_line_in_source_maps() {
    let run = |part: &str| {
        let fs = VirtualFs::new(HashMap::from([
            (
                "main.mds".into(),
                "@import \"./part.mds\" as part\n@include part\nLast\n".into(),
            ),
            ("part.mds".into(), format!("{HEAD}{part}")),
            ("value.json".into(), json!("<div>").to_string()),
        ]));
        mds::compile_virtual_fs(
            fs,
            "main.mds",
            None,
            CompileOptions::default().with_source_map(true),
        )
    };
    let error = run("- {{code(x)}}").unwrap_err().serialize();
    assert!(error.message.contains("alone on its line"));
    assert_eq!(error.file.as_deref(), Some("part.mds"));
    let result = run("<div>\n{{code(x)}}\nAfter\n").unwrap();
    let mappings = &result.source_map.as_ref().unwrap().mappings;
    assert!(
        mappings
            .split(';')
            .nth(6)
            .is_some_and(|row| !row.is_empty()),
        "{mappings}"
    );
    assert_eq!(
        result.into_markdown().unwrap(),
        "<div>\n\n```\n<div>\n```\nAfter\nLast\n"
    );
    assert_eq!(
        run("{{code(x)}}").unwrap().into_markdown().unwrap(),
        "```\n<div>\n```\nLast\n"
    );
    let error = run("<pre>\n\n{{code(x)}}\n</pre>\n")
        .unwrap_err()
        .serialize();
    assert!(error.message.contains("outside of raw HTML"));
}

#[test]
fn code_allows_an_html_mark_in_running_text() {
    check(
        "Never add `<script>` tags.\n{{code(x)}}",
        json!("text"),
        "Never add `<script>` tags.\n\n```\ntext\n```",
    );
}

#[test]
fn code_allows_raw_html_marks_inside_a_define_fence() {
    check(
        "@define show(p):\n{{code(p)}}\n@end\n{{show(x)}}\n{{code(42)}}",
        json!("<pre>"),
        "```\n<pre>\n```\n\n```\n42\n```",
    );
}

#[test]
fn code_allows_raw_html_marks_inside_an_include_fence() {
    let fs = VirtualFs::new(HashMap::from([
        (
            "main.mds".into(),
            "@import \"./part.mds\" as part\n@include part\n{{code(42)}}".into(),
        ),
        ("part.mds".into(), "{{code('<pre>')}}".into()),
    ]));
    let result = mds::compile_virtual_fs(fs, "main.mds", None, CompileOptions::default()).unwrap();
    assert_eq!(
        result.into_markdown().unwrap(),
        "```\n<pre>\n```\n\n```\n42\n```\n"
    );
}

#[test]
fn code_allows_raw_html_marks_inside_template_fences() {
    for fence in ["```", "~~~~"] {
        let template = format!("{fence}html\n<script>\n{fence}\n{{{{code(x)}}}}");
        let expected = format!("{fence}html\n<script>\n{fence}\n\n```\ntext\n```");
        check(&template, json!("text"), &expected);
    }
}

#[test]
fn code_refuses_raw_html_at_a_line_start_across_a_blank_line() {
    for mark in ["<pre>", "<!--", "<script>", "<PRE>", "<SCRIPT>"] {
        for indent in ["", " ", "  ", "   "] {
            let body = format!("{indent}{mark}\n\n{{{{code(x)}}}}");
            let error = compile_error(&body, json!("text"));
            assert!(error.message.contains("outside of raw HTML"), "{body}");
        }
    }
}

#[test]
fn a_fence_line_inside_an_html_block_does_not_hide_a_raw_open_mark() {
    let source = "{{prefix}}\n{{code('text')}}";
    for prefix in ["<div>\n```\n\n<pre>", "   ```\n<pre>"] {
        let vars = HashMap::from([("prefix".into(), Value::String(prefix.into()))]);
        let error = mds::compile_str_with(source, None, Some(vars)).unwrap_err();
        assert!(
            error.to_string().contains("outside of raw HTML"),
            "{prefix}"
        );
    }
}

#[test]
fn code_refuses_a_raw_block_opened_by_an_include_or_a_define() {
    let fs = VirtualFs::new(HashMap::from([
        (
            "main.mds".into(),
            "@import \"./part.mds\" as part\n@include part\n\n{{code(42)}}".into(),
        ),
        ("part.mds".into(), "<pre>\n".into()),
    ]));
    let error =
        mds::compile_virtual_fs(fs, "main.mds", None, CompileOptions::default()).unwrap_err();
    assert!(error.to_string().contains("outside of raw HTML"));

    let error = compile_error(
        "@define section():\n<!--\n@end\n{{section()}}\n\n{{code(x)}}",
        json!("text"),
    );
    assert!(error.message.contains("outside of raw HTML"));
}

#[test]
fn code_allows_an_html_block_that_closes_before_it() {
    for html in ["  <PRE>text</PRE> <script>", "<pre>\n\nText\n</pre>"] {
        check(
            &format!("{html}\n{{{{code(x)}}}}"),
            json!("text"),
            &format!("{html}\n\n```\ntext\n```"),
        );
    }
}

#[test]
fn a_closed_comment_before_a_template_fence_does_not_hide_the_fence() {
    let block = "<!-- prettier-ignore -->\n```html\n<pre>\n\ntext\n```";
    check(
        &format!("{block}\n{{{{code(x)}}}}"),
        json!("text"),
        &format!("{block}\n\n```\ntext\n```"),
    );
}

#[test]
fn code_keeps_an_empty_line_after_markdown_drops_cr_bytes() {
    for suffix in ["\r", "\r\r", "\r\n\r"] {
        let vars = HashMap::from([("prefix".into(), Value::String(format!("Text{suffix}")))]);
        let result = mds::compile_str_with("{{prefix}}{{code('text')}}", None, Some(vars)).unwrap();
        assert_eq!(
            result.into_markdown().unwrap(),
            "Text\n\n```\ntext\n```\n",
            "{suffix:?}"
        );
    }
}

#[test]
fn code_prints_sorted_nested_json_for_an_object_and_a_list() {
    let data = json!({"z": [1.0, true, null, {"fence":"````"}], "a": {"value": 42}});
    let object = "`````json\n{\n  \"a\": {\n    \"value\": 42\n  },\n  \"z\": [\n    1,\n    true,\n    null,\n    {\n      \"fence\": \"````\"\n    }\n  ]\n}\n`````";
    let array = "`````text\n[\n  1,\n  true,\n  null,\n  {\n    \"fence\": \"````\"\n  }\n]\n`````";
    for _ in 0..2 {
        check(
            "{{code(x, \"json\")}}\n{{code(x.z, \"text\")}}",
            data.clone(),
            &format!("{object}\n\n{array}"),
        );
    }
    assert!(compile_error("{{x}}", data)
        .message
        .contains("code(x, \"json\")"));
}

#[test]
fn normal_values_keep_their_exact_text() {
    for raw in [
        "Fix crash when a < 5 and b > 3",
        "[Bug] Login fails on Safari 17.2",
        "Support `--json` in `mds build`",
        "feat(core): add dates | part 2",
        "v0.13.1",
        "22.11.0",
        "-5 °C",
        "$1,299.00 (was $1,499.00)",
        "2026-12-28T02:36:00Z",
        "#611: release notes",
        r"C:\Users\me\notes.md",
        "/usr/local/bin/mds",
        "*.md and _templates/",
        "https://example.org/a?b=1&c=[2]#top",
        "me@example.org",
        "if (x <= 10 && y >= 2) return arr[0];",
        "x <- y -> z",
        "50% done, ~3 days left",
        "It's \"fine\": see [1] and [2]",
        "Fix the build [urgent]",
    ] {
        check("- {{x}}\n", json!(raw), &format!("- {raw}"));
    }
    for (raw, safe, reason) in [
        ("List<String>", "List&lt;String>", "tag"),
        ("Ann <ann@example.org>", "Ann &lt;ann@example.org>", "link"),
        ("1. First step", r"1\. First step", "list"),
        ("# of users", r"\# of users", "heading"),
        ("-", r"\-", "list"),
    ] {
        check("- {{x}}\n", json!(raw), &format!("- {safe}"));
        if matches!(reason, "list" | "heading") {
            check("Note: {{x}}\n", json!(raw), &format!("Note: {raw}"));
        }
    }
}

#[test]
fn marks_change_only_where_they_can_join_the_template() {
    for (template, raw, expected) in [
        ("Load: {{x}}", "> 100", "Load: > 100"),
        ("{{x}} end", "[1]", "[1] end"),
        ("{{x}}(path)", "[1]", r"[1\](path)"),
        ("{{x}}[ref]", "[1]", r"[1\][ref]"),
        ("{{x}}: body", "[1]", r"[1\]: body"),
        ("- {{x}}", "[x] done", r"- \[x] done"),
        ("{{x}}", "[label][ref]", r"[label\]\[ref]"),
        ("{{x}}", "[label](path)", r"[label]\(path)"),
        ("{{x}} end", "[open", r"\[open end"),
        ("{{x}} end", "`a`", "`a` end"),
        ("{{x}}`end", "`a`", r"\`a\``end"),
        ("{{x}} end", r"dir\", r"dir\ end"),
        ("{{x}}.", r"dir\", r"dir\\."),
        ("{{x}}", r"dir\", r"dir\\"),
        (
            "a | b\n{{x}}",
            "---|---",
            r"a | b
\---|---",
        ),
        (
            "{{x}}\n---|---",
            "a | b",
            r"a \| b
---|---",
        ),
    ] {
        check(template, json!(raw), expected);
    }
    check("| {{x}} |", json!("a | b"), r"| a \| b |");
    check(
        "{{x}}{{f()}} | tail\n@define f():\n word\n@end",
        json!("a | b"),
        r"a \| bword | tail",
    );
    check(
        "@define f(p):\n{{p}}\n@end\n{{f(x)}}(path)",
        json!("[1]"),
        r"[1\](path)",
    );
    check(
        "@define f(p):\nLoad: {{p}}\n@end\n{{f(x)}}",
        json!("> 100"),
        "Load: > 100",
    );
}

#[test]
fn data_stays_text_inside_template_html_blocks() {
    for (template, expected) in [
        ("<div>\n{{x}}\n</div>", "<div>\n&lt;img src=q>\n</div>"),
        (
            "<summary>{{x}}</summary>",
            "<summary>&lt;img src=q></summary>",
        ),
        (
            "<details>\n`{{x}}`\n</details>",
            "<details>\n`&lt;img src=q>`\n</details>",
        ),
        (
            "@define prefix():\n\\\n@end\n{{prefix()}}{{x}}",
            r"\\&lt;img src=q>",
        ),
    ] {
        check(template, json!("<img src=q>"), expected);
    }
    check(
        "@define prefix():\n\\\n@end\n{{prefix()}}{{x}}",
        json!(r"\<img src=q>"),
        r"\\\\&lt;img src=q>",
    );
    check("{{x}}", json!("x < y"), "x < y");
}

#[test]
fn adjacent_values_and_template_backslashes_do_not_join_marks() {
    check(
        "{{x.n}}{{x.mark}}",
        json!({"n":"1","mark":". First"}),
        r"1\. First",
    );
    check(
        "{{x.a}}{{x.b}}{{x.c}}",
        json!({"a":"[link]","b":"(place)","c":"\\"}),
        r"[link\](place)\\",
    );
    check(
        "@define prefix():\n\\\n@end\n{{prefix()}}{{x}}",
        json!("# New"),
        r"\# New",
    );
    check(
        "@define prefix():\n\\\n@end\n@define f(p):\n{{p}}\n@end\n{{prefix()}}{{f(x)}}",
        json!("# New"),
        r"\\\# New",
    );
    check("{{x}}(place)", json!("[label]"), r"[label\](place)");
}

#[test]
fn only_proven_template_code_spans_use_code_text() {
    let raw = json!("\n a`bc <tag>");
    check("`{{x}}`", raw.clone(), "`a'bc <tag>`");
    let escaped = r"a\`bc &lt;tag>";
    check(
        "`closed` {{x}}",
        raw.clone(),
        &format!("`closed` {escaped}"),
    );
    check("``{{x}}``", raw.clone(), &format!("``{escaped}``"));
    check(
        "{{x}} `{{x}}`",
        raw.clone(),
        &format!("{escaped} `{escaped}`"),
    );
    check(
        "`previous`\n\n`{{x}}`",
        raw.clone(),
        "`previous`\n\n`a'bc <tag>`",
    );
    check(
        "@define f(p):\n{{p}}\n@end\n`{{f(x)}}`",
        raw,
        &format!("`{escaped}`"),
    );
}

#[test]
fn held_defines_keep_author_markdown_and_mark_only_data_arguments() {
    let defs = "@define list():\n- one\n- two\n@end\n@define note():\n{{x}}\n@end\n@define box(a, b):\n## Box\n{{a}}\n{{b}}\n@end\n";
    check(
        &format!("{defs}{{{{box(list(), note())}}}}\n"),
        json!(RAW),
        "## Box\n- one\n- two\n\\# New line",
    );
    check(
        &format!("{defs}{{{{trim(list())}}}}\n"),
        json!(RAW),
        "- one\n- two",
    );
}

#[test]
fn captures_and_parameters_keep_data_separate_from_other_arguments() {
    let sample = "---\ndata: {x: ./value.json}\nlocal: |\n  # Local\n  line\n---\n@import { echo } from \"./part.mds\"\n@define outer(a, b = \"# Default\"):\n{{echo(a, b)}}\n@end\n@define capture():\n{{x}}\n@end\n{{outer(x)}}\n{{outer(local)}}\n{{capture()}}\n{{local}}";
    let fs = VirtualFs::new(HashMap::from([
        ("main.mds".into(), sample.into()),
        (
            "part.mds".into(),
            "@define echo(p, q):\n{{p}} / {{q}}\n@end\n@export echo\n".into(),
        ),
        ("value.json".into(), json!(RAW).to_string()),
    ]));
    let output = mds::compile_virtual_fs(fs, "main.mds", None, CompileOptions::default())
        .unwrap()
        .into_markdown()
        .unwrap();
    assert!(
        output.ends_with(&format!(
            "{SAFE} / # Default\n# Local\nline\n / # Default\n{SAFE}\n# Local\nline\n"
        )),
        "{output:?}"
    );
    check(
        "@define f(p):\n{{p}}\n@end\n{{f(x)}} / {{upper(f(x))}}",
        json!(RAW),
        r"\# New line / # NEW LINE",
    );
}

#[test]
fn nested_url_data_keeps_its_shape_until_render() {
    let source = "---\ndata: {reply: https://a.example/data}\n---\n# Open requests\n\n@for item in reply.result.items:\n@if item.open:\n- {{item.title}}\n@end\n@end\n";
    let files = HashMap::from([("main.mds".into(), source.into())]);
    let body = json!({"result": {"items": [
        {"open": true, "title": "Fix crash when a < 5"},
        {"open": false, "title": "Already done"},
        {"open": true, "title": "Review notes\n# Extra <img src=q>"}
    ]}});
    assert_eq!(
        remote(&files, body).into_markdown().unwrap(),
        "# Open requests\n\n- Fix crash when a < 5\n- Review notes # Extra &lt;img src=q>\n"
    );
}

fn remote(files: &HashMap<String, String>, body: serde_json::Value) -> CompileResult {
    let ctx = FetchContext::new(
        NetworkPolicy::new(vec![AllowItem::parse("a.example").unwrap()]).unwrap(),
        RunKey::from_bytes([7; 32]),
    );
    let run = |state: &FetchState| {
        mds::compile_step_virtual_fs(
            VirtualFs::new(files.clone()),
            "main.mds",
            None,
            CompileOptions::default(),
            &ctx,
            state,
        )
        .unwrap()
    };
    let Step::Need(requests) = run(&FetchState::new()) else {
        panic!("expected request")
    };
    let state = FetchState::new()
        .with_response(
            requests[0].id(),
            Response::http(200, vec![], body.to_string().into_bytes()),
        )
        .unwrap();
    let Step::Done(result) = run(&state) else {
        panic!("expected output")
    };
    *result
}

#[test]
fn only_project_page_bodies_have_the_markdown_exception() {
    let raw = "# New\nline";
    let collection = "{pages: ./pages}";
    let rows = [
        ("project collection", collection, "rules", raw),
        ("data file", "./value.json", "rules", SAFE),
        ("runtime replacement", collection, "rules", SAFE),
        ("URL", "https://a.example/data", "rules", SAFE),
        (
            "URL envelope",
            "{url: https://a.example/data, envelope: true}",
            "rules.body",
            SAFE,
        ),
    ];
    for (case, decl, list, expected) in rows {
        let body = format!("---\ndata: {{rules: {decl}}}\n---\n@for rule in {list}:\n{{{{rule.body}}}} / {{{{trim(rule.body)}}}}\n@end\n");
        let values = json!([{"body":raw}]);
        let files = HashMap::from([
            ("main.mds".into(), body),
            ("value.json".into(), values.to_string()),
            (
                "pages/rule.md".into(),
                format!("---\ntype: Rule\ntitle: |\n  # New\n  line\n---\n{raw}"),
            ),
        ]);
        let result = if case.starts_with("URL") {
            remote(&files, values)
        } else {
            let vars = (case == "runtime replacement").then(|| {
                HashMap::from([(
                    "rules".into(),
                    Value::Array(vec![Value::Object(HashMap::from([(
                        "body".into(),
                        Value::from(raw),
                    )]))]),
                )])
            });
            mds::compile_virtual_fs(
                VirtualFs::new(files),
                "main.mds",
                vars,
                CompileOptions::default(),
            )
            .unwrap()
        };
        assert_eq!(
            result.into_markdown().unwrap(),
            format!("{expected} / {}\n", expected.trim_start_matches('\\')),
            "{case}"
        );
    }
}

#[test]
fn every_builtin_uses_raw_inputs_and_only_escapes_output_at_render() {
    let rows = [
        ("quote", "quote(x.text)", "> \n> \\# New\n> line"),
        ("code", "code(x.text)", "```\n\n# New\nline\n```"),
        ("parse_json", "parse_json(x.json_text)", SAFE),
        ("upper", "upper(x.text)", "\\# NEW LINE"),
        ("lower", "lower(x.text)", "\\# new line"),
        ("trim", "trim(x.text)", SAFE),
        (
            "replace",
            r#"replace(x.text, "New", "Old")"#,
            "\\# Old line",
        ),
        ("split", r#"split(x.text, "|")"#, SAFE),
        ("starts_with", "starts_with(x.text, x.start)", "true"),
        ("ends_with", "ends_with(x.text, x.end)", "true"),
        ("slice", "slice(x.text, 0, 6)", "\\# New"),
        ("contains", "contains(x.text, x.part)", "true"),
        ("join", "join(x.pair, x.separator)", "\\# New line other"),
        ("length", "length(x.text)", "11"),
        ("first", "first(x.pair)", SAFE),
        ("last", "last(x.list)", SAFE),
        ("reverse", "reverse(x.pair)", "other,  # New line"),
        ("sort", "sort(x.list)", "\\# New line, other"),
        ("unique", "unique(x.duplicates)", SAFE),
        ("string", "string(x.text)", SAFE),
        ("number", "number(x.num_text)", "-5"),
        ("date", "date(x.day)", "2026-12-28"),
        (
            "days_between",
            r#"days_between(date(x.day), date("2026-12-29"))"#,
            "1",
        ),
    ];
    let registry = include_str!("../src/builtins.rs")
        .split_once("static BUILTINS:")
        .unwrap()
        .1
        .split_once("\n];")
        .unwrap()
        .0;
    let registered: std::collections::BTreeSet<_> = registry
        .lines()
        .filter_map(|line| line.trim().strip_prefix("name: \"")?.strip_suffix("\","))
        .collect();
    assert_eq!(registered, rows.iter().map(|(name, _, _)| *name).collect());
    let value = json!({"text":RAW,"start":"\n#","end":"\nline","part":"New\nline","separator":"\n","list":["other",RAW],"pair":[RAW,"other"],"duplicates":[RAW,RAW],"num_text":"-5","day":"2026-12-28","json_text":json!(RAW).to_string()});
    for (_, expr, expected) in rows {
        check(&format!("{{{{{expr}}}}}"), value.clone(), expected);
    }
}

#[test]
fn key_loops_expressions_and_scalar_values_preserve_their_types() {
    check(
        "@for k, v in x:\n{{k}} = {{v}}\n@end",
        json!({RAW: RAW}),
        &format!("{SAFE} = # New line"),
    );
    check("{{x.n - 6}} / {{x.b}} / {{x.z}} / {{f(\"# literal\", -2, true, null)}}\n@define f(a, b, c, d):\n{{a}} {{b}} {{c}} {{d}}\n@end", json!({"n":1,"b":true,"z":null}), "-5 / true /  / # literal -2 true");
}

#[test]
fn an_imported_prompt_matches_the_included_markdown() {
    let render = |body: &str| {
        mds::compile_virtual_fs(
            VirtualFs::new(HashMap::from([
                ("main.mds".into(), body.into()),
                ("part.mds".into(), format!("{HEAD}# Status\n\n{{{{x}}}}\n")),
                ("value.json".into(), json!(RAW).to_string()),
            ])),
            "main.mds",
            None,
            CompileOptions::default(),
        )
        .unwrap_or_else(|error| panic!("{body}: {error}"))
        .into_markdown()
        .unwrap()
    };
    let included = render("@import \"./part.mds\" as part\n@include part\n");
    assert_eq!(included, "# Status\n\n\\# New line\n");
    assert_eq!(
        render("@import { prompt } from \"./part.mds\"\n{{prompt}}\n"),
        included,
    );
    assert_eq!(
        render("@import { prompt } from \"./part.mds\"\n{{upper(prompt)}}\n"),
        "\\# STATUS  \\# NEW LINE\n",
    );
}

#[test]
fn an_imported_code_prompt_has_the_same_placement_rule_as_an_include() {
    let run = |main: &str| {
        mds::compile_virtual_fs(
            VirtualFs::new(HashMap::from([
                ("main.mds".into(), main.into()),
                ("part.mds".into(), "{{code('text')}}".into()),
                (
                    "relay.mds".into(),
                    "@import { prompt } from \"./part.mds\"\n@export prompt\n{{prompt}}".into(),
                ),
            ])),
            "main.mds",
            None,
            CompileOptions::default(),
        )
        .map(|result| result.into_markdown().unwrap())
    };
    for path in ["part.mds", "relay.mds"] {
        let named = format!("@import {{ prompt }} from \"./{path}\"\n");
        let alias = format!("@import \"./{path}\" as part\n");
        let included = run(&format!("{alias}Before\n@include part\nAfter\n")).unwrap();
        assert_eq!(included, "Before\n\n```\ntext\n```\nAfter\n");
        assert_eq!(
            run(&format!("{named}Before\n{{{{prompt}}}}\nAfter\n")).unwrap(),
            included
        );
        for body in [
            "Text: {{prompt}} end",
            "{{prompt}} tail",
            "<pre>\n\n{{prompt}}",
        ] {
            let error = run(&format!("{named}{body}")).unwrap_err().to_string();
            assert!(
                error.contains(if body.starts_with('<') {
                    "outside of raw HTML"
                } else {
                    "alone on its line"
                }),
                "{body}: {error}"
            );
        }
        assert!(run(&format!("{alias}<pre>\n\n@include part\n"))
            .unwrap_err()
            .to_string()
            .contains("outside of raw HTML"));
        assert_eq!(
            run(&format!("{named}Text: {{{{upper(prompt)}}}} end")).unwrap(),
            "Text: \\`\\`\\` TEXT \\`\\`\\` end\n",
        );
    }
}

#[test]
fn a_module_alias_does_not_expose_prompt_as_a_field() {
    let result = mds::compile_virtual_fs(
        VirtualFs::new(HashMap::from([
            (
                "main.mds".into(),
                "@import \"./part.mds\" as p\n{{p.prompt}}\n".into(),
            ),
            ("part.mds".into(), "# Status\n".into()),
        ])),
        "main.mds",
        None,
        CompileOptions::default(),
    );
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("undefined variable 'p'"));
}

#[test]
fn a_held_include_marks_the_define_result_only_if_the_module_uses_data() {
    let main = "@import \"./part.mds\" as part\n@define get():\n@include part\n@end\n@define show(value):\n{{value}}\n@end\n{{show(get())}}";
    for (part, expected) in [
        ("# Title\n\nNote\n".to_owned(), "# Title\n\nNote\n"),
        (format!("{HEAD}# Title\n\n{{{{x}}}}\n"), "\\# Title  Note\n"),
    ] {
        let fs = VirtualFs::new(HashMap::from([
            ("main.mds".into(), main.into()),
            ("part.mds".into(), part),
            ("value.json".into(), json!("Note").to_string()),
        ]));
        let result =
            mds::compile_virtual_fs(fs, "main.mds", None, CompileOptions::default()).unwrap();
        assert_eq!(result.into_markdown().unwrap(), expected);
    }
}

#[test]
fn a_header_is_data_but_a_direct_import_body_stays_markdown() {
    let source = "@import \"./note.md\" as note\n{{note.meta.title}}\n{{note.body}} / {{trim(note.body)}}\n{{upper(note.body)}}\n";
    let fs = VirtualFs::new(HashMap::from([
        ("main.mds".into(), source.into()),
        (
            "note.md".into(),
            "---\ntype: Rule\ntitle: |\n  # New\n  line\n---\n# New\nline".into(),
        ),
    ]));
    let result = mds::compile_virtual_fs(fs, "main.mds", None, CompileOptions::default()).unwrap();
    assert_eq!(
        result.into_markdown().unwrap(),
        "\\# New line \n# New\nline / # New\nline\n\\# NEW LINE\n"
    );
}

#[test]
fn ordinary_runtime_values_are_unchanged_beside_data() {
    let source = format!("{HEAD}{{{{x}}}} / {{{{host}}}}\n");
    let files = HashMap::from([
        ("main.mds".into(), source),
        ("value.json".into(), json!(RAW).to_string()),
    ]);
    let vars = HashMap::from([("host".into(), Value::from(RAW))]);
    let output = mds::compile_virtual_fs(
        VirtualFs::new(files),
        "main.mds",
        Some(vars),
        CompileOptions::default(),
    )
    .unwrap();
    assert_eq!(output.into_markdown().unwrap(), format!("{SAFE} / {RAW}\n"));
}

#[test]
fn many_values_and_one_long_value_have_the_expected_length() {
    let body = format!("{}{{{{x.long}}}}", "{{x.mark}}".repeat(4096));
    let width = 200_000;
    let output = compile(&body, json!({"mark":"|", "long":"|".repeat(width)}))
        .into_markdown()
        .unwrap();
    assert_eq!(output.len(), (4096 + width) * 2 + 1);
    assert_eq!(output.bytes().filter(|&b| b == b'\\').count(), 4096 + width);
}

#[test]
fn messages_and_qualified_calls_use_the_same_render_point() {
    let source = format!(
        "{HEAD}@import \"./part.mds\" as part\n@message user:\n{{{{part.echo(x)}}}} !\n@end\n"
    );
    let fs = VirtualFs::new(HashMap::from([
        ("main.mds".into(), source),
        ("part.mds".into(), "@define echo(a):\n{{a}}\n@end\n".into()),
        ("value.json".into(), json!(RAW).to_string()),
    ]));
    let result = mds::compile_virtual_fs(fs, "main.mds", None, CompileOptions::default()).unwrap();
    let messages = result.into_messages().unwrap();
    assert_eq!(messages[0].role, "user");
    assert_eq!(messages[0].content, format!("{SAFE} !"));
}

#[test]
fn source_map_counts_escaped_bytes_before_the_next_text() {
    let source = format!("{HEAD}{{{{x}}}} | tail\n");
    let fs = VirtualFs::new(HashMap::from([
        ("main.mds".into(), source),
        ("value.json".into(), json!("|").to_string()),
    ]));
    let result = mds::compile_virtual_fs(
        fs,
        "main.mds",
        None,
        CompileOptions::default().with_source_map(true),
    )
    .unwrap();
    let map = result.source_map.as_ref().unwrap();
    assert!(
        map.mappings.split(';').any(|line| line
            .split(',')
            .nth(1)
            .is_some_and(|segment| segment.starts_with('E'))),
        "{}",
        map.mappings
    );
    assert_eq!(result.into_markdown().unwrap(), "\\| | tail\n");
}

#[test]
fn a_define_can_prove_a_code_span_when_the_caller_starts_a_paragraph() {
    check(
        "@define f(p):\n`{{p}}`\n@end\n{{f(x)}}",
        json!("a`bc"),
        "`a'bc`",
    );
}

#[test]
fn every_expression_form_has_an_output_row() {
    let rows = [
        ("Var", "@for v in x.list:\n{{v}}\n@end", SAFE),
        ("MemberAccess", "{{x.text}}", SAFE),
        ("Call", "{{trim(x.text)}}", SAFE),
        (
            "QualifiedCall",
            "@import \"./part.mds\" as part\n{{part.echo(x.text)}}",
            SAFE,
        ),
        ("Calc", "{{x.n - 6}} / {{x.text}}", "-5 / # New line"),
        (
            "StringLiteral",
            "@if x.word == \"yes\":\n{{x.text}}\n@end",
            SAFE,
        ),
        ("NumberLiteral", "@if x.n == 1:\n{{x.text}}\n@end", SAFE),
        ("BooleanLiteral", "@if x.b == true:\n{{x.text}}\n@end", SAFE),
        ("NullLiteral", "@if x.z == null:\n{{x.text}}\n@end", SAFE),
    ];
    let variants = include_str!("../src/ast.rs")
        .split_once("pub enum Expr {\n")
        .unwrap()
        .1
        .split_once("\n}")
        .unwrap()
        .0
        .lines()
        .filter_map(|line| {
            let name = line
                .strip_prefix("    ")?
                .split(|ch: char| !ch.is_ascii_alphanumeric())
                .next()?;
            name.starts_with(|ch: char| ch.is_ascii_uppercase())
                .then_some(name)
        })
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(variants, rows.iter().map(|(name, _, _)| *name).collect());
    let value = json!({"text": RAW, "list": [RAW], "word": "yes", "n": 1, "b": true, "z": null})
        .to_string();
    for (name, body, expected) in rows {
        let fs = VirtualFs::new(HashMap::from([
            ("main.mds".into(), format!("{HEAD}{body}")),
            ("part.mds".into(), "@define echo(a):\n{{a}}\n@end\n".into()),
            ("value.json".into(), value.clone()),
        ]));
        let result =
            mds::compile_virtual_fs(fs, "main.mds", None, CompileOptions::default()).unwrap();
        assert_eq!(
            result.into_markdown().unwrap(),
            format!("{expected}\n"),
            "{name}"
        );
    }
}

#[test]
fn a_pipe_cannot_leave_a_template_code_span_in_a_table() {
    let template = "| a | `{{x}}` |";
    check(
        template,
        json!("a | <em>outside</em> | b"),
        r"| a | `a \| &lt;em>outside&lt;/em> \| b` |",
    );
    check(
        template,
        json!("a <em>inside</em>"),
        "| a | `a <em>inside</em>` |",
    );
}

#[test]
fn data_cannot_complete_a_link_or_definition_from_template_brackets() {
    for (raw, escaped) in [("(place)", r"\(place)"), (": place", r"\: place")] {
        check("[note]{{x}}", json!(raw), &format!("[note]{escaped}"));
        check("{{x}}", json!(raw), raw);
        check(r"[note\]{{x}}", json!(raw), &format!(r"[note\]{raw}"));
        check(r"[note\\]{{x}}", json!(raw), &format!(r"[note\\]{escaped}"));
    }
}

#[test]
fn a_define_keeps_the_end_of_data_safe_after_it_trims_spaces() {
    let body = "@define label(p):\n{{p}}\n@end\n{{label(x)}}(path)";
    for value in ["[a] ", "[a]\n", "[a]\t"] {
        check(body, json!(value), r"[a\](path)");
    }
    check(body, json!("a\\ "), r"a\\(path)");
    check(body, json!("a `word` "), r"a \`word\`(path)");
    check(&body.replace("(path)", "note>"), json!("< "), "&lt;note>");
    check("{{x}} text", json!("[a] "), "[a]  text");
}

#[test]
fn a_define_with_no_caller_boundary_proof_cannot_complete_a_link() {
    let defines = "@define inner(p, blank):\n{{blank}}{{p}}\n@end\n@define outer(p, blank):\n{{inner(p, blank)}}\n@end\n";
    for call in ["inner", "outer"] {
        for (raw, escaped) in [("(place)", r"\(place)"), (": place", r"\: place")] {
            let value = json!({"text": raw, "blank": " \n "});
            let body = format!("{defines}[note]{{{{{call}(x.text, x.blank)}}}}");
            check(&body, value.clone(), &format!("[note]{escaped}"));
            let body = format!("{defines}{{{{{call}(x.text, x.blank)}}}}");
            check(&body, value, raw);
        }
    }
    check(
        "@define f(p):\n{{trim(\" \")}} {{p}}\n@end\n[note]{{f(x)}}",
        json!("(place)"),
        r"[note]\(place)",
    );
}

#[test]
fn code_span_proof_requires_balanced_earlier_lines() {
    let data = json!("<em>data</em>");
    check(
        "a `b\nc ` d `{{x}}`",
        data.clone(),
        "a `b\nc ` d `&lt;em>data&lt;/em>`",
    );
    check(
        "a `b\n# c ` d `{{x}}`",
        data.clone(),
        "a `b\n# c ` d `&lt;em>data&lt;/em>`",
    );
    check("a `b`\nc d `{{x}}`", data, "a `b`\nc d `<em>data</em>`");
}

#[test]
fn composed_blocks_are_data_without_external_values() {
    for (source, expected) in [
        ("{{trim(quote(\"Text\"))}}", "\\> Text\n"),
        (
            "@define f(p):\n{{p}}\n@end\n{{f(quote(\"Text\"))}}",
            "\\> Text\n",
        ),
        (
            "@define f():\n{{quote(\"Text\")}}\n@end\n{{upper(f())}}",
            "\\> TEXT\n",
        ),
        (
            "@for word in split(quote(\"Text\"), \" \"):\n{{word}}\n@end",
            "\\>\nText\n",
        ),
    ] {
        assert_eq!(
            mds::compile_str(source).unwrap().into_markdown().unwrap(),
            expected
        );
    }
}

#[test]
fn template_tools_accept_the_new_builtins() {
    let good = "{{quote(\"Text\")}}\n\n{{code(parse_json(\"42\"))}}\n";
    mds::check_str(good).unwrap();
    assert!(mds::lint_str(good)
        .unwrap()
        .diagnostics
        .iter()
        .all(|d| d.rule != "undefined-fn"));
    assert_eq!(mds::format_str(&good.replace('\n', "\r\n")).unwrap(), good);

    let bad = "- {{code(\"Text\")}}\n";
    let errors = [
        mds::check_str(bad).unwrap_err(),
        mds::lint_str(bad).unwrap_err(),
    ];
    for error in errors {
        assert!(error.serialize().message.contains("alone on its line"));
    }
}

#[test]
fn parse_json_returns_data_with_its_shape_intact() {
    let raw = json!({"items": [{"show": false,"name": "omit"}, {"show": true,"name":"<img src=q>\n# Title"}]}).to_string();
    check("@define show(p):\n@for item in p.items:\n@if item.show:\n{{item.name}}\n@end\n@end\n@end\n{{show(parse_json(x))}}", json!(raw), "&lt;img src=q> # Title");
    check(
        "@for item in parse_json(\"[1,2]\"):\n{{item}}\n@end",
        json!(null),
        "1\n2",
    );
    check(
        "@define parse_json(p):\n{{p}}\n@end\n{{parse_json(x)}}",
        json!("not JSON"),
        "not JSON",
    );
}

#[test]
fn quote_recommends_json_code_for_an_object() {
    let object = json!({"name": "Core"});
    let error = compile_error("{{quote(x)}}", object.clone());
    assert_eq!(error.code, "mds::builtin");
    assert!(error.message.contains(r#"code(value, "json")"#));
    let output = compile(r#"{{code(x, "json")}}"#, object)
        .into_markdown()
        .unwrap();
    assert!(output.starts_with("```json\n"));
    assert!(output.contains(r#""name": "Core""#));
}

#[test]
fn parse_json_accepts_inputs_at_its_limits() {
    let depth = format!("{}0{}", "[".repeat(64), "]".repeat(64));
    check("{{length(parse_json(x))}}", json!(depth), "1");

    // The outer array is also one node.
    let nodes = format!("[{}0]", "0,".repeat(199_998));
    check("{{length(parse_json(x))}}", json!(nodes), "199999");

    let fs = VirtualFs::new(HashMap::from([(
        "main.mds".into(),
        "{{parse_json(host)}}".into(),
    )]));
    let text = " ".repeat(10 * 1024 * 1024 - 1) + "0";
    let vars = HashMap::from([("host".into(), Value::from(text))]);
    let output = mds::compile_virtual_fs(fs, "main.mds", Some(vars), CompileOptions::default())
        .unwrap()
        .into_markdown()
        .unwrap();
    assert_eq!(output.trim(), "0");
}

#[test]
fn parse_json_range_error_does_not_name_the_input_key() {
    let error = compile_error(
        "{{length(parse_json(x))}}",
        json!(r#"{"input-key-marker": [9007199254740993]}"#),
    );
    assert_eq!(error.code, "mds::data");
    assert!(error.message.contains("parse_json()") && error.message.contains("allowed range"));
    assert!(!error.message.contains("input-key-marker"), "{error:?}");
}

#[test]
fn parse_json_refuses_bad_data_without_printing_its_value() {
    for (raw, hint) in [
        ("not-json marker".to_owned(), "invalid JSON"),
        (r#"{"item":"marker","item":1}"#.to_owned(), "duplicate"),
        (format!("{}0{}", "[".repeat(65), "]".repeat(65)), "depth"),
        (
            r#"{"items":["marker\u0000"]}"#.to_owned(),
            "forbidden character",
        ),
        ("9007199254740993".to_owned(), "allowed range"),
        (format!("[{}0]", "0,".repeat(199_999)), "node count"),
    ] {
        let error = compile_error("{{length(parse_json(x))}}", json!(raw));
        let code = if hint == "node count" {
            "mds::resource_limit"
        } else {
            "mds::data"
        };
        assert_eq!(error.code, code);
        assert!(error.message.contains(hint), "{hint}: {error:?}");
        assert!(error.message.contains("parse_json()"));
        assert!(!error.message.contains("marker"));
    }
    let fs = VirtualFs::new(HashMap::from([(
        "main.mds".into(),
        "{{parse_json(host)}}".into(),
    )]));
    let vars = HashMap::from([("host".into(), Value::from(" ".repeat(10 * 1024 * 1024 + 1)))]);
    let error = mds::compile_virtual_fs(fs, "main.mds", Some(vars), CompileOptions::default())
        .unwrap_err()
        .serialize();
    assert_eq!(error.code, "mds::resource_limit");
}

#[test]
fn answers_keep_data_provenance_when_printed_or_passed() {
    let opts = || {
        CompileOptions::default().with_answers(HashMap::from([("note".into(), "# Heading".into())]))
    };
    let source = "---\nask: {note: text}\n---\n@define show(note):\n{{note}}\n@end\n{{ask.note}}\n{{show(ask.note)}}\n@for key, value in ask:\n{{value}}\n@end\n{{quote(ask.note)}}\n{{code(ask.note)}}\n";
    let output = mds::compile_str_with_deps_opts(source, None, None, opts())
        .unwrap()
        .into_markdown()
        .unwrap();
    assert_eq!(
        output.trim(),
        "\\# Heading\n\\# Heading\n\\# Heading\n> \\# Heading\n\n```\n# Heading\n```"
    );
    let source = "---\nask: {note: text}\n---\n@message {{ask.note}}:\nBody\n@end\n";
    let error = mds::compile_str_with_deps_opts(source, None, None, opts()).unwrap_err();
    assert_eq!(error.serialize().code, "mds::data");
}

#[test]
fn shared_safe_value_vectors_match_the_core() {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("fixtures/safe-value-vectors.json")).unwrap();
    assert!(rows.len() >= 20);
    for row in rows {
        let name = row["name"].as_str().unwrap();
        let mut opts = CompileOptions::default();
        if let Some(ask) = row.get("ask") {
            opts = opts.with_answers(serde_json::from_value(ask.clone()).unwrap());
        }
        let opts = match row["today"].as_str() {
            Some(day) => opts.with_today(day),
            None => Ok(opts),
        };
        let source = row["source"].as_str().unwrap();
        let result = opts.and_then(|opts| {
            if let Some(modules) = row.get("modules") {
                let mut files: HashMap<String, String> =
                    serde_json::from_value(modules.clone()).unwrap();
                files.insert("main.mds".into(), source.into());
                mds::compile_virtual_fs(VirtualFs::new(files), "main.mds", None, opts)
            } else {
                mds::compile_str_with_deps_opts(source, None, None, opts)
            }
        });
        if let Some(code) = row["code"].as_str() {
            let error = result.unwrap_err().serialize();
            assert_eq!(error.code, code, "{name}");
            if let Some(message) = row["message"].as_str() {
                assert_eq!(error.message, message, "{name}");
            }
        } else {
            let result = result.unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(result.into_markdown().unwrap(), row["output"], "{name}");
        }
    }
}

#[test]
fn safe_line_uses_bounded_context() {
    for (fill, angle) in [(1023, "<tag>"), (1024, "&lt;tag>")] {
        let prefix = "a".repeat(fill);
        check(
            &format!("{prefix}`{{{{x}}}}`"),
            json!("<tag>"),
            &format!("{prefix}`{angle}`"),
        );
    }
    for (width, pipe) in [(1024, "|"), (1025, "\\|")] {
        let text = "a".repeat(width);
        check(
            &format!("{text}{{{{x}}}}"),
            json!("|"),
            &format!("{text}{pipe}"),
        );
        check(
            &format!("{{{{x}}}}{text}"),
            json!("|"),
            &format!("{pipe}{text}"),
        );
    }
    for (calls, pipe) in [(31, "|"), (32, "\\|")] {
        let rest = r#"{{trim("a")}}"#.repeat(calls);
        check(
            &format!("{{{{x}}}}{rest} tail"),
            json!("|"),
            &format!("{pipe}{} tail", "a".repeat(calls)),
        );
    }
}

#[test]
fn normal_values_keep_their_text_across_fragment_boundaries() {
    for raw in [
        "Done!",
        r#"{"a": 1}"#,
        "Use {name} here",
        ":rocket: Launch",
        "[Bug] Login fails",
        "Version 1",
    ] {
        check("- {{x}}\n", json!(raw), &format!("- {raw}"));
        check("@define f(p):\n{{p}}\n@end\n{{f(x)}}", json!(raw), raw);
        for (main, part, expected) in [
            (
                "@import \"./part.mds\" as part\n@include part",
                format!("{HEAD}{{{{x}}}}"),
                format!("{raw}\n"),
            ),
            (
                "@import \"./part.mds\" as part\n@include part\n- {{x}}",
                "Intro.\n\n".into(),
                format!("Intro.\n\n- {raw}\n"),
            ),
        ] {
            let files = HashMap::from([
                ("main.mds".into(), format!("{HEAD}{main}")),
                ("part.mds".into(), part),
                ("value.json".into(), json!(raw).to_string()),
            ]);
            let result = mds::compile_virtual_fs(
                VirtualFs::new(files),
                "main.mds",
                None,
                CompileOptions::default(),
            )
            .unwrap();
            assert_eq!(result.into_markdown().unwrap(), expected, "{main}: {raw:?}");
        }
    }
}

#[test]
fn json_stays_literal_in_a_message() {
    let value = r#"{"a": 1}"#;
    let messages = compile("@message user:\n{{x}}\n@end", json!(value))
        .into_messages()
        .unwrap();
    assert_eq!(messages[0].content, value);
}

#[test]
fn json_stays_literal_in_a_branch_or_loop() {
    let value = r#"{"a": 1}"#;
    for body in [
        "@if x:\n{{x}}\n@end",
        "@for value in split(x, \"!\"):\n{{x}}\n@end",
    ] {
        check(body, json!(value), value);
    }
}

#[test]
fn repeated_data_keeps_literal_braces_in_markdown() {
    let value = r#"{"a": 1}"#;
    for (body, line) in [
        ("{{item.json}}\n", value.to_owned()),
        ("| {{item.json}} | B |\n", format!("| {value} | B |")),
    ] {
        check(
            &format!("@for item in x:\n{body}@end"),
            json!([{"json":value}, {"json":value}]),
            &format!("{line}\n{line}"),
        );
    }
    check(
        "@for pass in split(\"a,b\", \",\"):\n{{x}}\n@end",
        json!(value),
        &format!("{value}\n{value}"),
    );
}

#[test]
fn a_repeated_list_item_keeps_literal_braces() {
    let value = r#"{"a": 1}"#;
    for (body, line) in [
        ("- {{x}}", format!("- {value}")),
        ("- {{x}}\n  Note", format!("- {value}\n  Note")),
        ("- Note\n\n1. {{x}}", format!("- Note\n\n1. {value}")),
    ] {
        check(
            &format!("@for pass in split(\"a,b\", \",\"):\n{body}\n@end"),
            json!(value),
            &format!("{line}\n{line}"),
        );
    }
}

#[test]
fn a_data_line_after_a_fragment_keeps_json_literal() {
    let value = r#"{"a": 1}"#;
    for body in [
        "{{x}}\n{{x}}",
        "@if x:\n{{x}}\n@end\n{{x}}",
        "@block body:\n{{x}}\n@end\n{{x}}",
        "@define f(p):\n{{p}}\n@end\n{{f(x)}}\n{{x}}",
    ] {
        check(body, json!(value), &format!("{value}\n{value}"));
    }
    let files = HashMap::from([
        (
            "main.mds".into(),
            format!("{HEAD}@import \"./part.mds\" as part\n@include part\n{{{{x}}}}"),
        ),
        ("part.mds".into(), format!("{HEAD}{{{{x}}}}\n")),
        ("value.json".into(), json!(value).to_string()),
    ]);
    let result = mds::compile_virtual_fs(
        VirtualFs::new(files),
        "main.mds",
        None,
        CompileOptions::default(),
    )
    .unwrap();
    assert_eq!(
        result.into_markdown().unwrap(),
        format!("{value}\n{value}\n")
    );
}

#[test]
fn repeated_data_keeps_literal_braces_in_a_define() {
    let value = r#"{"a": 1}"#;
    check(
        "@define f(items):\n@for item in items:\n{{item}}\n@end\n@end\n{{f(x)}}",
        json!([value, value]),
        &format!("{value}\n{value}"),
    );
}

#[test]
fn repeated_data_keeps_literal_braces_in_a_message() {
    let value = r#"{"a": 1}"#;
    let messages = compile(
        "@message user:\n@for item in x:\n{{item}}\n@end\n@end",
        json!([value, value]),
    )
    .into_messages()
    .unwrap();
    assert_eq!(messages[0].content, format!("{value}\n{value}"));
}

#[test]
fn three_data_fields_print_on_three_json_lines() {
    check(
        "{\"a\": \"{{x.a}}\",\n \"b\": \"{{x.b}}\",\n \"c\": \"{{x.c}}\"}",
        json!({"a":"one","b":"two","c":"three"}),
        "{\"a\": \"one\",\n \"b\": \"two\",\n \"c\": \"three\"}",
    );
}

#[test]
fn a_blank_or_plain_line_after_an_include_keeps_json_literal() {
    let value = r#"{"a": 1}"#;
    for (part_end, tail) in [("\n", "\n==="), ("\n", "Next line."), ("\n\n", "===")] {
        let files = HashMap::from([
            (
                "main.mds".into(),
                format!("@import \"./part.mds\" as part\n@include part\n{tail}"),
            ),
            ("part.mds".into(), format!("{HEAD}{{{{x}}}}{part_end}")),
            ("value.json".into(), json!(value).to_string()),
        ]);
        let result = mds::compile_virtual_fs(
            VirtualFs::new(files),
            "main.mds",
            None,
            CompileOptions::default(),
        )
        .unwrap();
        assert_eq!(
            result.into_markdown().unwrap(),
            format!("{value}{part_end}{tail}\n")
        );
    }
}

#[test]
fn json_stays_literal_before_a_known_plain_extends_region() {
    let fs = VirtualFs::new(HashMap::from([
        (
            "child.mds".into(),
            format!("{HEAD}@extends \"./base.mds\"\n"),
        ),
        (
            "base.mds".into(),
            "@block body:\n{{x}}\n@end\nNext line.\n".into(),
        ),
        ("value.json".into(), json!(r#"{"a": 1}"#).to_string()),
    ]));
    let result = mds::compile_virtual_fs(fs, "child.mds", None, CompileOptions::default()).unwrap();
    assert_eq!(result.into_markdown().unwrap(), "{\"a\": 1}\nNext line.\n");
}

#[test]
fn braces_stay_literal_unless_the_template_proves_a_heading_tail() {
    for (body, expected) in [
        ("    # Text {{x}}", "    # Text {#id}"),
        ("# Text {{x}} tail", "# Text {#id} tail"),
        ("- # Text {{x}}", "- # Text &#123;#id&#125;"),
        ("Text {{x}}\n===", "Text &#123;#id&#125;\n==="),
    ] {
        check(body, json!("{#id}"), expected);
    }
}

/// A Rust host writes a value into a text of its own: the place in the line is not known,
/// so the value gets the safe form.
#[test]
fn a_host_gets_the_safe_line_of_a_value() {
    for (raw, safe) in [
        (" \t\n# New\r\nline", SAFE),
        ("- Item", r"\- Item"),
        ("a\n\n<b>b</b>", "a  &lt;b>b&lt;/b>"),
        ("[x](http://y)", r"[x]\(http://y)"),
        ("a | b", r"a \| b"),
        ("gate", "gate"),
    ] {
        assert_eq!(mds::safe_line(raw).unwrap(), safe, "{raw:?}");
    }
}
