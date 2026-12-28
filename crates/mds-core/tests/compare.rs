use std::collections::HashMap;

use mds::{
    check_str, compile_str, compile_virtual, compile_virtual_with_deps_opts, format_str, lint_str,
    CompileOptions, SerializedError,
};

fn render(source: &str) -> String {
    compile_str(source).unwrap().into_markdown().unwrap()
}

fn compile_error(source: &str) -> SerializedError {
    compile_str(source).unwrap_err().serialize()
}

#[test]
fn orders_numbers_in_if_and_elseif() {
    for (condition, expected) in [
        ("-2 < -1", "yes"),
        ("2 <= 2", "yes"),
        ("4 > 3", "yes"),
        ("3 >= 3", "yes"),
        ("2 < 2", "no"),
        ("-0 < 0", "no"),
        ("3 <= 2", "no"),
        ("2 > 2", "no"),
        ("2 >= 3", "no"),
    ] {
        let source = format!("@if 0 > 1:\nwrong\n@elseif {condition}:\nyes\n@else:\nno\n@end\n");
        assert_eq!(render(&source).trim(), expected, "{condition}");
    }
}

#[test]
fn calculates_with_precedence_and_left_association() {
    let source = "---\na: 6\nb: 3\n---\n{{ a * 2 + b }}; {{20 / 5 / 2}}; {{9 - 3 - 2}}; {{-5 + 2 * -3}}\n@if a + 1 > b * 2 && a - 3 == b:\nyes\n@end\n";
    assert!(render(source).ends_with("15; 2; 4; -11\nyes\n"));
}

#[test]
fn preserves_hyphen_rules_negative_literals_and_operators_in_literals() {
    let source = r#"@define f(x):
{{x}}
@end
{{f(-5)}}
@if -5 == -5 && "a / * < b" == 'a / * < b' && contains("a / * < b", "<"):
yes
@end
@if 'a' < 'b' == "a' < 'b" && 'a' + 'b' == "a' + 'b":
legacy
@end
{{f('left' < 'right')}}
"#;
    assert_eq!(render(source).trim(), "-5\nyes\nlegacy\nleft' < 'right");
    assert!(check_str("{{-5}}").is_err());
    assert!(check_str("{{a-b}}").is_err());
    assert!(check_str("{{a -b}}").is_err());
    assert!(check_str("{{a- b}}").is_err());
    assert!(check_str("{{map.a-b}}").is_err());
}

#[test]
fn leaves_call_arguments_and_numeric_exponents_intact() {
    let source = r#"{{length("é / * < + -")+1e+2}}
@if 2*length("a>b") >= 6 && 1e+2 == 1e2:
yes
@end
"#;
    assert_eq!(render(source).trim(), "111\nyes");
}

#[test]
fn source_map_attributes_calculation_output_to_the_interpolation() {
    let modules = HashMap::from([
        (
            "main.mds".into(),
            "@import \"./lib.mds\"\n{{length(word()) + 1}} after\n".into(),
        ),
        ("lib.mds".into(), "@define word():\nabc\n@end\n".into()),
    ]);
    let result = compile_virtual_with_deps_opts(
        modules,
        "main.mds",
        None,
        CompileOptions::default().with_source_map(true),
    )
    .unwrap();
    assert_eq!(result.source_map.as_ref().unwrap().sources, ["main.mds"]);
    assert_eq!(result.into_markdown().unwrap().trim(), "4 after");
}

#[test]
fn reports_division_by_zero_and_nonfinite_results_separately() {
    for (source, message) in [
        ("{{ 1 / -0 }}", "Division by zero"),
        ("{{ 1e308 * 2 / 2 }}", "not finite"),
    ] {
        let error = compile_error(source);
        assert!(error.message.contains(message), "{error:?}");
        assert_eq!(error.span.unwrap().line, Some(1));
    }
}

#[test]
fn rejects_each_nonnumeric_type_without_coercion() {
    for (value, kind) in [
        ("'2'", "string"),
        ("true", "boolean"),
        ("null", "null"),
        ("[2]", "array"),
        ("{x: 2}", "object"),
    ] {
        for body in ["{{ 1 + x }}", "@if 1 < x:\nyes\n@end"] {
            let error = compile_error(&format!("---\nx: {value}\n---\n{body}\n"));
            assert_eq!(error.code, "mds::type_mismatch", "{error:?}");
            assert!(error.message.contains(kind), "{error:?}");
            assert_eq!(error.span.unwrap().line, Some(4));
        }
    }
}

#[test]
fn tells_the_reader_why_version_strings_do_not_compare() {
    let error = compile_error("@if '1.10' < '1.9':\nyes\n@end\n");
    assert_eq!(error.code, "mds::type_mismatch");
    assert!(error.message.contains("two strings"));
    assert_eq!(
        error.help.as_deref(),
        Some("Version texts such as \"1.10\" and \"1.9\" do not compare as numbers. MDS has no version comparison function.")
    );
}

