//! The deciding mark of a compile result: a condition of the page reads data, or the
//! entry asks a question. The requests that the output used.

use std::collections::HashMap;

use mds::{
    AllowItem, CacheRule, CompileOptions, CompileResult, DeclaredCache, FetchContext, FetchState,
    NetworkPolicy, Response, RunKey, Step, Value, VirtualFs,
};

const DATA: &str = r#"{"ok":true,"name":"a","items":[],"full":[{"ok":true}]}"#;

fn files(main: &str, lib: &str) -> HashMap<String, String> {
    [("main.mds", main), ("lib.mds", lib), ("cfg.json", DATA)]
        .into_iter()
        .map(|(key, text)| (key.to_owned(), text.to_owned()))
        .collect()
}

fn compile(main: &str, lib: &str, runtime: &[(&str, Value)]) -> CompileResult {
    let runtime = runtime
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();
    mds::compile_virtual_with_deps(files(main, lib), "main.mds", Some(runtime))
        .unwrap_or_else(|error| panic!("{main}: {error}"))
}

/// A page with the frontmatter values `yes`, `no` and `list`, the data file `cfg` and
/// `body`.
fn page(body: &str) -> String {
    format!("---\nyes: true\nno: false\nlist: []\ndata:\n  cfg: ./cfg.json\n---\n{body}\n")
}

fn decides(body: &str) -> bool {
    compile(&page(body), "", &[]).decides
}

/// TP-38: a condition on data marks the page, wherever the template hides it. The mark
/// comes from the expression, not from the branch that the output takes.
#[test]
fn a_condition_on_data_marks_the_page() {
    for body in [
        "@if cfg.ok:\nx\n@end",
        "@if !cfg.ok:\nx\n@end",
        "@if cfg.name == \"a\":\nx\n@end",
        // A short circuit skips the data operand.
        "@if no && cfg.ok:\nx\n@end",
        "@if yes || cfg.ok:\nx\n@end",
        // A true `@if` skips its `@elseif`.
        "@if yes:\nx\n@elseif cfg.ok:\ny\n@end",
        // A branch that is not taken holds the condition.
        "@if no:\n@if cfg.ok:\nx\n@end\n@end",
        "@if yes:\nx\n@else:\n@if cfg.ok:\ny\n@end\n@end",
        // A parameter gets data.
        "@define f(x):\n@if x == \"a\":\ny\n@end\n@end\n{{f(cfg.name)}}",
        "@define f(x):\n@if x == \"a\":\ny\n@end\n@end\n@define g(y):\n{{f(y)}}\n@end\n{{g(cfg.name)}}",
        "@define f(x):\n@if x == \"a\":\ny\n@end\n@end\n@if no:\n{{f(cfg.name)}}\n@end",
        // A loop variable over data, also when the list is empty.
        "@for item in cfg.full:\n@if item.ok:\ny\n@end\n@end",
        "@for item in cfg.items:\n@if item:\ny\n@end\n@end",
        // A call in a condition can read data.
        "@define f():\n{{cfg.name}}\n@end\n@if f() == \"a\":\ny\n@end",
        // A define that no call renders, with a condition on a data name.
        "@define unused():\n@if cfg.ok:\ny\n@end\n@end\nz",
    ] {
        assert!(decides(body), "{body}");
    }
}

/// The controls: a condition on a value that is not data does not mark the page, and
/// data that only fills the text does not either.
#[test]
fn a_condition_on_plain_values_does_not_mark_the_page() {
    for body in [
        "{{cfg.name}}",
        "@if yes:\n{{cfg.name}}\n@end",
        "@if no:\nx\n@elseif yes:\ny\n@end",
        "@for item in list:\n@if item:\ny\n@end\n@end\n{{cfg.name}}",
        // The parameter gets a literal, never data.
        "@define f(x):\n@if x == \"a\":\ny\n@end\n@end\n{{f(\"a\")}}{{cfg.name}}",
        // No call gives the parameter a value.
        "@define unused(x):\n@if x:\ny\n@end\n@end\n{{cfg.name}}",
    ] {
        assert!(!decides(body), "{body}");
    }
    let no_data = "---\nflag: true\n---\n@define f():\nok\n@end\n@if flag:\n@if f() == \"ok\":\ny\n@end\n@end\n";
    assert!(!compile(no_data, "", &[]).decides);
}

