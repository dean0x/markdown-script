//! What each URL entry sends: the list a host reads before it sends, and the closed list
//! that the core holds each request to.

use std::collections::HashMap;

use mds::{
    list_sends_virtual_fs, AllowItem, CompileOptions, EntrySends, FetchContext, FetchState,
    MdsError, Method, NativeFs, NetworkPolicy, Request, Response, RunKey, Secret, SecretValue,
    SentSource, Step, Value, VirtualFs,
};

fn files(files: &[(&str, &str)]) -> VirtualFs {
    VirtualFs::new(
        files
            .iter()
            .map(|&(key, text)| (key.to_owned(), text.to_owned()))
            .collect::<HashMap<_, _>>(),
    )
}

fn list(sources: &[(&str, &str)]) -> Result<Vec<EntrySends>, MdsError> {
    list_sends_virtual_fs(files(sources), "main.mds", None)
}

fn entry<'a>(list: &'a [EntrySends], name: &str) -> &'a EntrySends {
    list.iter()
        .find(|sends| sends.entry == name)
        .unwrap_or_else(|| panic!("no entry {name} in {list:?}"))
}

fn file(path: &str) -> SentSource {
    SentSource::DataFile { path: path.into() }
}

fn front(module: &str, name: &str) -> SentSource {
    SentSource::Frontmatter {
        module: module.into(),
        name: name.into(),
    }
}

fn assert_sources(sends: &EntrySends, expected: &[SentSource]) {
    for source in expected {
        assert!(sends.sources.contains(source), "{source:?} in {sends:?}");
    }
    assert_eq!(sends.sources.len(), expected.len(), "{sends:?}");
}

/// Every URL entry is listed with its origin, method and declaring file, the entry that
/// waits for another one too. A literal request has no source.
#[test]
fn each_url_entry_is_listed_with_its_origin_method_and_file() {
    let list = list(&[(
        "main.mds",
        "---\ndata:\n  a: https://a.example/a\n  b: https://b.example/{{a.id}}\n---\n{{b}}\n",
    )])
    .unwrap();
    assert_eq!(list.len(), 2);
    let a = entry(&list, "a");
    assert_eq!(a.module, "main.mds");
    assert_eq!(a.origin.to_string(), "https://a.example");
    assert_eq!(a.method, Method::Get);
    assert!(a.secrets.is_empty() && a.sources.is_empty(), "{a:?}");
    let b = entry(&list, "b");
    assert_sources(
        b,
        &[SentSource::UrlEntry {
            module: "main.mds".into(),
            entry: "a".into(),
            origin: a.origin.clone(),
        }],
    );
}

