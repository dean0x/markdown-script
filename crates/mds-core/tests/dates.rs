use std::collections::HashMap;

use mds::{
    check_str, compile_str, compile_str_with_deps_opts, compile_virtual,
    compile_virtual_with_deps_opts, format_str, lint_str, CompileOptions, Date, SerializedError,
    Value,
};

fn render(source: &str) -> String {
    compile_str(source).unwrap().into_markdown().unwrap()
}

fn error(source: &str) -> SerializedError {
    compile_str(source).unwrap_err().serialize()
}

#[test]
fn dates_print_the_utc_day_and_discard_time() {
    let source = r#"{{ date("0001-01-01") }}; {{ date("2026-04-30T23:59:59.123456Z") }}; {{ date("9999-12-31") }}"#;
    assert_eq!(render(source).trim(), "0001-01-01; 2026-04-30; 9999-12-31");
}

#[test]
fn lowercase_t_and_z_allow_a_leap_second_at_month_end() {
    assert_eq!(
        render(r#"{{date("2024-02-29t23:59:60z")}}"#).trim(),
        "2024-02-29"
    );
    let err = error(r#"{{date("2024-02-28t23:59:60z")}}"#);
    assert_eq!(err.code, "mds::builtin");
    assert!(err.message.contains("YYYY-MM-DD"));
}

#[test]
fn rejects_invalid_dates_and_timestamps() {
    for text in [
        "0000-01-01",
        "10000-01-01",
        "2026-13-01",
        "2026-02-30",
        "1900-02-29",
        "2026-04-00",
        "2026-4-30",
        "2026-04-30 more",
        "2026-04-30Z",
        "2026-04-30T24:00:00Z",
        "2026-04-30T01:60:00Z",
        "2026-04-30T01:00:61Z",
        "2026-04-30T01:00:00.Z",
        "2026-04-30T01:00:00.3xZ",
        "2026-04-30T01:00:00Zextra",
        "2026-04-30T01:00:00",
    ] {
        let error = error(&format!(r#"{{{{ date("{text}") }}}}"#));
        assert!(error.message.contains("YYYY-MM-DD"), "{text}: {error:?}");
    }
    for offset in ["+00:00", "-04:00", "+05:30"] {
        let error = error(&format!(
            r#"{{{{ date("2026-04-30T01:00:00.12{offset}") }}}}"#
        ));
        assert!(error.message.contains("only Z"), "{offset}: {error:?}");
    }
    assert!(error("{{ date(1) }}").message.contains("string"));
}

#[test]
fn counts_signed_days_across_leap_days_months_and_years() {
    for (a, b, expected) in [
        ("2026-04-30", "2026-05-01", "1"),
        ("2024-02-28", "2024-03-01", "2"),
        ("2000-03-01", "2000-02-28", "-2"),
        ("1900-02-28", "1900-03-01", "1"),
        ("2025-12-31", "2026-01-01", "1"),
        ("0001-01-01", "9999-12-31", "3652058"),
        ("2026-05-01", "2026-05-01T23:59:59Z", "0"),
    ] {
        let source = format!(r#"{{{{ days_between(date("{a}"), date("{b}")) }}}}"#);
        assert_eq!(render(&source).trim(), expected, "{a} to {b}");
    }
    for args in [
        r#""2026-04-30", date("2026-05-01")"#,
        r#"date("2026-04-30"), "2026-05-01""#,
    ] {
        let error = error(&format!("{{{{ days_between({args}) }}}}"));
        assert!(
            error.message.contains("date") && error.message.contains("date(...)"),
            "{error:?}"
        );
    }
}

#[test]
fn compares_two_dates_without_string_or_number_coercion() {
    for (op, right, expected) in [
        ("<", "2026-05-01", "yes"),
        ("<", "2026-04-30", "no"),
        ("<=", "2026-04-30", "yes"),
        ("<=", "2026-04-29", "no"),
        (">", "2026-04-29", "yes"),
        (">", "2026-04-30", "no"),
        (">=", "2026-04-30", "yes"),
        (">=", "2026-05-01", "no"),
        ("==", "2026-04-30T23:00:00Z", "yes"),
        ("!=", "2026-05-01", "yes"),
    ] {
        let source =
            format!("@if date(\"2026-04-30\") {op} date(\"{right}\"):\nyes\n@else:\nno\n@end");
        assert_eq!(render(&source).trim(), expected, "{op} {right}");
    }
    for other in [r#""2026-04-30""#, "0"] {
        for op in ["<", "<=", ">", ">=", "==", "!="] {
            let error = error(&format!(
                "@if date(\"2026-04-30\") {op} {other}:\nyes\n@end"
            ));
            assert_eq!(error.code, "mds::type_mismatch", "{error:?}");
            if !matches!(op, "==" | "!=") {
                assert!(
                    error.message.contains("two numbers or two dates"),
                    "{error:?}"
                );
            }
        }
    }
    for op in ["+", "-", "*", "/"] {
        let error = error(&format!("{{{{ date(\"2026-04-30\") {op} 1 }}}}"));
        assert_eq!(error.code, "mds::type_mismatch");
        assert!(error.message.contains("date"));
    }
}

#[test]
fn date_values_work_with_truthiness_and_scalar_builtins() {
    let source = "@if date(\"2026-04-30\"):\n{{ string(date(\"2026-04-30\")) }}\n@end\n";
    assert_eq!(render(source).trim(), "2026-04-30");
    for call in [
        "length(date(\"2026-04-30\"))",
        "contains(date(\"2026-04-30\"), \"04\")",
    ] {
        assert!(error(&format!("{{{{ {call} }}}}")).message.contains("date"));
    }
}

#[test]
fn only_a_read_requires_the_host_day() {
    let missing = error("{{ today }}");
    let text = format!("{} {}", missing.message, missing.help.unwrap_or_default());
    assert!(
        text.contains("option") && text.contains("--today YYYY-MM-DD"),
        "{text}"
    );
    assert_eq!(render("@if 1 < 0:\n{{ today }}\n@end\nOK").trim(), "OK");
    assert_eq!(render("plain").trim(), "plain");
}

#[test]
fn tooling_accepts_the_pending_day_without_a_lint_diagnostic() {
    let source = "@define show():\n{{ today }}\n@end\n{{ show() }}\n";
    check_str(source).unwrap();
    assert!(format_str(source).unwrap().contains("{{ today }}"));
    let lint = lint_str(source).unwrap();
    assert!(lint.diagnostics.is_empty(), "{:?}", lint.diagnostics);
    assert!(check_str("{{ tomorrow }}").is_err());
}

#[test]
fn author_definitions_win_over_date_builtins() {
    let source = "@define date():\nfirst\n@end\n@define days_between():\nsecond\n@end\n{{ date() }}\n{{ days_between() }}";
    assert_eq!(render(source).trim(), "first\nsecond");
}

#[test]
fn date_calls_keep_data_provenance() {
    for call in [
        r#"string(date(day))"#,
        r#"string(days_between(date("2026-04-29"), date(day)))"#,
    ] {
        let source = format!("@message {{{{{call}}}}}:\nBody\n@end\n");
        let control = format!("---\nday: '2026-04-30'\n---\n{source}");
        assert_eq!(
            compile_str(&control).unwrap().into_messages().unwrap()[0].role,
            if call.starts_with("string(date(") {
                "2026-04-30"
            } else {
                "1"
            }
        );
        let files = HashMap::from([
            (
                "main.mds".into(),
                format!("---\ndata: {{day: ./day.yml}}\n---\n{source}"),
            ),
            ("day.yml".into(), "'2026-04-30'".into()),
        ]);
        let error = compile_virtual(files, "main.mds", None)
            .unwrap_err()
            .serialize();
        assert!(
            error
                .message
                .contains("role must not depend on a data entry"),
            "{error:?}"
        );
    }
}

fn host_day() -> CompileOptions {
    CompileOptions::default().with_today("2026-04-30").unwrap()
}

#[test]
fn host_day_is_checked_before_compile() {
    for text in ["2026-02-29", "2026-04-30T00:00:00Z", " 2026-04-30"] {
        let error = CompileOptions::default()
            .with_today(text)
            .unwrap_err()
            .serialize();
        assert_eq!(error.code, "mds::invalid_options");
        assert!(error.message.contains("YYYY-MM-DD"));
    }
}

#[test]
fn supplied_day_reaches_the_entry_defines_and_includes() {
    let files = HashMap::from([
        (
            "main.mds".into(),
            "@import \"./lib.mds\" as lib\n{{ today }}\n{{ lib.show() }}\n@include lib\n".into(),
        ),
        (
            "lib.mds".into(),
            "@define show():\ndefine: {{ string(today) }}\n@end\ninclude: {{ today }}\n".into(),
        ),
    ]);
    for _ in 0..2 {
        let output = compile_virtual_with_deps_opts(files.clone(), "main.mds", None, host_day())
            .unwrap()
            .into_markdown()
            .unwrap();
        assert_eq!(
            output.trim(),
            "2026-04-30\ndefine: 2026-04-30\ninclude: 2026-04-30"
        );
    }
    assert!(compile_virtual(files, "main.mds", None).is_err());
}

#[test]
fn author_variables_keep_precedence_over_the_host_day() {
    let source = "---\ntoday: frontmatter\nitems: [loop]\n---\n@define show(today):\n{{ today }}\n@end\n{{ today }}\n@for today in items:\n{{ today }}\n@end\n{{ show(\"param\") }}\n";
    for (runtime, expected) in [
        (None, "frontmatter"),
        (
            Some(HashMap::from([("today".into(), Value::from("runtime"))])),
            "runtime",
        ),
    ] {
        let output = compile_str_with_deps_opts(source, None, runtime, host_day())
            .unwrap()
            .into_markdown()
            .unwrap();
        assert!(
            output.ends_with(&format!("{expected}\nloop\nparam\n")),
            "{output}"
        );
    }
    let files = HashMap::from([
        ("main.mds".into(), "---\ndata: {today: ./day.yml}\n---\n{{ today }}\n@import \"./lib.mds\" as lib\n{{ lib.show() }}\n".into()),
        ("day.yml".into(), "data".into()),
        ("lib.mds".into(), "@import \"./helper.mds\" as today\n@define show():\n{{ today.word() }}\n@end\n".into()),
        ("helper.mds".into(), "@define word():\nimport\n@end\n".into()),
    ]);
    let output = compile_virtual_with_deps_opts(files, "main.mds", None, host_day())
        .unwrap()
        .into_markdown()
        .unwrap();
    assert!(output.ends_with("data\nimport\n"), "{output}");
}

#[test]
fn host_day_does_not_count_as_data_even_when_the_scope_has_data() {
    let files = HashMap::from([
        (
            "main.mds".into(),
            "---\ndata: {other: ./other.yml}\n---\n@message {{string(today)}}:\nBody\n@end\n"
                .into(),
        ),
        ("other.yml".into(), "other".into()),
    ]);
    let messages = compile_virtual_with_deps_opts(files, "main.mds", None, host_day())
        .unwrap()
        .into_messages()
        .unwrap();
    assert_eq!(messages[0].role, "2026-04-30");
}

#[test]
fn dates_sort_join_and_deduplicate_without_coercion() {
    let first = Value::Date(Date::parse("2026-04-30").unwrap());
    let last = Value::Date(Date::parse("2026-05-01").unwrap());
    let vars = HashMap::from([
        (
            "dates".into(),
            Value::Array(vec![last.clone(), first.clone(), last]),
        ),
        (
            "mixed".into(),
            Value::Array(vec![first.clone(), Value::from("2026-04-30"), first]),
        ),
    ]);
    let output = compile_str_with_deps_opts(
        "{{ join(sort(unique(dates)), \";\") }}\n{{ length(unique(mixed)) }}",
        None,
        Some(vars),
        Default::default(),
    )
    .unwrap()
    .into_markdown()
    .unwrap();
    assert_eq!(output.trim(), "2026-04-30;2026-05-01\n2");
}
