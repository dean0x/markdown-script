//! Two imports, exports or definitions of one name: the last one wins, and the compile and
//! `import-name-conflict` name both places. Also the file of an error in an imported module.

use std::collections::HashMap;

use mds::{
    compile_virtual_collecting_warnings, lint_virtual, CompileResult, LintConfig, MdsError,
    SerializedError,
};

const A: (&str, &str) = ("a.mds", "@define greet(x):\nA {{x}}\n@end\n");
const B: (&str, &str) = ("b.mds", "@define greet(x):\nB {{x}}\n@end\n");
const TEXT_A: (&str, &str) = ("a.mds", "Text A\n");
const TEXT_B: (&str, &str) = ("b.mds", "Text B\n");
const ALIAS: &str = "To keep both, import one file with `as`.";
const SPEC: &str = " The spec calls this an error.";

fn files(main: &str, extra: &[(&str, &str)]) -> HashMap<String, String> {
    std::iter::once(("main.mds", main))
        .chain(extra.iter().copied())
        .map(|(path, text)| (path.into(), text.into()))
        .collect()
}

fn compile(main: &str, extra: &[(&str, &str)]) -> Result<CompileResult, MdsError> {
    compile_virtual_collecting_warnings(files(main, extra), "main.mds", None)
}

fn lint(main: &str, extra: &[(&str, &str)]) -> Vec<(String, Option<usize>)> {
    lint_virtual(files(main, extra), "main.mds", None, &LintConfig::default())
        .unwrap()
        .diagnostics
        .into_iter()
        .filter(|found| found.rule == "import-name-conflict")
        .map(|found| (found.message, found.span.map(|span| span.offset)))
        .collect()
}

/// The output has `text`, the compile gives one warning, and lint reports the same fact.
fn assert_replaced(main: &str, extra: &[(&str, &str)], text: &str, fact: &str, offset: usize) {
    let result = compile(main, extra).unwrap();
    assert_eq!(result.warnings, [format!("{fact} {ALIAS}")], "{main}");
    let output = result.into_markdown().unwrap();
    assert!(output.contains(text), "{main}: {output}");
    assert_eq!(
        lint(main, extra),
        [(fact.to_owned(), Some(offset))],
        "{main}"
    );
}

fn assert_silent(main: &str, extra: &[(&str, &str)]) {
    assert_eq!(
        compile(main, extra).unwrap().warnings,
        [""; 0],
        "no warning: {main}"
    );
    assert_eq!(lint(main, extra), [], "no lint finding: {main}");
}

#[test]
fn a_named_import_that_replaces_an_import_names_both_places() {
    let fact =
        "'greet' from \"./b.mds\" (main.mds:2) replaces 'greet' from \"./a.mds\" (main.mds:1).";
    for first in [
        "@import { greet } from \"./a.mds\"\n",
        "@import \"./a.mds\"\n",
    ] {
        let main = format!("{first}@import {{ greet }} from \"./b.mds\"\n{{{{greet(\"x\")}}}}\n");
        assert_replaced(&main, &[A, B], "B x", fact, first.len());
    }
}

#[test]
fn a_definition_and_an_import_replace_each_other() {
    let import = "@import { greet } from \"./a.mds\"\n";
    let define = "@define greet(x):\nLOCAL {{x}}\n@end\n";
    let call = "{{greet(\"x\")}}\n";
    assert_replaced(
        &format!("{import}{define}{call}"),
        &[A],
        "LOCAL x",
        &format!("the local @define 'greet' (main.mds:2) replaces 'greet' from \"./a.mds\" (main.mds:1).{SPEC}"),
        import.len(),
    );
    assert_replaced(
        &format!("{define}{import}{call}"),
        &[A],
        "A x",
        "'greet' from \"./a.mds\" (main.mds:4) replaces the local @define 'greet' (main.mds:1).",
        define.len(),
    );
    // The spec calls a merge import and then a definition an error (§4.6).
    let merge = "@import \"./a.mds\"\n";
    assert_replaced(
        &format!("{merge}{define}{call}"),
        &[A],
        "LOCAL x",
        &format!("the local @define 'greet' (main.mds:2) replaces 'greet' from \"./a.mds\" (main.mds:1).{SPEC}"),
        merge.len(),
    );
}

