//! What each URL entry sends: the list a host reads before it sends, and the closed list
//! that the core holds each request to.

use std::collections::HashMap;

use mds::{
    list_sends_virtual_fs, AllowItem, CompileOptions, EntrySends, FetchContext, FetchState,
    FixedText, MdsError, Method, NativeFs, NetworkPolicy, Opening, Request, Response, RunKey,
    Secret, SecretValue, SentSource, Step, Value, VirtualFs,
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

/// A page that asks `q` with the rules `ask` and whose entry `e` puts the answer in its
/// address. `u` gives the choices.
fn picking(ask: &str) -> String {
    format!(
        "---\ndata:\n  u: https://a.example/u\n  e: https://b.example/e/{{{{ask.q}}}}\nask:\n  \
         q: {ask}\n---\n{{{{e}}}}\n"
    )
}

/// The hash of the value sources of the entry `name` of `main`.
fn value_sources(main: &str, name: &str) -> Option<[u8; 32]> {
    let list = listed(main);
    entry(&list, name)
        .fixed_text
        .expect("the list gives the hashes")
        .value_sources
}

/// The `from:` path as it is written and `each:` are fixed text of the request that uses
/// the answer: a change of them is covered by no earlier record. The other parts keep
/// their hashes.
#[test]
fn the_choices_of_a_question_are_part_of_the_fixed_text() {
    let changes = [
        ("{from: u.names}", "{from: u.tokens}"),
        ("{from: u.names}", "{from: u.names.more}"),
        ("{from: u.names}", "{from: u}"),
        ("{from: u.names}", "{from: u.names, each: id}"),
        ("{from: u.names, each: id}", "{from: u.names, each: key}"),
    ];
    for (old, new) in changes {
        let (old, new) = (picking(old), picking(new));
        let (before, after) = (listed(&old), listed(&new));
        let (one, two) = (entry(&before, "e"), entry(&after, "e"));
        assert!(one.covers(one) && two.covers(two), "{new}");
        assert!(!one.covers(two) && !two.covers(one), "{new}");
        assert_ne!(value_sources(&old, "e"), value_sources(&new, "e"), "{new}");
        let (one, two) = (one.fixed_text.unwrap(), two.fixed_text.unwrap());
        assert_eq!(
            [one.address, one.query, one.headers, one.body],
            [two.address, two.query, two.headers, two.body],
            "{new}"
        );
        assert_eq!(entry(&before, "u"), entry(&after, "u"), "{new}");
    }
}

/// A change of the layout of the YAML keeps the hash. A request that uses no question and
/// no two data entries has none.
#[test]
fn only_what_the_request_uses_gives_a_hash() {
    let form = picking("{from: u.names, each: id}");
    let layout = change(
        &form,
        "  q: {from: u.names, each: id}\n",
        "  q: # a comment\n\n    each:   'id'\n    from: \"u.names\"\n",
    );
    assert!(value_sources(&form, "e").is_some());
    assert_eq!(value_sources(&form, "e"), value_sources(&layout, "e"));
    assert_eq!(listed(&form), listed(&layout));

    assert_eq!(value_sources(&form, "u"), None);
    assert_eq!(listed(&picking("[a, b]")), listed(&picking("[c]")));
    // A question that the page declares and the request does not use.
    let unused = |ask: &str| {
        format!(
            "---\ndata:\n  u: https://a.example/u\n  e: https://b.example/e\nask:\n  q: {ask}\n\
             ---\n{{{{e}}}}\n"
        )
    };
    assert_eq!(value_sources(&unused("{from: u.names}"), "e"), None);
    assert_eq!(
        listed(&unused("{from: u.names}")),
        listed(&unused("{from: u.tokens}"))
    );
}

/// A request that takes a value from an entry with the answer has no hash of its own: the
/// record of that entry has it, and asks.
#[test]
fn an_entry_that_takes_a_value_leaves_the_choices_to_the_entry_that_uses_them() {
    let chain = |from: &str| {
        format!(
            "---\ndata:\n  u: https://a.example/u\n  v: https://b.example/v/{{{{ask.q}}}}\n  \
             e: https://c.example/e/{{{{v.x}}}}\nask:\n  q: {{from: {from}}}\n---\n{{{{e}}}}\n"
        )
    };
    let (before, after) = (listed(&chain("u.names")), listed(&chain("u.tokens")));
    assert!(!entry(&before, "v").covers(entry(&after, "v")));
    assert_eq!(entry(&before, "e"), entry(&after, "e"));
    assert_eq!(value_sources(&chain("u.names"), "e"), None);
}

/// Each question that the request uses counts once, in the order of the names, and texts
/// that join to the same string give other hashes.
#[test]
fn the_questions_of_a_request_are_hashed_by_name_each_once() {
    let two = |url: &str, ask: &str| {
        format!(
            "---\ndata:\n  u: https://a.example/u\n  uu: https://a.example/uu\n  \
             e: https://b.example/e/{url}\nask:\n  {ask}\n---\n{{{{e}}}}\n"
        )
    };
    let both = "a: {from: u.x}\n  b: {from: u.y}";
    let base = value_sources(&two("{{ask.a}}/{{ask.b}}", both), "e").unwrap();
    for url in ["{{ask.b}}/{{ask.a}}", "{{ask.b}}/{{ask.a}}/{{ask.b}}"] {
        assert_eq!(value_sources(&two(url, both), "e"), Some(base), "{url}");
    }
    assert_ne!(value_sources(&two("{{ask.a}}", both), "e"), Some(base));
    let one = |name: &str, rule: &str| {
        value_sources(
            &two(&format!("{{{{ask.{name}}}}}"), &format!("{name}: {rule}")),
            "e",
        )
    };
    let pairs = [
        (("qu", "{from: u}"), ("q", "{from: uu}")),
        (("q", "{from: u.ab}"), ("q", "{from: u.a, each: b}")),
        (
            ("q", "{from: u.a, each: bc}"),
            ("q", "{from: u.ab, each: c}"),
        ),
    ];
    for ((name, rule), (other, form)) in pairs {
        assert_ne!(one(name, rule), one(other, form), "{rule} {form}");
    }
}

/// A page with the data entries `data` and the entry `u`, whose address takes `url`.
fn reading(data: &str, url: &str) -> String {
    format!("---\ndata:\n{data}  u: 'https://a.example/{url}'\n---\n{{{{u}}}}\n")
}

/// The record of `u` of one of the two pages does not cover that of the other one.
#[track_caller]
fn each_asks(old: &str, new: &str) {
    let (before, after) = (listed(old), listed(new));
    let (one, two) = (entry(&before, "u"), entry(&after, "u"));
    assert!(one.covers(one) && two.covers(two), "{new}");
    assert!(!one.covers(two) && !two.covers(one), "{old}{new}");
}

/// Two data entries `n` and `m` with these sources.
fn pair(n: &str, m: &str) -> String {
    format!("  n: {n}\n  m: {m}\n")
}

const CFG: &str = "./cfg.json";
const OWN: &str = "./private.json";

/// Which file each value comes from is fixed text of a request: the same files in another
/// place ask again.
#[test]
fn another_source_of_one_value_is_covered_by_no_earlier_record() {
    let url = "{{n.id}}/{{m.id}}";
    let changes = [
        (pair(CFG, OWN), pair(OWN, CFG)),
        (pair(CFG, OWN), pair(CFG, CFG)),
    ];
    for (old, new) in changes {
        each_asks(&reading(&old, url), &reading(&new, url));
    }
    let chain = |n: &str| {
        let data = format!("{}  v: 'https://b.example/{{{{m.id}}}}'\n", pair(n, OWN));
        reading(&data, "{{n.id}}/{{v.id}}")
    };
    each_asks(&chain(CFG), &chain(OWN));
}

/// An address entry that becomes a file gives another value, also when the request took a
/// value of that file before, through the address entry.
#[test]
fn an_address_entry_that_becomes_a_file_is_another_source() {
    let through = "https://b.example/{{n.id}}";
    let direct = |v: &str| reading(&format!("  n: {CFG}\n  v: '{v}'\n"), "{{v.id}}");
    each_asks(&direct(through), &direct(CFG));
    let chosen = |v: &str| {
        format!(
            "---\ndata:\n  n: {CFG}\n  v: '{v}'\n  u: 'https://a.example/{{{{ask.q}}}}'\nask:\n  \
             q: {{from: v.id}}\n---\n{{{{u}}}}\n"
        )
    };
    each_asks(&chosen(through), &chosen(CFG));
}

/// A question with `from:` uses its data entry, so the source of that entry counts too.
#[test]
fn the_source_of_the_entry_of_a_question_counts() {
    let page = |n: &str, m: &str| {
        let data = pair(n, m);
        format!(
            "---\ndata:\n{data}  u: 'https://a.example/{{{{ask.q}}}}/{{{{m.id}}}}'\nask:\n  \
             q: {{from: n.id}}\n---\n{{{{u}}}}\n"
        )
    };
    each_asks(&page(CFG, OWN), &page(OWN, CFG));
}

/// The content of a written list can change, but a list that comes from data is another
/// kind of source.
#[test]
fn a_written_list_is_a_source_and_its_content_is_not() {
    let (first, second) = (picking("[a, b]"), picking("[c]"));
    assert!(value_sources(&first, "e").is_some());
    assert_eq!(value_sources(&first, "e"), value_sources(&second, "e"));
    let from = picking("{from: u.names}");
    assert!(value_sources(&from, "e").is_some());
    assert_ne!(value_sources(&from, "e"), value_sources(&first, "e"));
    assert_eq!(value_sources(&picking("text"), "e"), None);
}

/// A request that refers to no file itself has no hash: the entry that it takes a value
/// from has its own record. One file counts once. A comment or a space changes no hash.
#[test]
fn only_a_file_that_the_request_refers_to_is_a_source() {
    let through = format!("  n: {CFG}\n  v: 'https://b.example/{{{{n.id}}}}'\n");
    let through = reading(&through, "{{v.id}}");
    assert_eq!(value_sources(&through, "u"), None);
    let one = |url: &str| value_sources(&reading(&format!("  n: {CFG}\n"), url), "u");
    assert!(one("{{n.id}}").is_some());
    assert_eq!(one("{{n.id}}"), one("{{n.id}}/{{n.id}}"));
    assert_eq!(one("{{n.id}}"), value_sources(&through, "v"));

    let url = "{{n.id}}/{{m.id}}";
    let form = reading(&pair(CFG, OWN), url);
    let layout = change(
        &form,
        "  n: ./cfg.json\n",
        "  # a comment\n\n  n:    './cfg.json'\n",
    );
    assert!(value_sources(&form, "u").is_some());
    assert_eq!(value_sources(&form, "u"), value_sources(&layout, "u"));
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

/// A request with fixed text in each part of it.
const FIXED: &str = "---
data:
  cfg: ./cfg.json
  u:
    url: https://a.example/path/{{cfg.id}}?q=fixed&r={{cfg.id}}
    method: POST
    headers:
      x-name: value {{cfg.id}}
      authorization: {secret: KEY, prefix: 'Bearer '}
    body:
      k: text
      list: [1, true, null]
---
{{u}}
";

/// One change of the fixed text in each part of [`FIXED`].
const FIXED_TEXT_CHANGES: [(&str, &str); 9] = [
    ("/path/", "/other/"),
    ("q=fixed", "q=other"),
    ("x-name:", "x-other:"),
    ("value {{", "worth {{"),
    ("'Bearer '", "'Token '"),
    ("k: text", "k: word"),
    ("k: text", "j: text"),
    ("[1, true, null]", "[1, false, null]"),
    ("r={{cfg.id}}", "r=1&s={{cfg.id}}"),
];

/// `text` with its one `old` replaced by `new`.
fn change(text: &str, old: &str, new: &str) -> String {
    assert_eq!(text.matches(old).count(), 1, "{old}");
    text.replace(old, new)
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

/// A template that adds a value, a secret, a method or an entry to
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
    // A hop keeps the fixed text of its entry, so a record of other text for the other
    // origin does not permit it.
    let elsewhere = "---\ndata:\n  u: https://b.example/a\n---\n{{u}}\n";
    let other_text = [list.clone(), listed(elsewhere)].concat();
    assert_not_listed(
        step(approved, policy().with_closed_list(other_text), &other),
        REDIRECT_NOT_LISTED,
    );
    let mut also = list[0].clone();
    also.origin = AllowItem::parse("b.example").unwrap().origin();
    list.push(also);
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

/// The closed list alone, with no check of the host before it, stops a request whose
/// fixed text is not the text of the list: nothing of it is needed. Control: the list of
/// the changed template permits it.
#[test]
fn a_closed_list_stops_a_request_with_other_fixed_text() {
    let empty = FetchState::new();
    for (old, new) in FIXED_TEXT_CHANGES {
        let changed = change(FIXED, old, new);
        assert_not_listed(step(&changed, closed(FIXED), &empty), NOT_LISTED);
        assert_eq!(need(step(&changed, closed(&changed), &empty)).len(), 1);
    }
}

/// The parts of the fixed text of `u` in `main`: address, query, headers, body.
fn parts(main: &str) -> [[u8; 32]; 4] {
    let list = listed(main);
    let fixed = entry(&list, "u")
        .fixed_text
        .expect("the list gives the hashes");
    [fixed.address, fixed.query, fixed.headers, fixed.body]
}

/// The parts of `changed` that are not those of `main`.
fn changed_parts(main: &str, changed: &str) -> Vec<&'static str> {
    let names = ["address", "query", "headers", "body"];
    let pairs = parts(main).into_iter().zip(parts(changed));
    names
        .into_iter()
        .zip(pairs)
        .filter_map(|(name, (old, new))| (old != new).then_some(name))
        .collect()
}

/// Each part has its own hash, over the text as it is written, so a change of a part
/// changes that hash alone, and a reference that moves is a change too.
#[test]
fn each_part_of_the_fixed_text_has_its_own_hash() {
    let expected: [&[&str]; 9] = [
        &["address"],
        &["query"],
        &["headers"],
        &["headers"],
        &["headers"],
        &["body"],
        &["body"],
        &["body"],
        &["query"],
    ];
    for ((old, new), parts) in FIXED_TEXT_CHANGES.into_iter().zip(expected) {
        assert_eq!(
            changed_parts(FIXED, &change(FIXED, old, new)),
            parts,
            "{new}"
        );
    }
    let others: [(&str, &str, &[&str]); 5] = [
        ("secret: KEY", "secret: OTHER", &["headers"]),
        ("path/{{cfg.id}}?", "path{{cfg.id}}/?", &["address"]),
        ("/{{cfg.id}}?q", "/x?q", &["address"]),
        ("?q=fixed&r={{cfg.id}}", "", &["query"]),
        (
            "    body:\n      k: text\n      list: [1, true, null]\n",
            "",
            &["body"],
        ),
    ];
    for (old, new, parts) in others {
        assert_eq!(
            changed_parts(FIXED, &change(FIXED, old, new)),
            parts,
            "{new}"
        );
    }
}

/// A change of prose, of a value rule, of the layout of the YAML or of an entry that
/// sends nothing keeps each hash. Control: the list of the request has the hashes.
#[test]
fn a_change_that_is_not_in_the_request_keeps_the_hashes() {
    let changes = [
        ("{{u}}\n", "Other prose {{u}}\n"),
        ("    method: POST\n", "    method: POST\n    accept: text\n"),
        (
            "    method: POST\n",
            "    method: POST\n    envelope: true\n",
        ),
        ("    method: POST\n", "    method: POST # a comment\n\n"),
        ("k: text", "k:    \"text\""),
        ("[1, true, null]", "[ 1,  true,  null ]"),
        (
            "  cfg: ./cfg.json\n",
            "  cfg: ./cfg.json\n  more: ./private.json\n",
        ),
    ];
    for (old, new) in changes {
        let changed = change(FIXED, old, new);
        assert_eq!(changed_parts(FIXED, &changed), [""; 0], "{new}");
        assert_eq!(listed(FIXED), listed(&changed), "{new}");
        assert_eq!(
            need(step(&changed, closed(FIXED), &FetchState::new())).len(),
            1
        );
    }
    let get = "---\ndata:\n  u: {url: 'https://a.example/a', cache: 1h}\n---\n{{u}}\n";
    assert_eq!(
        changed_parts(get, &change(get, "cache: 1h", "cache: 2h")),
        [""; 0]
    );
}

/// Two requests whose texts join to the same string give other hashes.
#[test]
fn texts_that_join_alike_give_other_hashes() {
    let post = |rest: &str| {
        format!(
            "---\ndata:\n  u:\n    url: https://a.example/a\n    method: POST\n{rest}---\n{{{{u}}}}\n"
        )
    };
    let pairs = [
        ("    headers: {a: bc}\n", "    headers: {ab: c}\n"),
        ("    headers: {a: b, c: d}\n", "    headers: {a: bcd}\n"),
        ("    body: {a: [b, c]}\n", "    body: {a: [bc]}\n"),
        ("    body: {a: [x, [y]]}\n", "    body: {a: [[x], y]}\n"),
        ("    body: {a: {b: c}}\n", "    body: {a: {}, b: c}\n"),
        ("    body: {a: '1'}\n", "    body: {a: 1}\n"),
        ("    body: {a: 'true'}\n", "    body: {a: true}\n"),
        ("    body: {a: ''}\n", "    body: {a: null}\n"),
        ("    body: 'x'\n", "    body: {x: null}\n"),
        ("    body: ''\n", ""),
        ("    headers: {a: ''}\n", ""),
    ];
    for (one, other) in pairs {
        assert_ne!(parts(&post(one)), parts(&post(other)), "{one} {other}");
    }
    let secret = |name: &str, prefix: &str| {
        post(&format!(
            "    headers:\n      authorization: {{secret: {name}, prefix: '{prefix}'}}\n"
        ))
    };
    assert_ne!(parts(&secret("KEY", "ab")), parts(&secret("bKEY", "a")));
}

/// A record with hashes covers only the same hashes. A record with none, as a host
/// makes it with `EntrySends::new`, covers each fixed text. The hashes are no text.
#[test]
fn a_record_with_hashes_covers_only_its_own_text() {
    let changed = change(FIXED, "q=fixed", "q=other");
    let (list, other) = (listed(FIXED), listed(&changed));
    let (one, two) = (entry(&list, "u"), entry(&other, "u"));
    assert!(one.covers(one));
    assert!(!one.covers(two) && !two.covers(one));
    let mut any = one.clone();
    any.fixed_text = None;
    assert!(any.covers(one) && any.covers(two));
    assert!(!one.covers(&any), "a record with hashes needs hashes");
    let kept = one.fixed_text.unwrap();
    let again = EntrySends::new("main.mds", "u", one.origin.clone(), Method::Post).with_fixed_text(
        FixedText::new(kept.address, kept.query, kept.headers, kept.body)
            .with_value_sources(kept.value_sources.unwrap()),
    );
    assert_eq!(again.fixed_text, one.fixed_text);
    assert!(!format!("{one:?}").contains("q=fixed"), "{one:?}");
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

/// `u` and `w` send the headers `u` and `w`, `v` takes a value of `u`, and `e` takes one
/// of `v` and one of `w`.
fn chain(u: &str, w: &str) -> String {
    format!(
        "---\ndata:\n  u: {{url: 'https://a.example/u'{u}}}\n  w: {{url: \
         'https://a.example/w'{w}}}\n  v: {{url: 'https://b.example/v?i={{{{u.id}}}}'}}\n  e: \
         {{url: 'https://b.example/e?i={{{{v.id}}}}&j={{{{w.id}}}}'}}\n---\n{{{{e}}}}\n"
    )
}

const BY_KEY: &str = ", headers: {x-key: {secret: KEY, prefix: ''}}";
const BY_OTHER: &str = ", headers: {x-key: {secret: OTHER, prefix: ''}}";

/// A yes for a request with no secret does not cover it once a secret opens a value of
/// it, also through another entry. The closed list stops it: a yes for the entries that
/// send the secrets is not enough. A yes with the secret still covers the request with
/// none.
#[test]
fn a_value_that_a_new_secret_opens_is_not_covered() {
    let plain = listed(&chain("", ""));
    let keyed = listed(&chain(BY_KEY, BY_OTHER));
    for name in ["v", "e"] {
        let (before, now) = (entry(&plain, name), entry(&keyed, name));
        assert!(!before.covers(now), "{name}");
        assert!(now.covers(before), "{name}");
    }
    let senders_only: Vec<EntrySends> = [(&keyed, "u"), (&keyed, "w"), (&plain, "v")]
        .into_iter()
        .chain([(&plain, "e")])
        .map(|(list, name)| entry(list, name).clone())
        .collect();
    let main = chain(BY_KEY, BY_OTHER);
    assert_not_listed(
        step(
            &main,
            policy().with_closed_list(senders_only),
            &FetchState::new(),
        ),
        NOT_LISTED,
    );
    assert_eq!(
        need(step(&main, closed(&main), &FetchState::new())).len(),
        2
    );
}

/// `u` sends `KEY`, `v` sends the headers `v`, and `e` takes a value of each.
fn two_sources(v: &str) -> String {
    format!(
        "---\ndata:\n  u: {{url: 'https://a.example/u'{BY_KEY}}}\n  v: {{url: \
         'https://a.example/v'{v}}}\n  e: {{url: \
         'https://b.example/e?i={{{{u.id}}}}&j={{{{v.id}}}}'}}\n---\n{{{{e}}}}\n"
    )
}

/// A yes names which entry opens a value with which secret: a second source of a request
/// that gets the same secret is not covered, also not by the closed list.
#[test]
fn a_second_source_with_the_same_secret_is_not_covered() {
    let before = listed(&two_sources(""));
    let now = listed(&two_sources(BY_KEY));
    assert!(!entry(&before, "e").covers(entry(&now, "e")));
    assert!(entry(&now, "e").covers(entry(&before, "e")));
    let old_e: Vec<EntrySends> = [(&now, "u"), (&now, "v"), (&before, "e")]
        .map(|(list, name)| entry(list, name).clone())
        .into();
    let main = two_sources(BY_KEY);
    assert_not_listed(
        step(&main, policy().with_closed_list(old_e), &FetchState::new()),
        NOT_LISTED,
    );
    assert_eq!(
        need(step(&main, closed(&main), &FetchState::new())).len(),
        2
    );
}

/// The pairs of an entry and a secret are sorted and each once, and only those of the
/// entries that a request takes a value from: its own secrets are in `secrets`.
#[test]
fn a_record_names_the_secrets_that_open_its_values() {
    let list = listed(&chain(BY_OTHER, BY_KEY));
    let opened_by = |name: &str| entry(&list, name).opened_by.clone();
    let pair = |name: &str, secret: &str| Opening::new(&entry(&list, name).module, name, secret);
    assert_eq!(opened_by("e"), [pair("u", "OTHER"), pair("w", "KEY")]);
    assert_eq!(opened_by("v"), [pair("u", "OTHER")]);
    for name in ["u", "w"] {
        assert!(opened_by(name).is_empty(), "{name}");
    }
    let twice = listed(&chain(BY_KEY, BY_KEY));
    assert_eq!(
        entry(&twice, "e").opened_by,
        [pair("u", "KEY"), pair("w", "KEY")]
    );
}