/// TP-38: a condition on data in an imported file or in a base file marks the page.
#[test]
fn a_condition_in_an_import_or_a_base_marks_the_page() {
    let param = "@define f(x):\n@if x:\ny\n@end\n@end\n";
    let import = |call: &str| page(&format!("@import \"./lib.mds\" as lib\n{call}"));
    assert!(compile(&import("{{lib.f(cfg.ok)}}"), param, &[]).decides);
    assert!(!compile(&import("{{lib.f(\"a\")}}{{cfg.name}}"), param, &[]).decides);

    let own =
        "---\ntype: mds\ndata:\n  own: ./cfg.json\n---\n@define f():\n@if own.ok:\ny\n@end\n@end\n";
    let main = "@import \"./lib.mds\" as lib\n{{lib.f()}}\n";
    assert!(compile(main, own, &[]).decides);

    let base = "---\ndata:\n  cfg: ./cfg.json\n---\n@block body:\n@if cfg.ok:\ny\n@end\n@end\n";
    assert!(compile("@extends \"./lib.mds\"\n", base, &[]).decides);

    let base = "---\ndata:\n  cfg: ./cfg.json\n---\n@block body:\nz\n@end\n";
    let child = "@extends \"./lib.mds\"\n@block body:\n@if cfg.ok:\ny\n@end\n@end\n";
    assert!(compile(child, base, &[]).decides);
    let plain = "@extends \"./lib.mds\"\n@block body:\n{{cfg.name}}\n@end\n";
    assert!(!compile(plain, base, &[]).decides);
}

/// A runtime value that replaces a data entry is data. One that replaces a frontmatter
/// value is not.
#[test]
fn a_runtime_value_that_replaces_data_is_data() {
    let main = page("@if cfg:\nx\n@end");
    let replaced = [("cfg", Value::Boolean(true))];
    assert!(compile(&main, "", &replaced).decides);
    let main = page("@if yes:\n{{cfg.name}}\n@end");
    assert!(!compile(&main, "", &[("yes", Value::Boolean(true))]).decides);
}

/// An entry with `ask:` decides, with no condition. An entry without it does not.
#[test]
fn an_entry_that_asks_decides() {
    let main = "---\nask: {note: text}\n---\n{{ask.note}}\n";
    let options = CompileOptions::default()
        .with_answers(HashMap::from([("note".to_owned(), "n".to_owned())]));
    let result = mds::compile_str_with_deps_opts(main, None, None, options).unwrap();
    assert!(result.decides);
    assert!(!compile("Body\n", "", &[]).decides);
    assert!(result.used_requests.is_empty());
}

/// The mark is not part of the JSON of a result.
#[test]
fn the_mark_and_the_requests_are_not_in_the_json() {
    let result = compile(&page("@if cfg.ok:\nx\n@end"), "", &[]);
    let json = result.clone().to_canonical_json().to_string();
    let serialized = serde_json::to_string(&result).unwrap();
    for text in [json, serialized] {
        assert!(!text.contains("decides"), "{text}");
        assert!(!text.contains("used_requests"), "{text}");
    }
}

fn step(main: &str, state: &FetchState) -> Step {
    let items = vec![AllowItem::parse("a.example").unwrap()];
    let ctx = FetchContext::new(
        NetworkPolicy::new(items).unwrap(),
        RunKey::from_bytes([7; 32]),
    );
    let fs = VirtualFs::new(files(main, ""));
    mds::compile_step_virtual_fs(fs, "main.mds", None, CompileOptions::default(), &ctx, state)
        .unwrap()
}