#[test]
fn a_frontmatter_import_has_the_line_of_its_path() {
    for newline in ["\n", "\r\n"] {
        let main = [
            "---",
            "imports:",
            "  - path: ./a.mds",
            "    names: [greet]",
            "  - path: ./b.mds",
            "    names: [greet]",
            "---",
            "{{greet(\"x\")}}",
            "",
        ]
        .join(newline);
        let offset = main.find("./b.mds").unwrap();
        let fact =
            "'greet' from \"./b.mds\" (main.mds:5) replaces 'greet' from \"./a.mds\" (main.mds:3).";
        assert_replaced(&main, &[A, B], "B x", fact, offset);
    }
}

#[test]
fn a_lost_prompt_warns_when_the_module_wants_it() {
    let named =
        "@import { prompt } from \"./a.mds\"\n@import { prompt } from \"./b.mds\"\n{{prompt}}\n";
    let fact =
        "'prompt' from \"./b.mds\" (main.mds:2) replaces 'prompt' from \"./a.mds\" (main.mds:1).";
    assert_replaced(named, &[TEXT_A, TEXT_B], "Text B", fact, 34);
    let merged = "@import \"./a.mds\"\n@import \"./b.mds\"\n";
    let spec = format!("{fact}{SPEC}");
    assert_replaced(
        &format!("{merged}{{{{prompt}}}}\n"),
        &[TEXT_A, TEXT_B],
        "Text B",
        &spec,
        18,
    );
    // Control: a module that does not read the prompt loses nothing.
    assert_silent(&format!("{merged}Own\n"), &[TEXT_A, TEXT_B]);
    assert_silent(
        "@import \"./a.mds\"\n@import { prompt } from \"./b.mds\"\n{{prompt}}\n",
        &[TEXT_A, TEXT_B],
    );
}

#[test]
fn an_alias_and_the_same_function_are_silent() {
    assert_silent(
        "@import \"./a.mds\" as a\n@import { greet } from \"./b.mds\"\n{{greet(\"x\")}} {{a.greet(\"x\")}}\n",
        &[A, B],
    );
    assert_silent(
        "@import { greet } from \"./a.mds\"\n@import { greet } from \"./c.mds\"\n{{greet(\"x\")}}\n",
        &[A, ("c.mds", "@export greet from \"./a.mds\"\n")],
    );
    assert_silent(
        "---\ngreet: [1]\n---\n@import { greet } from \"./a.mds\"\n@for greet in greet:\n{{greet}}\n@end\n",
        &[A],
    );
}

#[test]
fn a_replaced_export_warns_in_the_importer_and_lints_once() {
    let twice = "@export greet from \"./a.mds\"\n@export greet from \"./b.mds\"\n";
    let main = "@import { greet } from \"./lib.mds\"\n{{greet(\"x\")}}\n";
    let result = compile(main, &[A, B, ("lib.mds", twice)]).unwrap();
    assert_eq!(
        result.warnings,
        ["'greet' from \"./b.mds\" (lib.mds:2) replaces 'greet' from \"./a.mds\" (lib.mds:1). Export only one of them."]
    );
    // `duplicate-export` reports this pair.
    assert_eq!(lint(twice, &[A, B]), []);
    let wildcard = "@export * from \"./a.mds\"\n@export greet from \"./b.mds\"\n";
    assert_eq!(lint(wildcard, &[A, B]).len(), 1);
}

#[test]
fn a_child_can_replace_an_import_of_its_base() {
    let base = "---\nimports:\n  - path: ./a.mds\n    names: [greet]\n---\n@block body:\n{{greet(\"x\")}}\n@end\n";
    let child =
        "---\nimports:\n  - path: ./b.mds\n    names: [greet]\n---\n@extends \"./base.mds\"\n";
    let extra = [A, B, ("base.mds", base)];
    assert_silent(child, &extra);
    let output = compile(child, &extra).unwrap().into_markdown().unwrap();
    assert!(output.contains("B x"), "{output}");
}

