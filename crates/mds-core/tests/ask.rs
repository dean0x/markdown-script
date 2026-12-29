use std::collections::HashMap;

use mds::{
    check_str, check_virtual, compile_str, compile_str_with, compile_virtual, format_str, lint_str,
    Value,
};

#[test]
fn fault_policy_is_validated_in_build_check_and_lint() {
    for (header, expected) in [
        ("on_fault: retry", "no_answer"),
        ("on_fault: true", "no_answer"),
        ("on_fault: old\nask: {note: text}", "old"),
    ] {
        let source = format!("---\n{header}\n---\nBody");
        for error in [
            compile_str(&source).err(),
            check_str(&source).err(),
            lint_str(&source).err(),
        ] {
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

#[test]
fn question_and_choice_limits_apply_to_declared_and_derived_lists() {
    for count in [8, 9] {
        let rules = (0..count)
            .map(|i| format!("q{i}: text"))
            .collect::<Vec<_>>()
            .join(", ");
        let source = format!("---\nask: {{{rules}}}\n---\nBody");
        if count == 8 {
            assert!(check_str(&source).is_ok());
        } else {
            assert!(check_str(&source).unwrap_err().to_string().contains("8"));
        }
    }

    for (choices, accepted) in [
        ((0..200).map(|i| format!("choice{i}")).collect(), true),
        ((0..201).map(|i| format!("choice{i}")).collect(), false),
        (vec!["é".repeat(200)], true),
        (vec!["é".repeat(201)], false),
        (vec![], false),
    ] {
        let list = serde_json::to_string(&choices).unwrap();
        let declared = format!("---\nask: {{pick: {list}}}\n---\n{{{{ask.pick}}}}");
        let derived =
            "---\nask: {pick: {from: choices}}\ndata: {choices: ./choices.json}\n---\n{{ask.pick}}";
        let vars = mds::load_vars_str(&format!(r#"{{"choices":{list}}}"#)).unwrap();
        let answer = choices.first().map_or("unused", String::as_str);
        for (source, vars) in [(declared.as_str(), None), (derived, Some(vars))] {
            let result =
                mds::compile_str_with_deps_opts(source, None, vars, answers(&[("pick", answer)]));
            if accepted {
                assert_eq!(result.unwrap().into_markdown().unwrap().trim(), answer);
            } else {
                let error = result.unwrap_err().serialize();
                assert_eq!(error.code, "mds::yaml");
                assert!(error.message.contains("200"));
            }
        }
    }
}

#[test]
fn missing_answers_report_every_question_in_order() {
    let error = compile_str("---\nask: {service: [billing, search], note: text}\n---\nBody")
        .unwrap_err()
        .serialize();
    assert_eq!(error.code, "mds::ask");
    for text in ["service", "billing", "search", "note", "free text"] {
        assert!(error.message.contains(text), "{error:?}");
    }
}

#[test]
fn tools_accept_pending_answers_and_keep_the_header() {
    let source =
        "---\nask: {service: [billing, search]}\non_fault: no_answer\n---\n{{ ask.service }}\n";
    assert!(check_str(source).is_ok());
    assert!(lint_str(source).unwrap().diagnostics.is_empty());
    assert!(format_str(source)
        .unwrap()
        .contains("ask: {service: [billing, search]}\non_fault: no_answer"));
}

#[test]
fn graph_names_the_answer_and_data_in_a_cycle() {
    for catalog in [
        "https://a.example/{{ask.service}}",
        "https://a.example/{{other}}",
    ] {
        let source = format!("---\nask: {{service: {{from: catalog}}}}\ndata:\n  catalog: '{catalog}'\n  other: 'https://a.example/{{{{ask.service}}}}'\n---\nBody");
        let error = check_str(&source).unwrap_err().serialize();
        for text in ["cycle", "catalog", "ask.service"] {
            assert!(error.message.contains(text), "{error:?}");
        }
    }
}

fn answers(pairs: &[(&str, &str)]) -> mds::CompileOptions {
    mds::CompileOptions::default()
        .with_answers(pairs.iter().map(|&(k, v)| (k.into(), v.into())).collect())
}

fn render(source: &str, pairs: &[(&str, &str)]) -> Result<String, mds::MdsError> {
    mds::compile_str_with_deps_opts(source, None, None, answers(pairs))?.into_markdown()
}

#[test]
fn shared_answers_only_bind_questions_of_the_entry() {
    let map = HashMap::from([
        ("team".into(), "Support".into()),
        ("city".into(), "Paris".into()),
        ("note".into(), "Hello".into()),
    ]);
    let entries = [
        (
            "---\nask: {team: text, note: text}\n---\n{{ ask.team }}: {{ ask.note }}",
            "Support: Hello",
            &["team", "note"][..],
        ),
        (
            "---\nask: {city: text}\n---\n{{ ask.city }}",
            "Paris",
            &["city"],
        ),
        ("Body", "Body", &[]),
    ];
    for (source, expected, names) in entries {
        let opts = mds::CompileOptions::default().with_shared_answers(map.clone());
        let result = mds::compile_str_with_deps_opts(source, None, None, opts).unwrap();
        let wire = result.to_canonical_json();
        assert_eq!(wire["output"].as_str().unwrap().trim(), expected);
        if names.is_empty() {
            let original = compile_str(source).unwrap().to_canonical_json();
            assert_eq!(wire.to_string(), original.to_string());
            assert!(wire.get("asked").is_none());
        } else {
            assert_eq!(wire["asked"], serde_json::json!(names));
        }
        let opts = mds::CompileOptions::default().with_answers(map.clone());
        let error = mds::compile_str_with_deps_opts(source, None, None, opts).unwrap_err();
        assert!(error.to_string().contains("unknown question"));
    }
}

#[test]
fn shared_answers_keep_the_question_list_when_an_answer_is_missing() {
    let source = "---\nask: {team: text, city: text}\n---\nBody";
    let opts = mds::CompileOptions::default().with_shared_answers(HashMap::from([
        ("team".into(), "answer-value-marker".into()),
        ("extra".into(), "unused-value-marker".into()),
    ]));
    let error = mds::compile_str_with_deps_opts(source, None, None, opts).unwrap_err();
    let mds::MdsError::Ask { questions, .. } = &error else {
        panic!("{error}");
    };
    let names: Vec<_> = questions
        .iter()
        .map(|question| question.name.as_str())
        .collect();
    assert_eq!(names, ["team", "city"]);
    let message = error.to_string();
    assert!(message.contains("missing answer for city"), "{message}");
    assert!(!message.contains("value-marker"));
}

#[test]
fn a_url_can_read_an_answer_only_in_the_entry_module() {
    let header = "---\nask: {region: text}\n---\n";
    let import = "@import \"./lib.mds\" as lib\n@include lib\n";
    let data = "data: {remote: 'https://fixture.example/{{ask.region}}'}\n";
    let control = HashMap::from([
        (
            "main.mds".into(),
            format!("---\nask: {{region: text}}\n{data}---\n{import}"),
        ),
        ("lib.mds".into(), "---\ntitle: Page\n---\nBody\n".into()),
    ]);
    assert!(check_virtual(control, "main.mds", None).is_ok());

    let files = HashMap::from([
        ("main.mds".into(), format!("{header}{import}")),
        (
            "lib.mds".into(),
            format!("---\ntitle: Page\n{data}---\nBody\n"),
        ),
    ]);
    let error = check_virtual(files, "main.mds", None)
        .unwrap_err()
        .serialize();
    assert_eq!(error.code, "mds::data");
    assert!(error
        .message
        .contains("must name a question of the entry module"));
}

#[test]
fn date_errors_do_not_repeat_answers() {
    let source = "---\nask: {note: text}\n---\n{{date(ask.note)}}";
    let valid = render(source, &[("note", "2024-02-29")]).unwrap();
    assert_eq!(valid.trim(), "2024-02-29");

    let marker = "not-a-calendar-date";
    let error = render(source, &[("note", marker)]).unwrap_err().serialize();
    assert_eq!(error.code, "mds::builtin");
    assert!(error.message.contains("YYYY-MM-DD"));
    assert!(!error.message.contains(marker));
}

#[test]
fn numeric_errors_do_not_repeat_answers() {
    for (expr, answer, reason) in [
        ("number(ask.note)", "private-text", "cannot convert"),
        ("number(ask.note)", "1e999", "non-finite"),
        (
            "slice(\"text\", number(ask.note))",
            "100000000000000000000",
            "too large",
        ),
    ] {
        let source = format!("---\nask: {{note: text}}\n---\n{{{{{expr}}}}}");
        let error = render(&source, &[("note", answer)])
            .unwrap_err()
            .serialize();
        assert_eq!(error.code, "mds::builtin");
        assert!(error.message.contains(reason));
        assert!(!error.message.contains(answer), "{expr}");
    }
}

#[test]
fn wrong_and_extra_answers_keep_a_typed_question_list() {
    let choices: Vec<_> = (0..21).map(|i| format!("choice{i:02}")).collect();
    let source = format!(
        "---\nask: {{service: [{}], note: text}}\n---\nBody",
        choices.join(", ")
    );
    for (input, reason) in [
        (&[("service", "wrong")][..], "invalid answer for service"),
        (&[("extra", "choice00")][..], "unknown question"),
    ] {
        let error = render(&source, input).unwrap_err();
        let mds::MdsError::Ask { questions, .. } = &error else {
            panic!("{error}")
        };
        assert_eq!(questions[0].name, "service");
        assert_eq!(questions[0].choices, mds::AskChoices::List(choices.clone()));
        assert_eq!(questions[1].choices, mds::AskChoices::FreeText);
        let message = error.to_string();
        assert!(
            message.contains(reason)
                && message.contains("(1 more)")
                && !message.contains("choice20"),
            "{message}"
        );
    }
    assert_eq!(
        render("Body", &[("extra", "value")])
            .unwrap_err()
            .serialize()
            .code,
        "mds::ask"
    );
    assert_eq!(render("Body", &[]).unwrap().trim(), "Body");
}

#[test]
fn answer_leaves_same_named_data_in_the_page_and_in_a_component() {
    let files = HashMap::from([
        ("main.mds".into(), "---\nask: {service: [billing]}\ndata: {service: ./root.yml}\n---\n@import \"./lib.mds\" as lib\n{{ ask.service }} / {{ service }} / {{ lib.show(ask.service) }}\n".into()),
        ("lib.mds".into(), "---\ndata: {service: ./lib.yml}\n---\n@define show(answer):\n{{ service }} {{ answer }}\n@end\n".into()),
        ("root.yml".into(), "Root".into()),
        ("lib.yml".into(), "Component".into()),
    ]);
    let result = mds::compile_virtual_with_deps_opts(
        files,
        "main.mds",
        None,
        answers(&[("service", "billing")]),
    )
    .unwrap();
    assert_eq!(
        result.into_markdown().unwrap().trim(),
        "billing / Root / Component billing"
    );
}

#[test]
fn derived_lists_validate_replayed_data_after_binding() {
    let source = "---\nask: {team: {from: catalog.teams, each: name}}\ndata: {catalog: ./absent.json}\n---\n{{ ask.team }}";
    let compile = |data: &str, pairs: &[(&str, &str)]| {
        mds::compile_str_with_deps_opts(
            source,
            None,
            Some(mds::load_vars_str(data).unwrap()),
            answers(pairs),
        )
    };
    let data = r#"{"catalog":{"teams":[{"name":"Core"},{"name":"Build"}]}}"#;
    assert_eq!(
        compile(data, &[("team", "Build")])
            .unwrap()
            .into_markdown()
            .unwrap()
            .trim(),
        "Build"
    );
    let error = compile(data, &[]).unwrap_err();
    let mds::MdsError::Ask { questions, .. } = error else {
        panic!("{error}")
    };
    assert_eq!(
        questions[0].choices,
        mds::AskChoices::List(vec!["Core".into(), "Build".into()])
    );
    for bad in [
        r#"{"catalog":{"teams":[{"name":42}]}}"#,
        r#"{"catalog":{"teams":[{"name":"Core"},{"name":"Core"}]}}"#,
    ] {
        assert!(compile(bad, &[])
            .unwrap_err()
            .to_string()
            .contains("distinct text"));
    }
    let error = check_str("---\nask: {team: {from: catalog.teams}}\n---\nBody").unwrap_err();
    assert!(error.to_string().contains("unknown data entry `catalog`"));
}

#[test]
fn an_answer_must_have_one_to_200_characters_on_one_line() {
    let source = "---\nask: {note: text}\n---\n{{ ask.note }}";
    for bad in [
        "",
        "one\ntwo",
        "one\rtwo",
        "one\ttwo",
        "one\u{2028}two",
        &"é".repeat(201),
    ] {
        assert_eq!(
            render(source, &[("note", bad)])
                .unwrap_err()
                .serialize()
                .code,
            "mds::ask"
        );
    }
    let full = "é".repeat(200);
    assert_eq!(render(source, &[("note", &full)]).unwrap().trim(), full);
}

#[test]
fn extends_base_cannot_read_the_answer_object_directly() {
    let files = HashMap::from([
        (
            "main.mds".into(),
            "---\nask: {note: text}\n---\n@extends \"./base.mds\"\n".into(),
        ),
        ("base.mds".into(), "{{ask.note}}\n".into()),
    ]);
    let error = mds::compile_virtual_with_deps_opts(
        files,
        "main.mds",
        None,
        answers(&[("note", "answer")]),
    )
    .unwrap_err();
    assert_eq!(error.serialize().code, "mds::undefined_var");
}

#[test]
fn extends_child_can_print_answers_without_emitting_runtime_headers() {
    let files = HashMap::from([
        ("main.mds".into(), "---\nask: {note: text}\non_fault: no_answer\n---\n@extends \"./base.mds\"\n@block content:\n{{ ask.note }}\n@end\n".into()),
        ("base.mds".into(), "---\ntitle: Keep\n---\n@block content:\nBase\n@end\n".into()),
    ]);
    let result = mds::compile_virtual_with_deps_opts(
        files,
        "main.mds",
        None,
        answers(&[("note", "answer")]),
    )
    .unwrap();
    assert_eq!(
        result.into_markdown().unwrap().trim(),
        "---\ntitle: Keep\n---\nanswer"
    );
}

fn fetch_context(strict: bool) -> mds::FetchContext {
    let policy = mds::NetworkPolicy::new(vec![mds::AllowItem::parse("api.example").unwrap()])
        .unwrap()
        .with_methods(vec![mds::Method::Post])
        .unwrap()
        .with_strict_origins(strict);
    mds::FetchContext::new(policy, mds::RunKey::from_bytes([7; 32]))
}

fn step(
    source: &str,
    input: &[(&str, &str)],
    ctx: &mds::FetchContext,
    state: &mds::FetchState,
) -> Result<mds::Step, mds::MdsError> {
    let fs = mds::VirtualFs::new(HashMap::from([("main.mds".into(), source.into())]));
    mds::compile_step_virtual_fs(fs, "main.mds", None, answers(input), ctx, state)
}

#[test]
fn request_answer_uses_runtime_encoding_and_origin_checks() {
    let source = "---\nask: {name: text}\ndata:\n  send: {url: 'https://api.example/v1/{{ask.name}}', method: POST, headers: {X-Name: '{{ask.name}}'}, body: {name: '{{ask.name}}'}}\n---\n{{send}}";
    let ctx = fetch_context(false);
    let state = mds::FetchState::new();
    for (input, path) in [("a/b?c#d", "/v1/a%2Fb%3Fc%23d"), ("../", "/v1/..%2F")] {
        let mds::Step::Need(requests) = step(source, &[("name", input)], &ctx, &state).unwrap()
        else {
            panic!("missing request")
        };
        let request = &requests[0];
        assert_eq!(request.url().path(), path);
        assert!(request
            .headers()
            .iter()
            .any(|header| header.name() == "X-Name"
                && header.value() == &mds::HeaderValue::Text(input.into())));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(request.body().unwrap()).unwrap(),
            serde_json::json!({"name": input})
        );
    }
    assert!(step(source, &[("name", "..")], &ctx, &state).is_err());
    let err = step(source, &[("name", "yes")], &fetch_context(true), &state).unwrap_err();
    assert_eq!(err.serialize().code, "mds::network_denied");
    assert!(lint_str(source)
        .unwrap()
        .diagnostics
        .iter()
        .any(|d| d.rule == "cross-origin-reference"));
}

#[test]
fn a_request_that_uses_a_derived_answer_waits_for_the_catalog() {
    let source = "---\nask: {name: {from: catalog.items}}\ndata:\n  send: 'https://api.example/v1/{{ask.name}}'\n  catalog: https://api.example/catalog\n---\n{{send}}";
    let ctx = fetch_context(false);
    let empty = mds::FetchState::new();
    let mds::Step::Need(requests) = step(source, &[("name", "first")], &ctx, &empty).unwrap()
    else {
        panic!("missing catalog")
    };
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url().path(), "/catalog");
    let response =
        mds::Response::http(200, Vec::new(), br#"{"items":["first","second"]}"#.to_vec());
    let state = empty.with_response(requests[0].id(), response).unwrap();
    let mds::Step::Need(requests) = step(source, &[("name", "first")], &ctx, &state).unwrap()
    else {
        panic!("missing data request")
    };
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url().path(), "/v1/first");
    let err = step(source, &[("name", "wrong")], &ctx, &state).unwrap_err();
    assert_eq!(err.serialize().code, "mds::ask");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn native_header_inspection_does_not_compile_the_body() {
    let source = "---\r\nask: {note: text}\r\non_fault: no_answer\r\n---\r\n{{not_closed";
    assert!(compile_str(source).is_err());
    let header = mds::inspect_runtime_header(source).unwrap();
    assert!(header.has_ask);
    assert_eq!(header.on_fault, Some(mds::OnFault::NoAnswer));
    assert_eq!(
        mds::inspect_runtime_header("Body").unwrap(),
        mds::RuntimeHeader::default()
    );
    assert!(mds::inspect_runtime_header("---\non_fault: other\n---\nBody").is_err());
}

#[test]
fn imported_okf_page_cannot_declare_runtime_headers() {
    for header in ["ask: {note: text}", "on_fault: no_answer"] {
        let files = HashMap::from([
            (
                "main.mds".into(),
                "@import \"./notes.md\" as notes\n{{notes.body}}\n".into(),
            ),
            (
                "notes.md".into(),
                format!("---\ntype: note\n{header}\n---\nBody\n"),
            ),
        ]);
        let error = compile_virtual(files, "main.mds", None).unwrap_err();
        assert!(error.to_string().contains("entry module"));
    }
}

#[test]
fn message_output_has_no_runtime_header() {
    let source =
        "---\nask: {note: text}\non_fault: no_answer\n---\n@message user:\n{{ask.note}}\n@end\n";
    let messages =
        mds::compile_str_with_deps_opts(source, None, None, answers(&[("note", "answer")]))
            .unwrap()
            .into_messages()
            .unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].content.trim(), "answer");
}

const URL_QUESTIONS: &str = "---\nask: {service: [billing, search], team: {from: catalog.teams}}\ndata:\n  catalog: https://api.example/catalog\n  effect: {url: https://api.example/confirm, method: POST}\n  scoped: 'https://api.example/services/{{ask.service}}'\n---\nBody\n";

fn need_catalog(result: Result<mds::Step, mds::MdsError>, path: &str) -> mds::RequestId {
    let Ok(mds::Step::Need(requests)) = result else {
        panic!("expected one request for {path}, got {result:?}");
    };
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url().path(), path);
    requests[0].id()
}

#[test]
fn a_url_list_is_returned_on_missing_wrong_and_unknown_answers() {
    let ctx = fetch_context(false);
    for (input, reason) in [
        (&[][..], "missing answer for service"),
        (&[("service", "wrong")][..], "invalid answer for service"),
        (
            &[("other", "billing"), ("service", "billing")][..],
            "unknown question",
        ),
    ] {
        let state = mds::FetchState::new();
        let request = need_catalog(step(URL_QUESTIONS, input, &ctx, &state), "/catalog");
        let response = mds::Response::http(200, vec![], br#"{"teams":["Red","Blue"]}"#.to_vec());
        let state = state.with_response(request, response).unwrap();
        let error = step(URL_QUESTIONS, input, &ctx, &state).unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
        let mds::MdsError::Ask { questions, .. } = error else {
            panic!("{error}")
        };
        let names = questions
            .iter()
            .map(|q| q.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["service", "team"]);
        assert_eq!(
            questions[0].choices,
            mds::AskChoices::List(vec!["billing".into(), "search".into()])
        );
        assert_eq!(
            questions[1].choices,
            mds::AskChoices::List(vec!["Red".into(), "Blue".into()])
        );
    }
}

#[test]
fn a_url_list_waits_through_two_request_rounds_without_an_effect() {
    let source = URL_QUESTIONS.replace(
        "catalog: https://api.example/catalog",
        "catalog: 'https://api.example/catalog/{{index.id}}'\n  index: https://api.example/index",
    );
    let ctx = fetch_context(false);
    let state = mds::FetchState::new();
    let request = need_catalog(step(&source, &[], &ctx, &state), "/index");
    let state = state
        .with_response(
            request,
            mds::Response::http(200, vec![], br#"{"id":"v1"}"#.to_vec()),
        )
        .unwrap();
    let request = need_catalog(step(&source, &[], &ctx, &state), "/catalog/v1");
    let state = state
        .with_response(
            request,
            mds::Response::http(200, vec![], br#"{"teams":["Red"]}"#.to_vec()),
        )
        .unwrap();
    let error = step(&source, &[], &ctx, &state).unwrap_err();
    let mds::MdsError::Ask { questions, .. } = error else {
        panic!("{error}")
    };
    assert_eq!(
        questions[1].choices,
        mds::AskChoices::List(vec!["Red".into()])
    );
}

#[test]
fn an_answer_blocked_list_returns_pending_without_a_request() {
    let ctx = fetch_context(false);
    for catalog in ["catalog: 'https://api.example/catalog/{{ask.service}}'", "catalog: 'https://api.example/catalog/{{scoped.id}}/{{index.id}}'\n  index: https://api.example/index"] {
        let source = URL_QUESTIONS.replace("catalog: https://api.example/catalog", catalog);
        let error = step(&source, &[], &ctx, &mds::FetchState::new()).unwrap_err();
        let mds::MdsError::Ask { questions, .. } = error else { panic!("{error}") };
        assert_eq!(questions[1].choices, mds::AskChoices::Pending);
    }
}

#[test]
fn a_list_cannot_require_an_effect_request() {
    let ctx = fetch_context(false);
    let source = URL_QUESTIONS.replace(
        "catalog: https://api.example/catalog",
        "catalog: 'https://api.example/catalog/{{effect.id}}'",
    );
    let state = mds::FetchState::new();
    let result = step(
        &source,
        &[("service", "billing"), ("team", "Red")],
        &ctx,
        &state,
    );
    assert!(
        matches!(result, Err(ref error) if error.to_string().contains("GET or HEAD")),
        "{result:?}"
    );
}