/// Run `main` to its result, with `answer` for each request.
fn finish(main: &str, answer: impl Fn(&str) -> Response) -> CompileResult {
    let mut state = FetchState::new();
    for _ in 0..8 {
        match step(main, &state) {
            Step::Done(result) => return *result,
            Step::Need(requests) => {
                for request in requests {
                    let response = answer(request.url().path());
                    state = state.with_response(request.id(), response).unwrap();
                }
            }
            other => panic!("unexpected step {other:?}"),
        }
    }
    panic!("the compile did not finish");
}

fn ok(body: &str) -> Response {
    Response::http(200, Vec::new(), body.as_bytes().to_vec())
}

/// Each request that the compile read a response of is used, with what its entries
/// declare: a redirect hop, and a request whose value a short circuit skips.
#[test]
fn the_result_names_each_used_request() {
    let main = "---\nno: false\ndata:\n  u: {url: 'https://a.example/a', cache: 1h}\n  v: {url: 'https://a.example/b', cache: 5m}\n  w: https://a.example/b\n---\n@if no && u:\nx\n@end\n{{v}}{{w}}\n";
    let result = finish(main, |path| match path {
        "/a" => Response::http(
            302,
            vec![("location".into(), b"/next".to_vec())],
            Vec::new(),
        ),
        _ => ok("1"),
    });
    assert!(result.decides);
    let hour = DeclaredCache::new(
        Some(CacheRule::Ttl(std::time::Duration::from_secs(3600))),
        false,
    );
    let minutes = DeclaredCache::new(
        Some(CacheRule::Ttl(std::time::Duration::from_secs(300))),
        true,
    );
    let used: Vec<DeclaredCache> = result.used_requests.iter().map(|used| used.cache).collect();
    assert_eq!(used, [hour, hour, minutes], "{:?}", result.used_requests);
    let mut ids: Vec<String> = result
        .used_requests
        .iter()
        .map(|used| used.id.as_hex())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 3);
}

/// An entry that takes the value of another entry's redirect chain joins its own rule to
/// each request of the chain.
#[test]
fn a_shared_chain_joins_the_rules_of_each_entry() {
    let main = "---\ndata:\n  u: {url: 'https://a.example/a', cache: 1h}\n  v: {url: 'https://a.example/a', cache: 5m}\n---\n{{u}}{{v}}\n";
    let result = finish(main, |path| match path {
        "/a" => Response::http(
            302,
            vec![("location".into(), b"/next".to_vec())],
            Vec::new(),
        ),
        _ => ok("1"),
    });
    let minutes = DeclaredCache::new(
        Some(CacheRule::Ttl(std::time::Duration::from_secs(300))),
        false,
    );
    let used: Vec<DeclaredCache> = result.used_requests.iter().map(|used| used.cache).collect();
    assert_eq!(used, [minutes, minutes]);
}

/// The list of a `@for` decides what the page shows: an empty list hides the text of the
/// loop. So a list that reads data marks the page, as a condition does.
#[test]
fn a_for_list_that_reads_data_marks_the_page() {
    for body in [
        // An empty list hides the text.
        "@for item in cfg.items:\nx\n@end",
        "@for item in cfg.full:\nx\n@end",
        "@for key, value in cfg:\nx\n@end",
        // A call in the list can read data.
        "@for item in slice(cfg.full, 0, 0):\nx\n@end",
        // A parameter gets data.
        "@define f(x):\n@for item in x:\ny\n@end\n@end\n{{f(cfg.items)}}",
        // A branch that is not taken holds the loop.
        "@if no:\n@for item in cfg.items:\nx\n@end\n@end",
        // A define that no call renders, with a loop over a data name.
        "@define unused():\n@for item in cfg.items:\ny\n@end\n@end\nz",
    ] {
        assert!(decides(body), "{body}");
    }
    for body in [
        "@for item in list:\n{{item}}\n@end\n{{cfg.name}}",
        "@define f(x):\n@for item in x:\ny\n@end\n@end\n{{f(list)}}{{cfg.name}}",
        // No call gives the parameter a value.
        "@define unused(x):\n@for item in x:\ny\n@end\n@end\n{{cfg.name}}",
    ] {
        assert!(!decides(body), "{body}");
    }
}