/// A value that reaches a URL through a second name counts with its file, also through a
/// chain of URL entries. Control: the entry that reads no file does not list it.
#[test]
fn a_file_value_counts_through_a_chain_of_entries() {
    let list = list(&[
        ("cfg.json", r#"{"id":"1"}"#),
        (
            "main.mds",
            "---\ndata:\n  second: ./cfg.json\n  a: https://a.example/{{second.id}}\n  b: https://b.example/{{a.id}}\n  c: https://c.example/c\n  d: https://d.example/{{c.id}}\n---\n{{b}}{{d}}\n",
        ),
    ])
    .unwrap();
    assert_sources(entry(&list, "a"), &[file("cfg.json")]);
    let a = SentSource::UrlEntry {
        module: "main.mds".into(),
        entry: "a".into(),
        origin: entry(&list, "a").origin.clone(),
    };
    assert_sources(entry(&list, "b"), &[a, file("cfg.json")]);
    assert_eq!(entry(&list, "d").sources.len(), 1);
}

/// A header, a body, a secret header and a runtime value are all listed. A runtime value
/// that replaces a data entry is a runtime value: its file is not read.
#[test]
fn a_header_a_body_and_a_runtime_value_are_listed() {
    let runtime = HashMap::from([
        ("trace".to_owned(), Value::String("t".into())),
        ("replaced".to_owned(), Value::String("r".into())),
    ]);
    let main = "---\ntrace: front\nregion: eu\ndata:\n  cfg: ./cfg.json\n  replaced: ./other.json\n  p:\n    url: https://a.example/{{region}}\n    method: POST\n    headers:\n      x-trace: '{{trace}}'\n      authorization: {secret: KEY, prefix: 'Bearer '}\n    body:\n      id: '{{cfg.id}}'\n      old: '{{replaced}}'\n---\n{{p}}\n";
    let list = list_sends_virtual_fs(
        files(&[("main.mds", main), ("cfg.json", r#"{"id":"1"}"#)]),
        "main.mds",
        Some(runtime),
    )
    .unwrap();
    let p = entry(&list, "p");
    assert_eq!(p.method, Method::Post);
    assert_eq!(p.secrets, ["KEY"]);
    let runtime = |name: &str| SentSource::RuntimeValue { name: name.into() };
    assert_sources(
        p,
        &[
            front("main.mds", "region"),
            runtime("trace"),
            file("cfg.json"),
            runtime("replaced"),
        ],
    );
}

/// An entry of an imported file names that file and the sources of that file.
#[test]
fn an_imported_file_is_named_with_its_entry() {
    let list = list(&[
        ("sub/key.json", r#"{"id":"1"}"#),
        (
            "sub/lib.mds",
            "---\ntype: mds\nplace: here\ndata:\n  k: ./key.json\n  u: https://a.example/{{k.id}}/{{place}}\n---\n@define f():\n{{u}}\n@end\n",
        ),
        (
            "main.mds",
            "@import \"./sub/lib.mds\" as lib\n{{lib.f()}}\n",
        ),
    ])
    .unwrap();
    let u = entry(&list, "u");
    assert_eq!(u.module, "sub/lib.mds");
    assert_sources(u, &[file("sub/key.json"), front("sub/lib.mds", "place")]);
}

/// A frontmatter value of an `@extends` chain names each file of the chain that declares
/// it, and an entry of the base names the base.
#[test]
fn a_frontmatter_value_of_a_base_names_its_files() {
    let list = list(&[
        (
            "base.mds",
            "---\nregion: eu\nzone: a\ndata:\n  u: https://a.example/{{region}}/{{zone}}\n---\n@block body:\n{{u}}\n@end\n",
        ),
        (
            "main.mds",
            "---\nregion: us\n---\n@extends \"./base.mds\"\n",
        ),
    ])
    .unwrap();
    let u = entry(&list, "u");
    assert_eq!(u.module, "base.mds");
    assert_sources(
        u,
        &[
            front("main.mds", "region"),
            front("base.mds", "region"),
            front("base.mds", "zone"),
        ],
    );
}

/// An answer lists its question, and says if it is free text. A question with a list from
/// data lists that data too: the answer is a copy of one of its values.
#[test]
fn a_question_lists_the_source_of_its_choices() {
    let list = list(&[
        ("names.json", r#"["a"]"#),
        (
            "main.mds",
            "---\ndata:\n  names: ./names.json\n  u: https://a.example/{{ask.free}}\n  v: https://a.example/{{ask.picked}}\n  w: https://a.example/{{ask.listed}}\nask:\n  free: text\n  picked: {from: names}\n  listed: [a, b]\n---\n{{u}}{{v}}{{w}}\n",
        ),
    ])
    .unwrap();
    assert_sources(entry(&list, "u"), &[question("free", true)]);
    assert_sources(
        entry(&list, "v"),
        &[question("picked", false), file("names.json")],
    );
    assert_sources(entry(&list, "w"), &[question("listed", false)]);
}

fn question(name: &str, free: bool) -> SentSource {
    SentSource::Question {
        name: name.into(),
        free,
    }
}

/// A question that changes from a choice list to free text is something new: the record of
/// the list does not cover it, and a closed list with that record refuses the request.
/// Control: the record of the same template covers it.
#[test]
fn a_choice_list_record_does_not_cover_free_text() {
    let template = |rule: &str| {
        format!(
            "---\ndata:\n  u: https://a.example/{{{{ask.q}}}}\nask:\n  q: {rule}\n---\n{{{{u}}}}\n"
        )
    };
    let (listed_form, free_form) = (template("[a, b]"), template("text"));
    let listed_record = listed(&listed_form);
    let free_record = listed(&free_form);
    assert!(listed_record[0].covers(&listed_record[0]));
    assert!(free_record[0].covers(&free_record[0]));
    assert!(!listed_record[0].covers(&free_record[0]));
}

/// A reference that names no source gives no list.
#[test]
fn a_reference_to_no_source_gives_no_list() {
    let error = list(&[(
        "main.mds",
        "---\ndata:\n  u: https://a.example/{{nope}}\n---\n{{u}}\n",
    )])
    .unwrap_err();
    assert!(error.to_string().contains("nope"), "{error}");
}

// ── The closed list ─────────────────────────────────────────────────────────

/// A policy that allows `a.example` and `b.example`, with POST and the secrets `KEY`
/// and `OTHER` for `a.example`.
fn policy() -> NetworkPolicy {
    let origin = |item: &str| AllowItem::parse(item).unwrap().origin();
    let secret = |name: &str, value: &str| {
        let value = SecretValue::new(value.into()).unwrap();
        Secret::new(name, value, origin("a.example")).unwrap()
    };
    let items = ["a.example", "b.example"]
        .map(|item| AllowItem::parse(item).unwrap())
        .to_vec();
    NetworkPolicy::new(items)
        .unwrap()
        .with_methods(vec![Method::Post])
        .unwrap()
        .with_secret(secret("KEY", "k-value"))
        .unwrap()
        .with_secret(secret("OTHER", "o-value"))
        .unwrap()
}

fn step(main: &str, policy: NetworkPolicy, state: &FetchState) -> Result<Step, MdsError> {
    let fs = files(&[
        ("main.mds", main),
        ("cfg.json", r#"{"id":"1"}"#),
        ("private.json", r#"{"id":"2"}"#),
    ]);
    let ctx = FetchContext::new(policy, RunKey::from_bytes([7; 32]));
    mds::compile_step_virtual_fs(fs, "main.mds", None, CompileOptions::default(), &ctx, state)
}

fn need(step: Result<Step, MdsError>) -> Vec<Request> {
    match step {
        Ok(Step::Need(requests)) => requests,
        other => panic!("expected requests, got {other:?}"),
    }
}

/// The refusal of a request that the closed list does not permit.
fn assert_not_listed(result: Result<Step, MdsError>, reason: &str) {
    let error = match result {
        Err(error) => error.serialize(),
        Ok(step) => panic!("expected a refusal, got {step:?}"),
    };
    assert_eq!(error.code, "mds::network_denied", "{error:?}");
    assert!(
        error.message.ends_with(&format!("closed-list: {reason}")),
        "{}",
        error.message
    );
}

const NOT_LISTED: &str = "the request is not in the closed list";
const REDIRECT_NOT_LISTED: &str = "the redirect target is not in the closed list";

fn listed(main: &str) -> Vec<EntrySends> {
    list(&[
        ("main.mds", main),
        ("cfg.json", r#"{"id":"1"}"#),
        ("private.json", r#"{"id":"2"}"#),
    ])
    .unwrap()
}

fn closed(main: &str) -> NetworkPolicy {
    policy().with_closed_list(listed(main))
}

const APPROVED: &str = "---\ndata:\n  cfg: ./cfg.json\n  hidden: ./private.json\n  u:\n    url: https://a.example/{{cfg.id}}\n    headers:\n      authorization: {secret: KEY, prefix: ''}\n---\n{{u}}\n";

/// TP-97 (core part): a template that adds a value, a secret, a method or an entry to
/// what the list permits sends nothing. Control: the listed template needs its request.
#[test]
fn a_request_outside_the_closed_list_is_refused_before_any_send() {
    let empty = FetchState::new();
    assert_eq!(need(step(APPROVED, closed(APPROVED), &empty)).len(), 1);
    let changes = [
        ("{{cfg.id}}", "{{cfg.id}}/{{hidden.id}}"),
        ("secret: KEY", "secret: OTHER"),
        ("    headers:\n", "    method: POST\n    headers:\n"),
        ("a.example", "b.example"),
        ("  u:\n", "  renamed:\n"),
    ];
    for (old, new) in changes {
        let changed = APPROVED.replace(old, new).replace("{{u}}", "x");
        let changed = if new == "b.example" {
            changed.replace(
                "    headers:\n      authorization: {secret: KEY, prefix: ''}\n",
                "",
            )
        } else {
            changed
        };
        assert_not_listed(step(&changed, closed(APPROVED), &empty), NOT_LISTED);
        // Control: the list of the changed template permits it.
        assert_eq!(need(step(&changed, closed(&changed), &empty)).len(), 1);
    }
}

/// One entry outside the list refuses the compile, so no request of it goes out, not
/// even the listed one.
#[test]
fn one_entry_outside_the_list_stops_each_request() {
    let approved = "---\ndata:\n  a: https://a.example/a\n---\n{{a}}\n";
    let both = "---\ndata:\n  a: https://a.example/a\n  b: https://b.example/b\n---\n{{a}}{{b}}\n";
    assert_not_listed(step(both, closed(approved), &FetchState::new()), NOT_LISTED);
    assert_eq!(need(step(both, closed(both), &FetchState::new())).len(), 2);
}

/// A stored answer of a request outside the list is not used.
#[test]
fn a_stored_answer_outside_the_list_is_not_used() {
    let requests = need(step(APPROVED, policy(), &FetchState::new()));
    let state = FetchState::new()
        .with_response(requests[0].id(), Response::http(200, vec![], b"1".to_vec()))
        .unwrap();
    assert_not_listed(
        step(APPROVED, policy().with_closed_list(Vec::new()), &state),
        NOT_LISTED,
    );
    assert!(matches!(
        step(APPROVED, closed(APPROVED), &state),
        Ok(Step::Done(_))
    ));
}

fn redirected(requests: &[Request], location: &str) -> FetchState {
    let answer = Response::http(
        302,
        vec![("location".into(), location.as_bytes().to_vec())],
        Vec::new(),
    );
    FetchState::new()
        .with_response(requests[0].id(), answer)
        .unwrap()
}

/// A redirect to an origin that the list does not record for the entry stops before the
/// send. Controls: the same origin is followed, and so is the other origin once the
/// list records it for the entry.
#[test]
fn a_redirect_to_an_origin_outside_the_list_stops() {
    let approved = "---\ndata:\n  u: https://a.example/a\n---\n{{u}}\n";
    let requests = need(step(approved, closed(approved), &FetchState::new()));
    let same = redirected(&requests, "https://a.example/next");
    assert_eq!(need(step(approved, closed(approved), &same)).len(), 1);

    let other = redirected(&requests, "https://b.example/next");
    assert_not_listed(
        step(approved, closed(approved), &other),
        REDIRECT_NOT_LISTED,
    );
    let mut list = listed(approved);
    let elsewhere = "---\ndata:\n  u: https://b.example/a\n---\n{{u}}\n";
    list.extend(listed(elsewhere));
    let next = need(step(approved, policy().with_closed_list(list), &other));
    assert_eq!(next[0].url().origin().to_string(), "https://b.example");
}

/// Two entries with one request share its answer. The second entry is held to its own
/// record on the redirect chain that the first one followed.
#[test]
fn a_shared_redirect_chain_is_held_to_each_record() {
    let main = "---\ndata:\n  u: https://a.example/a\n  v: https://a.example/a\n---\n{{u}}{{v}}\n";
    let requests = need(step(main, closed(main), &FetchState::new()));
    let state = redirected(&requests, "https://b.example/next");
    let mut list = listed(main);
    let mut also = list[0].clone();
    also.origin = AllowItem::parse("b.example").unwrap().origin();
    list.push(also);
    let policy_u = policy().with_closed_list(list.clone());
    // `u` may follow the redirect, `v` may not: the compile stops before the send.
    assert_not_listed(step(main, policy_u, &state), REDIRECT_NOT_LISTED);
    let mut also = list[1].clone();
    also.origin = AllowItem::parse("b.example").unwrap().origin();
    list.push(also);
    let next = need(step(main, policy().with_closed_list(list.clone()), &state));
    let state = state
        .with_response(next[0].id(), Response::http(200, vec![], b"1".to_vec()))
        .unwrap();
    assert!(matches!(
        step(main, policy().with_closed_list(list.clone()), &state),
        Ok(Step::Done(_))
    ));
    list.pop();
    assert_not_listed(
        step(main, policy().with_closed_list(list), &state),
        REDIRECT_NOT_LISTED,
    );
}

/// A list only narrows: it permits nothing that the allow list refuses, and a second
/// list does not widen the first one. Control: with no list, the request is needed.
#[test]
fn a_closed_list_only_narrows_the_policy() {
    let outside = "---\ndata:\n  u: https://c.example/a\n---\n{{u}}\n";
    let error = step(outside, closed(outside), &FetchState::new()).unwrap_err();
    assert!(error.to_string().contains("allow-list"), "{error}");
    let empty = FetchState::new();
    assert_eq!(need(step(APPROVED, policy(), &empty)).len(), 1);
    let narrowed = closed(APPROVED)
        .with_closed_list(Vec::new())
        .with_closed_list(listed(APPROVED));
    assert_not_listed(step(APPROVED, narrowed, &empty), NOT_LISTED);
}

/// A frontmatter value that another file declares is a new item, also for an entry of a
/// base file. Control: the list of the changed template permits it.
#[test]
fn a_frontmatter_value_of_another_file_is_a_new_item() {
    let base = (
        "base.mds",
        "---\nregion: eu\ndata:\n  u: https://a.example/{{region}}\n---\n@block body:\n{{u}}\n@end\n",
    );
    let plain = "@extends \"./base.mds\"\n";
    let child = "---\nregion: us\n---\n@extends \"./base.mds\"\n";
    let run = |main: &str, list: Vec<EntrySends>| {
        let ctx = FetchContext::new(
            policy().with_imports(true).with_closed_list(list),
            RunKey::from_bytes([7; 32]),
        );
        mds::compile_step_virtual_fs(
            files(&[base, ("main.mds", main)]),
            "main.mds",
            None,
            CompileOptions::default(),
            &ctx,
            &FetchState::new(),
        )
    };
    let approved = list(&[base, ("main.mds", plain)]).unwrap();
    assert_eq!(need(run(plain, approved.clone())).len(), 1);
    assert_not_listed(run(child, approved), NOT_LISTED);
    let changed = list(&[base, ("main.mds", child)]).unwrap();
    assert_eq!(need(run(child, changed)).len(), 1);
}

/// A native list names a file from the project root, never by its place on this
/// computer, and a step compile with that list needs the request.
#[test]
fn a_native_list_names_files_from_the_project_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("pages")).unwrap();
    std::fs::write(root.join(".mdsroot"), "").unwrap();
    std::fs::write(root.join("cfg.json"), r#"{"id":"1"}"#).unwrap();
    let main = root.join("pages").join("main.mds");
    std::fs::write(
        &main,
        "---\ndata:\n  cfg: ../cfg.json\n  u: https://a.example/{{cfg.id}}\n---\n{{u}}\n",
    )
    .unwrap();
    let list = mds::list_sends_native_fs(NativeFs::new(), &main, None).unwrap();
    let u = entry(&list, "u");
    assert_eq!(u.module, "pages/main.mds");
    assert_sources(u, &[file("cfg.json")]);
    let ctx = FetchContext::new(policy().with_closed_list(list), RunKey::from_bytes([7; 32]));
    let step = mds::compile_step_native_fs(
        NativeFs::new(),
        &main,
        None,
        CompileOptions::default(),
        &ctx,
        &FetchState::new(),
    );
    assert_eq!(need(step).len(), 1);
}
