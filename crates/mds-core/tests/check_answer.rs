//! What a host that keeps answers asks the core about one: can a step compile read it,
//! and where does its redirect go. Each case is held to what the compile does with the
//! same answer.
#![cfg(not(target_arch = "wasm32"))]

use std::collections::HashMap;

use mds::{
    compile_step_virtual_fs, list_sends_virtual_fs, AllowItem, BadAnswer, CompileOptions,
    FetchContext, FetchState, NetworkPolicy, Request, Response, RunKey, Secret, SecretValue, Step,
    TransportFailure, VirtualFs,
};

fn page(entry: &str) -> VirtualFs {
    let source = format!("---\ndata:\n  u: {entry}\n---\n@if u:\nx\n@end\n");
    VirtualFs::new(HashMap::from([("main.mds".to_owned(), source)]))
}

fn allow(items: &[&str]) -> Vec<AllowItem> {
    items
        .iter()
        .map(|item| AllowItem::parse(item).unwrap())
        .collect()
}

/// A context with `a.example`, also by http, and `b.example`, and the closed list of
/// the sends of
/// `listed` when there is one.
fn context(listed: Option<&str>) -> FetchContext {
    let secret = Secret::new(
        "KEY",
        SecretValue::new("s3cr3t-value".to_owned()).unwrap(),
        allow(&["a.example"])[0].origin(),
    );
    let mut policy = NetworkPolicy::new(allow(&["a.example", "b.example", "http://a.example:80"]))
        .unwrap()
        .with_secret(secret.unwrap())
        .unwrap();
    if let Some(entry) = listed {
        let list = list_sends_virtual_fs(page(entry), "main.mds", None).unwrap();
        policy = policy.with_closed_list(list);
    }
    FetchContext::new(policy, RunKey::from_bytes([7; 32]))
}

fn step(entry: &str, ctx: &FetchContext, state: &FetchState) -> Result<Step, mds::MdsError> {
    compile_step_virtual_fs(
        page(entry),
        "main.mds",
        None,
        CompileOptions::default(),
        ctx,
        state,
    )
}

fn first_request(entry: &str, ctx: &FetchContext) -> Request {
    match step(entry, ctx, &FetchState::new()).unwrap() {
        Step::Need(mut requests) => requests.remove(0),
        other => panic!("expected a request, got {other:?}"),
    }
}

/// The check of `response`, which agrees with the compile: a compile takes the answer
/// exactly when the check does.
fn checked(entry: &str, ctx: &FetchContext, response: Response) -> Result<(), BadAnswer> {
    let request = first_request(entry, ctx);
    let check = ctx.check_answer(&request, &response);
    let state = FetchState::new()
        .with_response(request.id(), response)
        .unwrap();
    let compile = step(entry, ctx, &state);
    assert_eq!(check.is_ok(), compile.is_ok(), "{check:?} / {compile:?}");
    check
}

fn http(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Response {
    let headers = headers
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.as_bytes().to_vec()))
        .collect();
    Response::http(status, headers, body.to_vec())
}

const JSON: &str = "{url: 'https://a.example/a'}";
const ENVELOPE: &str = "{url: 'https://a.example/a', envelope: true}";

#[test]
fn a_body_that_the_compile_can_not_read_is_refused() {
    let ctx = context(None);
    assert_eq!(checked(JSON, &ctx, http(200, &[], b"{\"a\":1}")), Ok(()));
    assert_eq!(
        checked(JSON, &ctx, http(200, &[], b"{\"a\":")),
        Err(BadAnswer::Body)
    );
    assert_eq!(
        checked(JSON, &ctx, http(200, &[], b"")),
        Err(BadAnswer::Body)
    );
    let text = "{url: 'https://a.example/a', accept: text}";
    assert_eq!(checked(text, &ctx, http(200, &[], b"{")), Ok(()));
    assert_eq!(
        checked(text, &ctx, http(200, &[], &[0xff])),
        Err(BadAnswer::Body)
    );
    // A HEAD answer has no body to read.
    let head = "{url: 'https://a.example/a', method: HEAD, envelope: true}";
    assert_eq!(checked(head, &ctx, http(200, &[], b"{")), Ok(()));
}

#[test]
fn a_status_is_taken_as_the_entry_takes_it() {
    let ctx = context(None);
    for status in [199, 304, 404, 500] {
        assert_eq!(
            checked(JSON, &ctx, http(status, &[], b"1")),
            Err(BadAnswer::Status(status))
        );
    }
    assert_eq!(checked(ENVELOPE, &ctx, http(404, &[], b"1")), Ok(()));
    assert_eq!(
        checked(ENVELOPE, &ctx, http(199, &[], b"1")),
        Err(BadAnswer::Status(199))
    );
    assert_eq!(
        checked(ENVELOPE, &ctx, http(404, &[], b"{")),
        Err(BadAnswer::Body)
    );
    let failed = Response::failed(TransportFailure::Timeout);
    assert_eq!(
        checked(JSON, &ctx, failed),
        Err(BadAnswer::Transport(TransportFailure::Timeout))
    );
    let long = "x".repeat(17 * 1024);
    assert_eq!(
        checked(JSON, &ctx, http(200, &[("x-long", &long)], b"1")),
        Err(BadAnswer::Transport(TransportFailure::HeadersTooLarge))
    );
}