/// A `@for` list that reads data in an imported file or in a base file marks the page.
#[test]
fn a_for_list_in_an_import_or_a_base_marks_the_page() {
    let param = "@define f(x):\n@for item in x:\ny\n@end\n@end\n";
    let import = |call: &str| page(&format!("@import \"./lib.mds\" as lib\n{call}"));
    assert!(compile(&import("{{lib.f(cfg.items)}}"), param, &[]).decides);
    assert!(!compile(&import("{{lib.f(list)}}{{cfg.name}}"), param, &[]).decides);

    let own = "---\ntype: mds\ndata:\n  own: ./cfg.json\n---\n@define f():\n@for item in own.items:\ny\n@end\n@end\n";
    let main = "@import \"./lib.mds\" as lib\n{{lib.f()}}\n";
    assert!(compile(main, own, &[]).decides);

    let base =
        "---\ndata:\n  cfg: ./cfg.json\n---\n@block body:\n@for item in cfg.items:\ny\n@end\n@end\n";
    assert!(compile("@extends \"./lib.mds\"\n", base, &[]).decides);

    let base = "---\ndata:\n  cfg: ./cfg.json\n---\n@block body:\nz\n@end\n";
    let child = "@extends \"./lib.mds\"\n@block body:\n@for item in cfg.items:\ny\n@end\n@end\n";
    assert!(compile(child, base, &[]).decides);
}

/// Compile `main` with `lib` on a known day.
fn compile_on_a_day(main: &str, lib: &str) -> CompileResult {
    let options = CompileOptions::default().with_today("2026-12-28").unwrap();
    let fs = VirtualFs::new(files(main, lib));
    mds::compile_virtual_fs(fs, "main.mds", None, options)
        .unwrap_or_else(|error| panic!("{main}: {error}"))
}

/// Whether the compile of the page with `body` says that it read `today`.
fn read_today(body: &str) -> bool {
    compile_on_a_day(&page(body), "").read_today
}

/// A compile says that it read the built-in `today`, wherever it read it. A condition
/// on `today` alone does not mark the page as deciding.
#[test]
fn a_compile_that_reads_today_says_so() {
    for body in [
        "{{today}}",
        "{{string(today)}}",
        "@if today == date(\"2026-12-28\"):\nx\n@end",
        "@define f():\n{{today}}\n@end\n{{f()}}",
    ] {
        assert!(read_today(body), "{body}");
    }
    let condition = page("@if today == date(\"2026-12-28\"):\nx\n@end");
    assert!(!compile_on_a_day(&condition, "").decides);
}

/// The mark comes from the evaluator, not from the text of the template. A variable with
/// the name `today` is not the built-in day.
#[test]
fn a_compile_that_takes_no_day_does_not_say_so() {
    for body in [
        "today is a word",
        "{{cfg.name}}",
        // A branch that is not taken takes no day.
        "@if no:\n{{today}}\n@end",
        // A define that no call renders.
        "@define unused():\n{{today}}\n@end\nz",
        "@for today in cfg.full:\n{{today.ok}}\n@end",
        "@define f(today):\n{{today}}\n@end\n{{f(\"x\")}}",
    ] {
        assert!(!read_today(body), "{body}");
    }
    let own = "---\ntoday: mine\n---\n{{today}}\n";
    assert!(!compile_on_a_day(own, "").read_today);
}

/// A day that an imported file reads is read by the page.
#[test]
fn a_day_read_in_an_import_counts() {
    let lib = "@define f():\n{{today}}\n@end\n";
    let main = page("@import \"./lib.mds\" as lib\n{{lib.f()}}");
    assert!(compile_on_a_day(&main, lib).read_today);
}