#[test]
fn a_conflict_in_a_base_warns_once() {
    let base = "@import { greet } from \"./a.mds\"\n@import { greet } from \"./b.mds\"\n@block body:\nText\n@end\n";
    let result = compile("@extends \"./base.mds\"\n", &[A, B, ("base.mds", base)]).unwrap();
    assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
    let base = "---\nimports:\n  - path: ./a.mds\n  - path: ./b.mds\n---\n@block body:\n{{prompt}}\n@end\n";
    let child = "@extends \"./base.mds\"\n";
    let result = compile(child, &[TEXT_A, TEXT_B, ("base.mds", base)]).unwrap();
    assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
}

#[test]
fn a_compile_gives_at_most_1000_warnings() {
    use std::fmt::Write;
    let mut lib = String::new();
    let mut names = Vec::new();
    for i in 0..250 {
        write!(lib, "@define f{i}():\nx\n@end\n").unwrap();
        names.push(format!("f{i}"));
    }
    let names = names.join(", ");
    let mut main = String::new();
    for i in 0..6 {
        let file = if i % 2 == 0 { "a" } else { "b" };
        writeln!(main, "@import {{ {names} }} from \"./{file}.mds\"").unwrap();
    }
    let extra = [("a.mds", lib.as_str()), ("b.mds", &lib)];
    assert_eq!(compile(&main, &extra).unwrap().warnings.len(), 1000);
    let config = LintConfig::default();
    let result = lint_virtual(files(&main, &extra), "main.mds", None, &config).unwrap();
    assert_eq!(result.diagnostics.len(), 1000);
    assert!(result.truncated);
}

fn error(main: &str, extra: &[(&str, &str)]) -> SerializedError {
    compile(main, extra).unwrap_err().serialize()
}

#[test]
fn an_error_in_an_imported_module_names_its_file_and_line() {
    let import = "@import { f } from \"./part.mds\"\n{{f()}}\n";
    for (part, code, line) in [
        ("@define f():\n{{nope}}\n@end\n", "mds::undefined_var", 2),
        ("---\na: 1\nb: [\n---\nx\n", "mds::yaml", 4),
        ("---\na: 1\r\nimports: 3\r\n---\r\nx\r\n", "mds::import", 3),
        ("x\n@export f\n", "mds::export", 2),
        ("x\n@export g from \"./a.mds\"\n", "mds::export", 2),
        (
            "---\na: 1\nimports:\n  - path: ./no.mds\n---\nx\n",
            "mds::import",
            4,
        ),
        (
            "---\nimports:\n  - path: ./a.mds\n    names: [no]\n---\nx\n",
            "mds::import",
            3,
        ),
    ] {
        let err = error(import, &[A, ("part.mds", part)]);
        let found = (
            err.code.as_str(),
            err.file.as_deref(),
            err.span.and_then(|s| s.line),
        );
        assert_eq!(found, (code, Some("part.mds"), Some(line)), "{part}");
    }
}

#[test]
fn a_data_fault_does_not_point_at_another_part_of_the_frontmatter() {
    let part = |path: &str| {
        format!("---\nimports:\n  - path: ./a.mds\n    as: a\ndata:\n  d: {path}\n---\n{{{{d}}}}\n")
    };
    let refused = part("./.hidden/x.json");
    let broken = part("./broken.json");
    let extra = [A, ("part.mds", ""), ("broken.json", "{\"a\": \n")];
    let found = |main: &str, part: &str| {
        let mut extra = extra;
        extra[1].1 = part;
        let err = error(main, &extra);
        (err.code, err.file, err.span.and_then(|span| span.line))
    };
    let main = Some("main.mds".to_owned());
    for (source, code, import_line) in [
        (&refused, "mds::import", (main, Some(2))),
        (&broken, "mds::yaml", (None, None)),
    ] {
        assert_eq!(found(source, ""), (code.to_owned(), None, None));
        // As for a missing data file (#531), a refused path points at the import.
        let (file, line) = import_line;
        let import = "Text\n@import \"./part.mds\" as p\n";
        assert_eq!(found(import, source), (code.to_owned(), file, line));
    }
}

#[test]
fn an_error_with_no_source_names_no_file() {
    let err = mds::compile_str("{{nope}}\n").unwrap_err().serialize();
    assert!(err.span.is_some());
    assert_eq!(err.file, None);
}

