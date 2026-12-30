//! The conditional send: `If-None-Match` from an `etag` that the host kept, and the "not
//! modified" result. Every listener is a thread on `127.0.0.1:0` in this process.

mod common;

use std::time::Instant;

use common::{
    answer, effect_policy, entry, failure, http, policy, request, soon, Reply, Scripted, Seen,
    Server,
};
use mds::{Method, Request, Response, TransportFailure};
use mds_fetch::{Conditional, Fetcher, NotModified};

/// The body of the 200 answers.
const OK: &[u8] = b"{\"n\": 1}";

/// The longest `etag` that goes into a header.
const MAX_ETAG: usize = 1024;

/// A listener that gives `status` with the header lines `headers` and `body` to each
/// request.
fn server(status: &str, headers: &str, body: &[u8]) -> Server {
    Server::start(Reply::bytes(answer(status, headers, body)))
}

fn not_modified_server() -> Server {
    server(
        "304 Not Modified",
        "Cache-Control: max-age=60\r\nETag: \"v2\"\r\nX-Other: kept-back\r\n",
        b"",
    )
}

/// The one request of an entry to `server` with the extra request map `fields`, and the
/// sender of the same policy.
fn get(server: &Server, fields: &str) -> (Request, Fetcher) {
    let origin = format!("http://127.0.0.1:{}", server.port());
    let policy = policy(&[&origin]);
    let request = request(&entry(&format!("url: '{origin}/x'{fields}")), &policy);
    (request, Fetcher::new(policy, &[]).unwrap())
}

/// The values of each `if-none-match` line of the request heads.
fn conditions(seen: &Seen) -> Vec<String> {
    seen.heads
        .iter()
        .flat_map(|head| head.lines())
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case("if-none-match"))
        .map(|(_, value)| value.trim().to_owned())
        .collect()
}

fn response(result: Conditional) -> Response {
    match result {
        Conditional::Response(response) => response,
        other => panic!("expected a response, got {other:?}"),
    }
}

fn not_modified(result: Conditional) -> NotModified {
    match result {
        Conditional::NotModified(kept) => kept,
        other => panic!("expected not modified, got {other:?}"),
    }
}

/// One request goes out with the kept `etag`, and a 304 gives "not modified" with the
/// cache rule and the new `etag` of the server.
#[test]
fn a_304_to_a_conditional_send_is_not_modified() {
    for method in ["", ", method: HEAD, envelope: true"] {
        let server = not_modified_server();
        let (request, fetcher) = get(&server, method);
        let kept = not_modified(fetcher.send_conditional(&request, b"\"v1\"", soon()));
        assert_eq!(kept.cache_control(), [b"max-age=60".to_vec()], "{method}");
        assert_eq!(kept.etag(), Some(b"\"v2\"".as_slice()), "{method}");
        let seen = server.stop();
        assert_eq!(seen.connections, 1, "{method}");
        assert_eq!(seen.heads.len(), 1, "{method}");
        assert_eq!(conditions(&seen), ["\"v1\""], "{method}");
    }
}

/// "Not modified" gives only well-formed values, and its `Debug` shows none of them.
#[test]
fn not_modified_shows_no_value_and_keeps_no_bad_etag() {
    let server = server(
        "304 Not Modified",
        "Cache-Control: private\r\nCache-Control: max-age=5\r\nETag: bad tag\r\n",
        b"",
    );
    let (request, fetcher) = get(&server, "");
    let result = fetcher.send_conditional(&request, b"\"v1\"", soon());
    let shown = format!("{result:?}");
    assert!(shown.contains("NotModified"), "{shown}");
    assert!(!shown.contains("private"), "{shown}");
    let kept = not_modified(result);
    assert_eq!(
        kept.cache_control(),
        [b"private".to_vec(), b"max-age=5".to_vec()]
    );
    assert_eq!(kept.etag(), None);
    server.stop();

    let server = not_modified_server();
    let (request, fetcher) = get(&server, "");
    let shown = format!(
        "{:?}",
        fetcher.send_conditional(&request, b"\"v1\"", soon())
    );
    for value in ["v1", "v2", "max-age", "kept-back"] {
        assert!(!shown.contains(value), "{shown}");
    }
    server.stop();
}

#[test]
fn a_200_to_a_conditional_send_gives_the_new_body() {
    let server = server("200 OK", "ETag: \"v2\"\r\n", OK);
    let (request, fetcher) = get(&server, "");
    let response = response(fetcher.send_conditional(&request, b"\"v1\"", soon()));
    assert_eq!(http(&response), Some((200, OK)));
    assert_eq!(conditions(&server.stop()), ["\"v1\""]);
}

/// Weak and strong tags of RFC 9110 go into the header as they are.
#[test]
fn a_well_formed_etag_is_sent_as_it_is() {
    let longest = format!("\"{}\"", "a".repeat(MAX_ETAG - 2));
    for etag in [
        "\"\"",
        "\"v1\"",
        "W/\"v1\"",
        "\"!#$,;~\\\"",
        "\"\u{e9}\"",
        longest.as_str(),
    ] {
        let server = not_modified_server();
        let (request, fetcher) = get(&server, "");
        not_modified(fetcher.send_conditional(&request, etag.as_bytes(), soon()));
        assert_eq!(conditions(&server.stop()), [etag]);
    }
}