#[test]
fn reports_the_defining_or_included_file_and_branch() {
    for (main, library, expected_line) in [
        ("{{lib.calc()}}", "@define calc():\n{{ 1 / 0 }}\n@end\n", 2),
        (
            "@include lib",
            "@if 2 < 1:\nno\n@elseif 1 / 0 > 2:\nno\n@end\n",
            3,
        ),
    ] {
        let modules = HashMap::from([
            (
                "main.mds".into(),
                format!("@import \"./lib.mds\" as lib\n{main}\n"),
            ),
            ("lib.mds".into(), library.into()),
        ]);
        let error = compile_virtual(modules, "main.mds", None)
            .unwrap_err()
            .serialize();
        assert!(error.message.contains("Division by zero"), "{error:?}");
        assert_eq!(error.file.as_deref(), Some("lib.mds"));
        assert_eq!(error.span.unwrap().line, Some(expected_line));
    }
}

#[test]
fn allows_only_flat_calculations_of_at_most_sixteen_operands() {
    let expression = format!("{}1", "1 + ".repeat(15));
    assert_eq!(render(&format!("{{{{ {expression} }}}}")).trim(), "16");
    let error = compile_error(&format!("{{{{ {expression} + 1 }}}}"));
    assert!(error.message.contains("16 operands"), "{error:?}");
    let nested = format!("{}\"a\"{}", "trim(".repeat(70), ")".repeat(70));
    let error = compile_error(&format!("{{{{ 1 + length({nested}) }}}}"));
    assert!(
        error.message.contains("nested function call depth"),
        "{error:?}"
    );
    for wrong in [
        "{{ (1 + 2) * 3 }}",
        "{{ length(1 + 2) }}",
        "{{ 1 + }}",
        "@if 1 < 2 < 3:\nyes\n@end",
    ] {
        assert_eq!(
            check_str(wrong).unwrap_err().serialize().code,
            "mds::syntax"
        );
    }
}

#[test]
fn syntax_error_points_at_the_interpolation_expression() {
    let source = "Before {{    'é' + }}\n";
    let error = compile_error(source);
    assert_eq!(error.code, "mds::syntax");
    let span = error.span.unwrap();
    assert_eq!(&source[span.offset..span.offset + span.length], "'é' +");
}

#[test]
fn logic_skips_calculations_on_short_circuited_paths() {
    let source = "@if 0 > 1 && 1 / 0 > 0:\nno\n@elseif 2 > 1 || 1 / 0 > 0:\nyes\n@end\n";
    assert_eq!(render(source).trim(), "yes");
}

#[test]
fn checks_references_without_evaluating_calculations() {
    let missing = check_str("{{ missing + 1 }}").unwrap_err().serialize();
    assert_eq!(missing.code, "mds::undefined_var", "{missing:?}");
    let unicode = check_str("{{'é' + ab}}").unwrap_err().serialize();
    assert_eq!(unicode.code, "mds::undefined_var");
    assert_eq!(unicode.span.unwrap().line, Some(1));
    check_str("@define calc(x):\n{{ x / 0 }}\n@end\n").unwrap();
}

#[test]
fn lint_counts_calculation_and_comparison_uses_without_guessing_branch_reach() {
    let source = "---\na: 2\nb: 5\nunused: 0\n---\n@if a * 3 < b:\n{{ a + 1 }}\n@end\n";
    let result = lint_str(source).unwrap();
    let unused: Vec<_> = result
        .diagnostics
        .iter()
        .filter(|d| d.rule == "unused-variable")
        .collect();
    assert_eq!(unused.len(), 1, "{unused:?}");
    assert!(unused[0].message.contains("unused"));
    assert!(!result
        .diagnostics
        .iter()
        .any(|d| d.rule == "unreachable-branch"));
}

#[test]
fn format_keeps_operators_and_compiled_output() {
    let source = "---\na: 2\n---\n@if a+1>=3:\n{{ a - -1 }}\n@end";
    let formatted = format_str(source).unwrap();
    assert!(formatted.contains("a+1>=3") && formatted.contains("a - -1"));
    assert_eq!(render(source), render(&formatted));
}

#[test]
fn message_role_rejects_calculation_over_data_before_evaluation() {
    let body = "@message {{1 + x.n}}:\nBody\n@end\n";
    let control = compile_error(&format!("---\nx: {{n: 1}}\n---\n{body}"));
    assert_eq!(control.code, "mds::type_error", "{control:?}");
    assert!(control.message.contains("role must evaluate to a string"));
    let modules = HashMap::from([
        (
            "main.mds".into(),
            format!("---\ndata: {{x: ./value.yml}}\n---\n{body}"),
        ),
        ("value.yml".into(), "n: 1".into()),
    ]);
    let error = compile_virtual(modules, "main.mds", None)
        .unwrap_err()
        .serialize();
    assert_eq!(error.code, "mds::data", "{error:?}");
}

#[test]
fn suggests_spaces_for_subtraction_next_to_a_number() {
    for source in ["{{ a-1 }}", "{{ a -1 }}", "{{ 2-1 }}", "{{ a- 1 }}"] {
        let error = compile_error(source);
        assert!(
            error.message.contains("space on each side of `-`"),
            "{source}: {error:?}"
        );
    }
    let error = compile_error("{{ invalid-name }}");
    assert!(!error.message.contains("space on each side"));
    assert_eq!(
        render("{{ string('a-1') }}; {{ 2e-1 + 0 }}; {{ -1 + 0 }}").trim(),
        "a-1; 0.2; -1"
    );
}

#[test]
fn calculation_prints_negative_zero_as_zero() {
    assert_eq!(render("{{ 0 * -1 }}; {{ -1 / 2 }}").trim(), "0; -0.5");
}