/// The code, the file and the line of an error.
fn place(main: &str, extra: &[(&str, &str)]) -> (String, Option<String>, Option<usize>) {
    let err = error(main, extra);
    (err.code, err.file, err.span.and_then(|span| span.line))
}

#[test]
fn a_broken_header_of_a_marked_md_file_names_that_file() {
    let body = "Text\n@import \"./part.md\" as p\n";
    let frontmatter = "---\nimports:\n  - path: ./part.md\n---\nx\n";
    for (part, code, line) in [
        ("---\ntype: mds\na: 1\nb: [\n---\nx\n", "mds::yaml", 5),
        // The header error comes before a fault in the body.
        ("---\ntype: mds\nb: [\n---\n@if\n", "mds::yaml", 4),
        ("---\ntype: mds\n----\nx\n", "mds::syntax", 1),
    ] {
        let expected = (code.to_owned(), Some("part.md".to_owned()), Some(line));
        for main in [body, frontmatter] {
            assert_eq!(place(main, &[("part.md", part)]), expected, "{main}{part}");
        }
        let entry = HashMap::from([("part.md".to_owned(), part.to_owned())]);
        let err = compile_virtual_collecting_warnings(entry, "part.md", None)
            .unwrap_err()
            .serialize();
        let line = err.span.and_then(|span| span.line);
        assert_eq!((err.code, err.file, line), expected, "{part}");
    }
}

#[test]
fn a_collision_with_a_base_does_not_point_at_another_line() {
    let collision = |line| {
        let file = Some("main.mds".to_owned());
        ("mds::name_collision".to_owned(), file, line)
    };
    let define = "@define greet(x):\nBASE\n@end\n@block body:\nx\n@end\n";
    let both = format!("---\nimports:\n  - path: ./a.mds\n---\n{define}");
    let import = "imports:\n  - path: ./a.mds\n    names: [greet]\n";
    for (base, main, line) in [
        (
            define,
            format!("---\ndata:\n  d: ./d.json\n{import}---\n@extends \"./base.mds\"\n"),
            8,
        ),
        (
            &both,
            "---\nimports:\n  - path: ./c.mds\n    as: c\n---\n@extends \"./base.mds\"\n".into(),
            6,
        ),
        (
            &both,
            "@extends \"./base.mds\"\n@block body:\ndata: hello\n@end\n".into(),
            1,
        ),
    ] {
        let extra = [A, ("base.mds", base), ("c.mds", "x\n"), ("d.json", "1")];
        assert_eq!(place(&main, &extra), collision(Some(line)), "{main}");
    }

    // The entry can come from the base or from the child: no line is certain.
    let base = "---\ndata:\n  d: ./d.json\n---\n@block body:\nx\n@end\n";
    let child = "---\nd: 1\nimports:\n  - path: ./c.mds\n    as: c\n---\n@extends \"./base.mds\"\n";
    let extra = [
        ("base.mds", base),
        ("c.mds", "x\n"),
        ("d.json", "1"),
        ("child.mds", child),
    ];
    assert_eq!(place(child, &extra), collision(None));
    let (_, file, line) = place("@import \"./child.mds\" as c\n", &extra);
    assert_eq!((file.as_deref(), line), (Some("child.mds"), None));

    // The child has no frontmatter, so `@extends` is its first line.
    let base = "---\nq: 1\ndata:\n  q: ./d.json\n---\nx\n";
    let child = "@extends \"./base.mds\"\n";
    let extra = [("base.mds", base), ("d.json", "1"), ("child.mds", child)];
    assert_eq!(place(child, &extra), collision(None));
    let (_, file, line) = place("x\n@import \"./child.mds\"\n", &extra);
    assert_eq!((file.as_deref(), line), (Some("child.mds"), None));

    // Control: with no base, the entry is in the `data:` value.
    let alone = "---\nd: 1\ndata:\n  d: ./d.json\n---\nx\n";
    assert_eq!(place(alone, &extra), collision(Some(3)));
}

#[test]
fn a_function_with_the_name_prompt_is_not_the_text_of_a_file() {
    let define = "@define prompt(x):\nF {{x}}\n@end\n";
    let read = "{{prompt(\"1\")}} {{prompt}}\n";
    for import in [
        "@import \"./a.mds\"\n",
        "@import { prompt } from \"./a.mds\"\n",
    ] {
        assert_silent(&format!("{define}{import}{read}"), &[TEXT_A]);
    }
    let both = format!("{define}@export prompt\nText A\n");
    assert_silent(&format!("@import \"./a.mds\"\n{read}"), &[("a.mds", &both)]);
}

