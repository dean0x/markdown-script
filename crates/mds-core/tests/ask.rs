use std::collections::HashMap;

use mds::{
    check_str, check_virtual, compile_str, compile_str_with, compile_virtual, format_str, lint_str,
    Value,
};

#[test]
fn fault_policy_is_validated_in_build_and_check() {
    for (header, expected) in [
        ("on_fault: retry", "no_answer"),
        ("on_fault: true", "no_answer"),
        ("on_fault: old\nask: {note: text}", "old"),
    ] {
        let source = format!("---\n{header}\n---\nBody");
        for error in [compile_str(&source).err(), check_str(&source).err()] {
            assert!(
                error.is_some_and(|err| err.to_string().contains(expected)),
                "{header}"
            );
        }
    }
    let source = "---\non_fault: old\ntitle: Kept\n---\nBody";
    assert_eq!(
        compile_str(source).unwrap().into_markdown().unwrap().trim(),
        "---\ntitle: Kept\n---\nBody"
    );
    assert!(format_str(source).unwrap().contains("on_fault: old"));
}

#[test]
fn non_entry_modules_cannot_declare_runtime_headers() {
    for header in ["ask: {note: text}", "on_fault: no_answer"] {
        for body in [
            "@import \"./lib.mds\" as lib\n",
            "@import \"./lib.mds\" as lib\n@include lib\n",
            "@extends \"./lib.mds\"\n",
        ] {
            let files = HashMap::from([
                ("main.mds".to_owned(), body.to_owned()),
                ("lib.mds".to_owned(), format!("---\n{header}\n---\nBody\n")),
            ]);
            for error in [
                compile_virtual(files.clone(), "main.mds", None).err(),
                check_virtual(files, "main.mds", None).err(),
            ] {
                assert!(
                    error.is_some_and(|err| err.to_string().contains("entry module")),
                    "{header}: {body}"
                );
            }
        }
    }
}

#[test]
fn no_binding_can_take_the_ask_name() {
    for source in [
        "---\nask: an old variable\n---\nBody",
        "---\nimports: [{path: ./lib.mds, as: ask}]\n---\nBody",
        "@import \"./lib.mds\" as ask\n",
        "@define ask():\nBody\n@end\n",
        "@define f(ask):\n{{ ask }}\n@end\n",
        "---\nitems: [a]\n---\n@for ask in items:\n{{ ask }}\n@end\n",
        "---\nitems: {a: b}\n---\n@for ask, value in items:\n{{ value }}\n@end\n",
        "---\ndata: {ask: ./missing.yml}\n---\nBody",
    ] {
        let error = compile_str(source).err().map(|error| error.serialize());
        assert!(
            error.is_some_and(
                |error| error.message.contains("reserved") && error.message.contains("rename")
            ),
            "{source}"
        );
    }
    for name in ["ask", "on_fault"] {
        let vars = HashMap::from([(name.to_owned(), Value::from("old"))]);
        let error = compile_str_with("Body", None, Some(vars)).unwrap_err();
        assert!(error.to_string().contains("rename"), "{error}");
    }
}

#[test]
fn tools_reject_bad_question_forms_without_reading_data() {
    for (ask, expected) in [
        ("[]", "reserved"),
        ("{1: text}", "identifier"),
        ("{x: [true]}", "quotes"),
        ("{x: [a, a]}", "duplicate"),
        ("{x: ['']}", "one line"),
        ("{x: []}", "200"),
        ("{x: {from: catalog.items, extra: a}}", "from"),
        ("{x: {from: catalog.items, each: []}}", "each"),
        (
            "{a: text, b: text, c: text, d: text, e: text, f: text, g: text, h: text, i: text}",
            "8",
        ),
    ] {
        let source = format!("---\nask: {ask}\n---\nBody");
        for error in [check_str(&source).err(), lint_str(&source).err()] {
            assert!(
                error.is_some_and(|err| err.to_string().contains(expected)),
                "{ask}"
            );
        }
    }
}