/// An `etag` with a bad form gives a plain send, never a changed condition. Its 304 is a
/// response, as a send with no condition of the host gives it.
#[test]
fn a_bad_etag_gives_a_plain_send() {
    let too_long = format!("\"{}\"", "a".repeat(MAX_ETAG - 1));
    for etag in [
        "",
        "v1",
        "\"v1",
        "v1\"",
        "\"",
        "W/",
        "w/\"v1\"",
        "*",
        "\"a b\"",
        "\"a\"b\"",
        "\"a\", \"b\"",
        "\"v1\" ",
        "\"v1\"\r\nX-Added: 1",
        "\"v1\r\nX-Added: 1\"",
        "\"v1\n\"",
        "\"v1\r\"",
        "\"\t\"",
        "\"\0\"",
        "\"\x7f\"",
        too_long.as_str(),
    ] {
        let server = not_modified_server();
        let (request, fetcher) = get(&server, "");
        let response = response(fetcher.send_conditional(&request, etag.as_bytes(), soon()));
        assert!(
            matches!(response, Response::Http { status: 304, .. }),
            "{etag:?}: {response:?}"
        );
        let seen = server.stop();
        assert_eq!(seen.connections, 1, "{etag:?}");
        assert!(conditions(&seen).is_empty(), "{etag:?}");
        assert!(!seen.heads[0].contains("X-Added"), "{etag:?}");
    }
}

/// The `If-None-Match` of the author wins: the host adds no condition, and a 304 stays a
/// response.
#[test]
fn an_if_none_match_of_the_author_wins() {
    let server = not_modified_server();
    let (request, fetcher) = get(&server, ", headers: {If-None-Match: '\"author\"'}");
    let response = response(fetcher.send_conditional(&request, b"\"host\"", soon()));
    assert!(matches!(response, Response::Http { status: 304, .. }));
    assert_eq!(conditions(&server.stop()), ["\"author\""]);
}

/// A plain send adds no condition, and its 304 is a response.
#[test]
fn a_plain_send_gives_its_304_as_a_response() {
    let server = not_modified_server();
    let (request, fetcher) = get(&server, "");
    let response = fetcher.send(&request, soon());
    assert!(matches!(response, Response::Http { status: 304, .. }));
    assert!(conditions(&server.stop()).is_empty());
}

/// Only GET and HEAD have a conditional send. The sender grants the method, so the
/// conditional send itself refuses it, before any connection.
#[test]
fn an_effect_method_is_refused_before_any_send() {
    for (method, name) in [
        (Method::Post, "POST"),
        (Method::Put, "PUT"),
        (Method::Patch, "PATCH"),
        (Method::Delete, "DELETE"),
        (Method::Options, "OPTIONS"),
    ] {
        let server = server("200 OK", "", OK);
        let origin = format!("http://127.0.0.1:{}", server.port());
        let policy = effect_policy(&[&origin], &[method]);
        let request = request(
            &entry(&format!("url: '{origin}/x', method: {name}")),
            &policy,
        );
        let fetcher = Fetcher::new(policy, &[]).unwrap();
        for etag in ["\"v1\"", "bad"] {
            let response = response(fetcher.send_conditional(&request, etag.as_bytes(), soon()));
            assert_eq!(
                failure(&response),
                Some(TransportFailure::MethodRefused),
                "{name}"
            );
        }
        assert_eq!(server.stop().connections, 0, "{name}");
    }
}

/// The conditional send keeps the checks of a send: the allow list of the sender, the
/// deadline, the body cap, the address check and no followed redirect.
#[test]
fn a_conditional_send_keeps_the_checks_of_a_send() {
    let listener = server("200 OK", "", OK);
    let (admitted, fetcher) = get(&listener, "");
    let other = Fetcher::new(policy(&["other.example"]), &[]).unwrap();
    let refused = response(other.send_conditional(&admitted, b"\"v1\"", soon()));
    assert_eq!(failure(&refused), Some(TransportFailure::OriginRefused));
    let late = response(fetcher.send_conditional(&admitted, b"\"v1\"", Instant::now()));
    assert_eq!(failure(&late), Some(TransportFailure::Timeout));
    assert_eq!(listener.stop().connections, 0);

    let listener = server("200 OK", "", OK);
    let (admitted, fetcher) = get(&listener, "");
    let capped = fetcher.with_body_cap(3);
    let large = response(capped.send_conditional(&admitted, b"\"v1\"", soon()));
    assert_eq!(failure(&large), Some(TransportFailure::BodyTooLarge));
    listener.stop();

    let listener = server("302 Found", "Location: /next\r\n", b"");
    let (admitted, fetcher) = get(&listener, "");
    let moved = response(fetcher.send_conditional(&admitted, b"\"v1\"", soon()));
    assert!(matches!(moved, Response::Http { status: 302, .. }));
    assert_eq!(listener.stop().connections, 1);

    let policy = policy(&["api.test"]);
    let private = request(&entry("url: 'https://api.test/x'"), &policy);
    let (lookup, calls) = Scripted::new(&[&["10.0.0.1"]]);
    let fetcher = Fetcher::new(policy, &[]).unwrap().with_lookup(lookup);
    let refused = response(fetcher.send_conditional(&private, b"\"v1\"", soon()));
    assert_eq!(failure(&refused), Some(TransportFailure::AddressRefused));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}