#[test]
fn an_answer_with_the_value_of_a_secret_is_refused() {
    let ctx = context(None);
    assert_eq!(
        checked(JSON, &ctx, http(200, &[], b"\"s3cr3t-value\"")),
        Err(BadAnswer::Secret)
    );
}

#[test]
fn a_redirect_is_taken_only_where_the_compile_follows_it() {
    let open = context(None);
    let closed = context(Some(JSON));
    let to = |location: &str| http(302, &[("location", location)], b"");
    for ctx in [&open, &closed] {
        assert_eq!(checked(JSON, ctx, to("/b")), Ok(()));
        for bad in [
            to("http://a.example:80/b"),
            to("https://c.example/b"),
            http(302, &[], b""),
            http(302, &[("location", "/b"), ("location", "/c")], b""),
        ] {
            assert_eq!(checked(JSON, ctx, bad), Err(BadAnswer::Redirect));
        }
    }
    // The closed list records one origin for the entry.
    assert_eq!(checked(JSON, &open, to("https://b.example/b")), Ok(()));
    assert_eq!(
        checked(JSON, &closed, to("https://b.example/b")),
        Err(BadAnswer::Redirect)
    );

    let request = first_request(JSON, &open);
    let target = |response: &Response| request.redirect_target(response).map(|url| url.to_text());
    assert_eq!(target(&to("/b")).as_deref(), Some("https://a.example/b"));
    assert_eq!(
        target(&to("https://b.example/c")).as_deref(),
        Some("https://b.example/c")
    );
    assert_eq!(target(&http(200, &[("location", "/b")], b"1")), None);
    assert_eq!(target(&http(302, &[], b"")), None);
}

/// A request holds what its entries read, also after two compiles are joined: the
/// forms in which each reads the answer and the sends of each.
#[test]
fn a_joined_request_holds_what_each_entry_reads() {
    let listed = context(Some(JSON));
    assert_eq!(first_request(JSON, &listed).sends().len(), 1);
    assert!(first_request(JSON, &context(None)).sends().is_empty());

    let open = context(None);
    let mut joined = first_request(ENVELOPE, &open);
    assert_eq!(open.check_answer(&joined, &http(404, &[], b"1")), Ok(()));
    let bare = first_request(JSON, &open);
    assert_eq!(joined.id(), bare.id(), "one request");
    assert!(!joined.reads_body_alone() && bare.reads_body_alone());
    joined.join(&bare);
    assert!(joined.reads_body_alone());
    // One form can read an error status: the envelope.
    assert_eq!(open.check_answer(&joined, &http(404, &[], b"1")), Ok(()));
    assert_eq!(
        open.check_answer(&bare, &http(404, &[], b"1")),
        Err(BadAnswer::Status(404))
    );
    // Another request changes nothing.
    let entry = "{url: 'https://a.example/other'}";
    let mut other = first_request(entry, &context(Some(entry)));
    other.join(&first_request(JSON, &listed));
    assert_eq!(other.sends().len(), 1);
}

/// A host builds its policy again and keeps the ID of a request with a secret.
#[test]
fn a_context_with_another_policy_keeps_the_ids() {
    let entry = "{url: 'https://a.example/', headers: {authorization: {secret: KEY, prefix: ''}}}";
    let first = context(None);
    let again = first.with_policy(first.policy().clone());
    let id = |ctx: &FetchContext| first_request(entry, ctx).id();
    assert_eq!(id(&first), id(&again));
    let other = FetchContext::new(first.policy().clone(), RunKey::from_bytes([2; 32]));
    assert_ne!(id(&first), id(&other), "control: the ID does hold the key");
}

/// With entries of both forms, an answer is kept when one form can read it. It is
/// refused, for the reason of the envelope, only when neither can.
#[test]
fn an_answer_is_judged_for_each_form_that_an_entry_reads() {
    let open = context(None);
    let mut joined = first_request(ENVELOPE, &open);
    joined.join(&first_request(JSON, &open));
    let check = |response: Response| open.check_answer(&joined, &response);

    // Two names with one envelope key: only the body alone can be read.
    let twice = [("x-a", "1"), ("x_a", "2")];
    assert_eq!(check(http(200, &twice, b"1")), Ok(()));
    assert_eq!(
        checked(ENVELOPE, &open, http(200, &twice, b"1")),
        Err(BadAnswer::Body)
    );
    // An error status with those headers, and a body that is not JSON: neither can.
    assert_eq!(check(http(404, &twice, b"1")), Err(BadAnswer::Body));
    assert_eq!(check(http(200, &[], b"{")), Err(BadAnswer::Body));
    // A secret in a header is in the envelope and not in the body.
    let echoed = [("x-a", "s3cr3t-value")];
    assert_eq!(check(http(200, &echoed, b"1")), Ok(()));
    assert_eq!(check(http(404, &echoed, b"1")), Err(BadAnswer::Secret));
    assert_eq!(
        check(http(200, &[], b"\"s3cr3t-value\"")),
        Err(BadAnswer::Secret)
    );
}