#[test]
fn a_private_definition_and_an_export_of_its_name_are_silent() {
    let define = "@define greet(x):\nPRIVATE\n@end\n";
    let export = "@export greet from \"./a.mds\"\n";
    assert_silent(&format!("{define}{export}"), &[A]);
    // Control: the module also exports the definition.
    let main = format!("{define}@export greet\n{export}");
    assert_eq!(compile(&main, &[A]).unwrap().warnings.len(), 1);
}

#[test]
fn a_function_through_a_child_and_its_base_is_silent() {
    let base = "@define greet(x):\nBASE {{x}}\n@end\n@block body:\nx\n@end\n";
    let extra = [
        ("base.mds", base),
        ("child.mds", "@extends \"./base.mds\"\n"),
    ];
    for (first, second) in [("child", "base"), ("base", "child")] {
        let main = format!("@import {{ greet }} from \"./{first}.mds\"\n@import {{ greet }} from \"./{second}.mds\"\n{{{{greet(\"x\")}}}}\n");
        assert_silent(&main, &extra);
    }
}

#[test]
fn an_import_place_is_the_path_or_the_imports_line() {
    let main = |list: &str| format!("---\nimports:\n{list}---\nx\n");
    let found = |list: &str| {
        let err = error(&main(list), &[A]);
        let span = err.span.unwrap();
        (
            main(list)[span.offset..][..span.length].to_owned(),
            span.line,
        )
    };
    let imports = ("imports:".to_owned(), Some(2));
    let path = |line| ("./no.mds".to_owned(), Some(line));
    // A comment or another value that has the path text is not the entry.
    for note in ["  # ./no.mds is old\n", "  # - path: ./no.mds\n"] {
        assert_eq!(
            found(&format!("{note}  - path: ./no.mds\n")),
            imports,
            "{note}"
        );
    }
    assert_eq!(
        found("  - path: \"./n\\u006f.mds\"\ntitle: ./no.mds\n"),
        imports
    );
    let later = "  - path: \"\\x2e/a.mds\"\n    names: [no]\n  - path: ./a.mds\n    as: a\n";
    assert_eq!(found(later), imports);
    // Controls.
    assert_eq!(found("  - path: './no.mds'\n"), path(3));
    assert_eq!(
        found("  - path: ./a.mds\n    as: a\n  - as: b\n    path: ./no.mds\n"),
        path(6)
    );
}

#[test]
fn a_yaml_fault_after_another_line_break_has_no_line() {
    // YAML also ends a line at these characters. The report then points at the opening `---`.
    for code in [0x85, 0x2028, 0x2029] {
        let other = char::from_u32(code).unwrap();
        let main = format!("---\na: \"{other}{other}{other}\"\nb: [\n---\nBody\n");
        assert_eq!(place(&main, &[]).2, Some(1), "U+{code:04X}");
    }
}

#[test]
fn a_yaml_fault_with_no_exact_line_points_at_the_fence() {
    for fault in [
        "model: a\nmodel: b\n",
        "model:\n  size: 1\n  size: 2\n",
        "model: \"a\u{7}\"\n",
    ] {
        let main = format!("---\ntitle: x\nauthor: y\n{fault}---\nBody\n");
        let found = place(&main, &[]);
        let expected = ("mds::yaml".to_owned(), Some("main.mds".to_owned()), Some(1));
        assert_eq!(found, expected, "{main}");
    }
}

#[test]
fn a_prompt_that_waits_for_data_replaces_nothing() {
    let main = "---\ndata:\n  z: ./z.json\n---\n@import \"./a.mds\"\n@import \"./f.mds\"\n@import { prompt } from \"./a.mds\"\n{{prompt}}\n";
    let extra = [
        TEXT_A,
        ("f.mds", "@define f():\nx\n@end\n"),
        ("z.json", "1"),
    ];
    // Lint reads no data, so it does not know which file has text.
    assert_silent(main, &extra);
}
