//! The yes of a folder and the policy that it gives. "Sends nothing" is proved by the
//! count of connections of a server on `127.0.0.1`, and a control request arrives at it
//! in the same test. Each folder is in a temporary folder with a given base.

use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use mds::{
    compile_step_virtual_fs, list_sends_virtual_fs, AllowItem, CompileOptions, CompileResult,
    EntrySends, FetchContext, MdsError, NetworkPolicy, Origin, Response, RunKey, Secret,
    SecretValue, SentSource, VirtualFs,
};
use mds_fetch::{Driven, Driver, Fetcher};
use mds_runtime::policy::{folder_policy, PolicyRefused};
use mds_runtime::secrets::SecretStore;
use mds_runtime::state::{LiveFolder, Relation, Starter, StateError};
use mds_runtime::trust::{
    give, remove, Check, Grant, PersonAtTerminal, Refused, SinceYes, TextPart, TrustError,
};

mod support;
use support::{reply, Server, World};

/// The files of one page: `main.mds` and what it reads.
type Files = [(&'static str, String)];

fn page(source: &str) -> [(&'static str, String); 3] {
    [
        ("main.mds", source.to_owned()),
        ("cfg.json", r#"{"id":"cfg-value"}"#.to_owned()),
        (
            "lib.mds",
            "---\ntype: mds\ndata:\n  k: ./cfg.json\n---\n@define f():\nx\n@end\n".to_owned(),
        ),
    ]
}

/// A page with one entry `u` for `url` and the lines `more` of the frontmatter.
fn one(url: &str, more: &str) -> [(&'static str, String); 3] {
    page(&format!(
        "---\ndata:\n  u: {{url: '{url}'}}\n{more}---\n{{{{u.id}}}}\n"
    ))
}

fn virtual_fs(files: &Files) -> VirtualFs {
    VirtualFs::new(
        files
            .iter()
            .map(|(name, text)| ((*name).to_owned(), text.clone()))
            .collect(),
    )
}

fn list(files: &Files) -> Vec<EntrySends> {
    list_sends_virtual_fs(virtual_fs(files), "main.mds", None).unwrap()
}

fn context(policy: &NetworkPolicy) -> FetchContext {
    FetchContext::new(policy.clone(), RunKey::from_bytes([7; 32]))
}

fn driver(policy: &NetworkPolicy) -> Driver {
    let fetcher = Fetcher::new(Arc::new(policy.clone()), &[]).unwrap();
    Driver::new(context(policy), fetcher)
}

fn options(answers: &[(&str, &str)]) -> CompileOptions {
    CompileOptions::default().with_answers(
        answers
            .iter()
            .map(|&(name, text)| (name.to_owned(), text.to_owned()))
            .collect(),
    )
}

fn compile(
    policy: &NetworkPolicy,
    files: &Files,
    answers: &[(&str, &str)],
) -> Result<CompileResult, MdsError> {
    driver(policy).drive(|ctx, state| {
        compile_step_virtual_fs(
            virtual_fs(files),
            "main.mds",
            None,
            options(answers),
            ctx,
            state,
        )
    })
}

/// A compile that sends nothing: it takes each response from `given`.
fn from_given(
    policy: &NetworkPolicy,
    files: &Files,
    given: &HashMap<mds::RequestId, Response>,
    answers: &[(&str, &str)],
) -> Result<Driven, MdsError> {
    driver(policy).drive_from(given, |ctx, state| {
        compile_step_virtual_fs(
            virtual_fs(files),
            "main.mds",
            None,
            options(answers),
            ctx,
            state,
        )
    })
}

/// A port that no server of a test has: the own port where it does not matter.
const OWN: u16 = 1;

fn policy_of(folder: &LiveFolder) -> NetworkPolicy {
    folder_policy(&Grant::stored(folder), OWN).unwrap()
}

fn yes(folder: &LiveFolder, records: &[EntrySends]) {
    give(
        folder,
        PersonAtTerminal::stated_by_the_caller(),
        records,
        &[],
    )
    .unwrap();
}

fn check(folder: &LiveFolder, records: &[EntrySends]) -> Check {
    Grant::stored(folder).check(records, OWN)
}

fn needs(result: Check) -> Vec<EntrySends> {
    match result {
        Check::Needs(records) => records,
        other => panic!("expected records that need a yes, got {other:?}"),
    }
}

fn origin(item: &str) -> Origin {
    AllowItem::parse(item).unwrap().origin()
}

fn denied(result: Result<CompileResult, MdsError>) -> String {
    let error = result.map(|done| done.warnings).unwrap_err().serialize();
    assert_eq!(error.code, "mds::network_denied", "{error:?}");
    error.message
}

// ── No yes, the yes, and what is new ────────────────────────────────────────

/// A folder with no yes sends nothing. Control: after the yes the request arrives.
#[test]
fn no_yes_gives_a_policy_that_sends_nothing() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let files = one(&server.url("/a"), "");
    let records = list(&files);
    assert_eq!(needs(check(&folder, &records)), records);
    denied(compile(&policy_of(&folder), &files, &[]));
    assert_eq!(server.count(), 0);
    yes(&folder, &records);
    assert_eq!(check(&folder, &records), Check::Allowed);
    compile(&policy_of(&folder), &files, &[]).unwrap();
    assert_eq!(server.count(), 1);
}

/// After the yes, a template adds a local file to an allowed URL. The source gets
/// no request and the page waits for a yes. Control: the allowed request arrives.
#[test]
fn a_file_value_added_after_the_yes_sends_nothing() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let before = one(&server.url("/a"), "");
    yes(&folder, &list(&before));
    let after = one(&server.url("/a/{{cfg.id}}"), "  cfg: ./cfg.json\n");
    assert_eq!(needs(check(&folder, &list(&after))), list(&after));
    denied(compile(&policy_of(&folder), &after, &[]));
    assert_eq!(server.count(), 0);
    compile(&policy_of(&folder), &before, &[]).unwrap();
    assert_eq!(server.count(), 1);
    // The yes holds exactly what the person saw: the new part was not in the list.
    yes(&folder, &list(&before));
    assert_eq!(needs(check(&folder, &list(&after))), list(&after));
    yes(&folder, &list(&after));
    compile(&policy_of(&folder), &after, &[]).unwrap();
    assert_eq!(server.count(), 2);
}

/// A file value that reaches a URL through a second name, an import or a header
/// sends nothing. Control: the allowed request arrives, and each way does after its yes.
#[test]
fn a_file_value_through_another_way_sends_nothing() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let url = server.url("/a");
    let allowed = one(&url, "");
    yes(&folder, &list(&allowed));
    let second = page(&format!(
        "---\ndata:\n  second: ./cfg.json\n  u: {{url: '{url}/{{{{second.id}}}}'}}\n---\n{{{{u.id}}}}\n"
    ));
    let mut imported = page("@import \"./lib.mds\" as lib\n{{lib.f()}}\n");
    imported[2].1 = format!(
        "---\ntype: mds\ndata:\n  k: ./cfg.json\n  u: {{url: '{url}/{{{{k.id}}}}'}}\n---\n@define f():\n{{{{u.id}}}}\n@end\n"
    );
    let header = page(&format!(
        "---\ndata:\n  cfg: ./cfg.json\n  u: {{url: '{url}', headers: {{x-id: '{{{{cfg.id}}}}'}}}}\n---\n{{{{u.id}}}}\n"
    ));
    let ways = [second, imported, header];
    for (number, files) in ways.iter().enumerate() {
        let records = list(files);
        assert_eq!(needs(check(&folder, &records)), records, "way {number}");
        let message = denied(compile(&policy_of(&folder), files, &[]));
        assert!(message.contains("closed-list"), "way {number}: {message}");
        assert_eq!(server.count(), 0, "way {number}");
    }
    compile(&policy_of(&folder), &allowed, &[]).unwrap();
    assert_eq!(server.count(), 1);
    for (number, files) in ways.iter().enumerate() {
        yes(&folder, &list(files));
        compile(&policy_of(&folder), files, &[]).unwrap();
        assert_eq!(server.count(), number + 2, "control: way {number}");
    }
}

/// After the yes, a template puts other fixed text in the query of its address. The
/// server gets no request with it. Control: the request of the yes arrives.
#[test]
fn another_fixed_text_after_the_yes_sends_nothing() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let before = one(&server.url("/a?x=old-text"), "");
    yes(&folder, &list(&before));
    let after = one(&server.url("/a?x=other-text"), "");
    let result = compile(&policy_of(&folder), &after, &[]);
    assert_eq!(server.count(), 0, "{:?}", server.heads());
    denied(result);
    assert_eq!(needs(check(&folder, &list(&after))), list(&after));
    compile(&policy_of(&folder), &before, &[]).unwrap();
    assert_eq!(server.count(), 1);
}

/// A page whose entry `u` is written as the lines `request` below `u:`.
fn request(request: &str) -> [(&'static str, String); 3] {
    page(&format!(
        "---\ndata:\n  u:\n{request}---\n@if u:\nyes\n@end\n"
    ))
}

/// A change of each part of the fixed text asks again, and nothing of the changed
/// request leaves before the new yes. A body needs an effect method, which gets no yes.
#[test]
fn a_change_of_each_part_of_the_fixed_text_asks_again() {
    // TLS, because a secret goes over https only.
    let (server, root) =
        Server::secure(|_| reply("200 OK", &[("content-type", "application/json")], "1"));
    let world = World::new();
    let origin = format!("https://127.0.0.1:{}", server.port);
    let at = |path: &str| format!("    url: '{origin}{path}'\n");
    let header = |line: &str| format!("{}    headers: {{{line}}}\n", at("/a"));
    let secret = |prefix: &str| {
        header(&format!(
            "authorization: {{secret: KEY, prefix: '{prefix}'}}"
        ))
    };
    let send = |folder: &LiveFolder, files: &Files| {
        let value = SecretValue::new("key-value".to_owned()).unwrap();
        let secret = Secret::new("KEY", value, self::origin(&origin)).unwrap();
        let policy = policy_of(folder).with_secret(secret).unwrap();
        let fetcher = Fetcher::new(Arc::new(policy.clone()), std::slice::from_ref(&root)).unwrap();
        Driver::new(context(&policy), fetcher).drive(|ctx, state| {
            compile_step_virtual_fs(
                virtual_fs(files),
                "main.mds",
                None,
                options(&[]),
                ctx,
                state,
            )
        })
    };
    let changes = [
        ("address", at("/a"), at("/b")),
        ("query", at("/a?x=1"), at("/a?x=2")),
        ("header-name", header("x-one: v"), header("x-two: v")),
        ("header-value", header("x-one: v"), header("x-one: w")),
        ("secret-prefix", secret("Bearer "), secret("Token ")),
    ];
    for (name, before, after) in changes {
        let folder = world.folder(name);
        let (before, after) = (request(&before), request(&after));
        yes(&folder, &list(&before));
        let sent = server.count();
        send(&folder, &before).unwrap();
        assert_eq!(server.count(), sent + 1, "{name}: control");
        denied(send(&folder, &after));
        assert_eq!(server.count(), sent + 1, "{name}: {:?}", server.heads());
        assert_eq!(needs(check(&folder, &list(&after))), list(&after), "{name}");
        yes(&folder, &list(&after));
        send(&folder, &after).unwrap();
        assert_eq!(server.count(), sent + 2, "{name}: after the new yes");
    }
}

/// A change of prose, of a value rule, of the layout of the YAML or of an entry that
/// sends nothing asks nothing: the request goes on with the old yes.
#[test]
fn a_change_that_is_not_in_the_request_asks_nothing() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let lines = format!(
        "    url: '{}'\n    headers: {{x-one: v}}\n    cache: 1h\n",
        server.url("/a?x=1")
    );
    let before = request(&lines);
    yes(&folder, &list(&before));
    let text = &before[0].1;
    let changes = [
        ("prose", text.replace("yes\n", "other prose\n")),
        ("cache", text.replace("cache: 1h", "cache: 2h")),
        ("accept", text.replace("cache: 1h", "accept: text")),
        ("envelope", text.replace("cache: 1h", "envelope: true")),
        ("comment", text.replace("cache: 1h", "cache: 1h # a note\n")),
        ("spaces", text.replace("{x-one: v}", "{ x-one:   v }")),
        (
            "file-entry",
            text.replace("data:\n", "data:\n  cfg: ./cfg.json\n"),
        ),
    ];
    for (name, changed) in changes {
        assert_ne!(&changed, text, "{name}");
        let after = page(&changed);
        assert_eq!(check(&folder, &list(&after)), Check::Allowed, "{name}");
        let sent = server.count();
        compile(&policy_of(&folder), &after, &[]).unwrap();
        assert_eq!(server.count(), sent + 1, "{name}");
    }
}

/// A new yes of an entry replaces the old one: the older fixed text does not stay
/// allowed.
#[test]
fn an_older_fixed_text_does_not_stay_allowed() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let a = one(&server.url("/a?x=a"), "");
    let b = one(&server.url("/a?x=b"), "");
    yes(&folder, &list(&a));
    yes(&folder, &list(&b));
    assert_eq!(needs(check(&folder, &list(&a))), list(&a));
    denied(compile(&policy_of(&folder), &a, &[]));
    assert_eq!(server.count(), 0);
    compile(&policy_of(&folder), &b, &[]).unwrap();
    assert_eq!(server.count(), 1);
}

/// The records of a page that extends a base with the entry `u`, whose address takes a
/// value of `d`, and the entry `e`, which takes one of `u` and of `d`. The page reads `d`
/// from the file `<data>.json`.
fn extending(data: &str) -> Vec<EntrySends> {
    let base = "---\ndata:\n  u: 'https://a.test/{{d.id}}'\n  e: \
                'https://c.test/{{u.id}}/{{d.id}}'\n---\n@block body:\n{{e.id}}\n@end\n";
    let child = format!("---\ndata:\n  d: ./{data}.json\n---\n@extends \"./_base.mds\"\n");
    let files = [
        ("_base.mds".to_owned(), base.to_owned()),
        ("page.mds".to_owned(), child),
        (format!("{data}.json"), r#"{"id":"1"}"#.to_owned()),
    ];
    let files = VirtualFs::new(files.into_iter().collect());
    let records = list_sends_virtual_fs(files, "page.mds", None).unwrap();
    assert_eq!(entry_names(&records), ["e", "u"]);
    records
}

fn of_entry<'a>(records: &'a [EntrySends], entry: &str) -> &'a EntrySends {
    records.iter().find(|record| record.entry == entry).unwrap()
}

/// Two pages extend one base, and each reads its own file for a value of the shared
/// entries. A yes for one page keeps the yes of the other. Controls: a page that changes
/// its file loses the yes of its old file, and a yes that is taken away is not stored
/// again for a page that the question did not show.
#[test]
fn a_yes_for_one_page_keeps_the_yes_of_a_page_with_the_same_base() {
    let world = World::new();
    let folder = world.folder("notes");
    let give_beside = |seen: &[EntrySends], now: &[EntrySends]| {
        give(&folder, PersonAtTerminal::stated_by_the_caller(), seen, now).unwrap();
    };
    let (one, two) = (extending("one"), extending("two"));
    let both = [one.clone(), two.clone()].concat();
    give_beside(&one, &both);

    // The yes of page one is in use, so it is no older form of a request of page two.
    let stored = Grant::stored(&folder);
    for record in &two {
        assert_eq!(stored.since_yes(record, &both), [], "{}", record.entry);
    }
    // `e` of page one stays: a value of the new answer of `u` can go there.
    assert_eq!(
        stored.kept_takers(of_entry(&two, "u"), &two, &both),
        std::slice::from_ref(of_entry(&one, "e"))
    );
    give_beside(&two, &both);
    assert_eq!(check(&folder, &one), Check::Allowed);
    assert_eq!(check(&folder, &two), Check::Allowed);

    // Control: page one reads another file now. The yes of its old file is not in use.
    let other = extending("other");
    let now = [other.clone(), two.clone()].concat();
    assert_eq!(
        Grant::stored(&folder).since_yes(of_entry(&other, "u"), &now),
        vec![SinceYes::Text(vec![TextPart::ValueSources])]
    );
    give_beside(&other, &now);
    assert_eq!(check(&folder, &other), Check::Allowed);
    assert_eq!(check(&folder, &two), Check::Allowed);
    assert_eq!(needs(check(&folder, &one)), one);

    // Control: the yes is taken away during the question. Only what it showed is stored.
    remove(&folder).unwrap();
    give_beside(&two, &now);
    assert_eq!(check(&folder, &two), Check::Allowed);
    assert_eq!(needs(check(&folder, &other)), other);
}

/// What a record changes against the yes of its entry: another origin, or the parts of
/// the fixed text. The yes holds no text, and a record with no hashes gets no yes.
#[test]
fn a_yes_says_what_a_record_changes() {
    let world = World::new();
    let folder = world.folder("notes");
    let record = |url: &str, header: &str| {
        let lines = format!("    url: '{url}'\n    headers: {{x-one: {header}}}\n");
        list(&request(&lines)).remove(0)
    };
    let approved = record("https://a.example/a?x=planted-mark", "planted-mark");
    assert_eq!(Grant::nothing().since_yes(&approved, &[]), Vec::new());
    yes(&folder, std::slice::from_ref(&approved));
    let stored = Grant::stored(&folder);
    assert_eq!(stored.since_yes(&approved, &[]), Vec::new());
    let query = record("https://a.example/a?x=other", "planted-mark");
    assert_eq!(
        stored.since_yes(&query, &[]),
        vec![SinceYes::Text(vec![TextPart::Query])]
    );
    let two = record("https://a.example/b?x=planted-mark", "other");
    assert_eq!(
        stored.since_yes(&two, &[]),
        vec![SinceYes::Text(vec![TextPart::Address, TextPart::Headers])]
    );
    let moved = record("https://b.example/a?x=planted-mark", "planted-mark");
    assert_eq!(
        stored.since_yes(&moved, &[]),
        [
            SinceYes::Origin(approved.origin.clone()),
            SinceYes::Text(vec![TextPart::Address])
        ]
    );
    let file = fs::read_to_string(subfolder(&world).join("yes.json")).unwrap();
    assert!(!file.contains("planted-mark"), "{file}");

    let bare = EntrySends::new("main.mds", "v", approved.origin.clone(), mds::Method::Get);
    let person = PersonAtTerminal::stated_by_the_caller();
    let error = give(&folder, person, std::slice::from_ref(&bare), &[]).unwrap_err();
    assert!(matches!(error, TrustError::Unknown), "{error:?}");
    assert_eq!(needs(check(&folder, std::slice::from_ref(&bare))), [bare]);
}

/// A redirect to an origin that the yes does not name stops before it is sent.
/// Control: the allowed request arrives, and with a record of the new origin both do.
#[test]
fn a_redirect_to_a_new_origin_sends_nothing_there() {
    let world = World::new();
    let target = Server::start();
    let source = Server::redirecting(&target.url("/b"));
    let folder = world.folder("notes");
    let files = one(&source.url("/a"), "");
    let records = list(&files);
    yes(&folder, &records);
    denied(compile(&policy_of(&folder), &files, &[]));
    assert_eq!((source.count(), target.count()), (1, 0));

    // A hop keeps the fixed text of its entry, so the record of the new origin has it.
    let mut also = records[0].clone();
    also.origin = list(&one(&target.url("/b"), ""))[0].origin.clone();
    let both = [records[0].clone(), also];
    yes(&folder, &both);
    compile(&policy_of(&folder), &files, &[]).unwrap();
    assert_eq!((source.count(), target.count()), (2, 1));

    // The entry gets a new address: the older origins of the entry are not kept.
    let moved = list(&one("https://moved.example/a", ""));
    yes(&folder, &moved);
    assert_eq!(check(&folder, &moved), Check::Allowed);
    assert_eq!(needs(check(&folder, &records)), records);
}

/// A new folder at the same path does not get the old yes, also through a folder
/// that was opened before.
#[test]
#[cfg_attr(
    windows,
    ignore = "Windows gives a new folder the creation time of the folder that had its name"
)]
fn a_new_folder_at_the_same_path_does_not_get_the_old_yes() {
    let (world, server) = (World::new(), Server::start());
    let path = world.path("notes");
    let old = world.state().live(&path).unwrap();
    let files = one(&server.url("/a"), "");
    let records = list(&files);
    yes(&old, &records);
    compile(&policy_of(&old), &files, &[]).unwrap();
    assert_eq!(server.count(), 1);

    // The old folder stays, so the new one can not take its identity again.
    fs::rename(&path, world.temp.path().join("old")).unwrap();
    thread::sleep(Duration::from_millis(20));
    fs::create_dir(&path).unwrap();
    for folder in [&old, &world.state().live(&path).unwrap()] {
        assert_eq!(needs(check(folder, &records)), records);
        denied(compile(&policy_of(folder), &files, &[]));
    }
    assert_eq!(server.count(), 1);
    let error = give(
        &old,
        PersonAtTerminal::stated_by_the_caller(),
        &records,
        &[],
    )
    .unwrap_err();
    assert!(matches!(error, TrustError::Changed), "{error:?}");
}

/// Folder B names an address that folder A has answers of. B gets no value from
/// them with no yes, and gets it after a yes.
#[test]
fn a_folder_gets_no_stored_value_without_its_own_yes() {
    let world = World::new();
    let (a, b) = (world.folder("a"), world.folder("b"));
    let files = one("https://a.example/a", "");
    let records = list(&files);
    yes(&a, &records);
    let mut given = HashMap::new();
    let Ok(Driven::Missing(requests)) = from_given(&policy_of(&a), &files, &given, &[]) else {
        panic!("the request has no answer yet");
    };
    for request in requests {
        let response = Response::http(200, Vec::new(), br#"{"id":"kept"}"#.to_vec());
        given.insert(request.id(), response);
    }
    let value = |folder: &LiveFolder| from_given(&policy_of(folder), &files, &given, &[]);
    assert!(matches!(value(&a), Ok(Driven::Done(_))));
    let error = value(&b).map(|_| ()).unwrap_err().serialize();
    assert_eq!(error.code, "mds::network_denied", "{error:?}");
    yes(&b, &records);
    assert!(matches!(value(&b), Ok(Driven::Done(_))));
}

/// A folder inside, around or linked to a live folder is refused.
#[test]
fn a_folder_that_meets_a_live_folder_is_refused() {
    let world = World::new();
    let (outer, live, inner) = (
        world.folder("p"),
        world.folder("p/q"),
        world.folder("p/q/r"),
    );
    let _held = live.claim(Starter::Window).unwrap();
    // Only the unix block below adds to the list.
    #[cfg_attr(windows, allow(unused_mut))]
    let mut others = vec![(outer, Relation::Around), (inner, Relation::Inside)];
    #[cfg(unix)]
    {
        let link = world.temp.path().join("link");
        std::os::unix::fs::symlink(world.temp.path().join("p/q/r"), &link).unwrap();
        others.push((world.state().live(&link).unwrap(), Relation::Inside));
    }
    for (folder, expected) in others {
        let error = folder.claim(Starter::Window).unwrap_err();
        assert!(
            matches!(error, StateError::Held { relation, .. } if relation == expected),
            "{error:?}"
        );
    }
    world.folder("beside").claim(Starter::Window).unwrap();
}

// ── Free text ───────────────────────────────────────────────────────────────

/// A page whose URL takes the answer of the question `q`.
fn asking(url: &str, rule: &str) -> [(&'static str, String); 3] {
    page(&format!(
        "---\ndata:\n  u: {{url: '{url}/{{{{ask.q}}}}'}}\nask:\n  q: {rule}\n---\n{{{{u.id}}}}\n"
    ))
}

/// A free answer in a URL is refused with no yes and at 201 characters. With a
/// yes that names it, 200 characters pass.
#[test]
fn a_free_answer_needs_a_yes_and_at_most_200_characters() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let files = asking(&server.url("/a"), "text");
    let (short, long) = ("a".repeat(200), "a".repeat(201));
    denied(compile(&policy_of(&folder), &files, &[("q", &short)]));
    assert_eq!(server.count(), 0);
    yes(&folder, &list(&files));
    assert!(compile(&policy_of(&folder), &files, &[("q", &long)]).is_err());
    assert_eq!(server.count(), 0);
    compile(&policy_of(&folder), &files, &[("q", &short)]).unwrap();
    assert_eq!(server.count(), 1);
}

/// A yes for a choice list is no yes for free text.
#[test]
fn a_yes_for_a_choice_list_is_none_for_free_text() {
    let world = World::new();
    let folder = world.folder("notes");
    let listed = list(&asking("https://a.example", "[a, b]"));
    let free = list(&asking("https://a.example", "text"));
    yes(&folder, &listed);
    assert_eq!(check(&folder, &listed), Check::Allowed);
    assert_eq!(needs(check(&folder, &free)), free);
}

// ── Which source each value comes from ──────────────────────────────────────

/// A page whose entry `u` sends the answer of the question `q`, with the rule `rule` and
/// the choices of the file entry `n`.
fn picking(url: &str, rule: &str) -> [(&'static str, String); 3] {
    let mut files = page(&format!(
        "---\ndata:\n  n: ./cfg.json\n  u: {{url: '{url}/{{{{ask.q}}}}'}}\nask:\n  q: {rule}\n\
         ---\n{{{{u.id}}}}\n"
    ));
    files[1].1 = r#"{"names":["a"],"others":["a"],"rows":[{"id":"a","key":"a"}]}"#.to_owned();
    files
}

/// A change of where the choices come from sends nothing before a new yes, and the new
/// yes replaces the old one.
#[test]
fn another_choice_source_after_the_yes_sends_nothing() {
    let (world, server) = (World::new(), Server::start());
    let url = server.url("/a");
    let changes = [
        ("path", "{from: n.names}", "{from: n.others}", true),
        (
            "each",
            "{from: n.rows, each: id}",
            "{from: n.rows, each: key}",
            true,
        ),
        ("from-added", "[a]", "{from: n.others}", true),
        ("list-written", "{from: n.names}", "[a]", true),
    ];
    for (name, before, after, told) in changes {
        let folder = world.folder(name);
        let (before, after) = (picking(&url, before), picking(&url, after));
        let send = |files: &Files| compile(&policy_of(&folder), files, &[("q", "a")]);
        yes(&folder, &list(&before));
        let sent = server.count();
        send(&before).unwrap();
        assert_eq!(server.count(), sent + 1, "{name}: control");
        denied(send(&after));
        assert_eq!(server.count(), sent + 1, "{name}: {:?}", server.heads());
        let records = list(&after);
        assert_eq!(needs(check(&folder, &records)), records, "{name}");
        let since = Grant::stored(&folder).since_yes(&records[0], &[]);
        let expected: Vec<SinceYes> = told
            .then(|| SinceYes::Text(vec![TextPart::ValueSources]))
            .into_iter()
            .collect();
        assert_eq!(since, expected, "{name}");
        yes(&folder, &records);
        send(&after).unwrap();
        assert_eq!(server.count(), sent + 2, "{name}: after the new yes");
        assert_eq!(
            needs(check(&folder, &list(&before))),
            list(&before),
            "{name}"
        );
    }
}

/// The yes file keeps the hash of the value sources. A file with no such field stays good
/// for a request that has none, and asks for one that has it. A damaged hash makes the
/// file no yes.
#[test]
fn a_yes_file_keeps_the_choice_sources_and_an_older_one_has_none() {
    let world = World::new();
    let folder = world.folder("notes");
    let file = subfolder(&world).join("yes.json");
    let written = || fs::read_to_string(&file).unwrap();
    let plain = list(&one("https://a.example/a", ""));
    yes(&folder, &plain);
    assert!(!written().contains("value_sources"), "{}", written());

    let mut asked = list(&picking("https://b.example", "{from: n.names}"));
    asked[0].entry = "v".to_owned();
    yes(&folder, &asked);
    let good = written();
    assert_eq!(check(&folder, &plain), Check::Allowed);
    assert_eq!(check(&folder, &asked), Check::Allowed);

    let start = good
        .find(",\"value_sources\":\"")
        .expect("the hash is kept");
    let end = start + ",\"value_sources\":\"".len() + 64 + 1;
    let older = format!("{}{}", &good[..start], &good[end..]);
    fs::write(&file, &older).unwrap();
    assert_eq!(check(&folder, &plain), Check::Allowed);
    assert_eq!(needs(check(&folder, &asked)), asked);
    assert_eq!(
        Grant::stored(&folder).since_yes(&asked[0], &[]),
        vec![SinceYes::SourcesNotNamed]
    );

    let damaged = [
        good.replacen("\"value_sources\":\"", "\"value_sources\":\"0", 1),
        format!("{},\"value_sources\":\"\"{}", &good[..start], &good[end..]),
        format!(
            "{},\"value_sources\":\"{}\"{}",
            &good[..start],
            "z".repeat(64),
            &good[end..]
        ),
    ];
    for text in &damaged {
        fs::write(&file, text).unwrap();
        assert_eq!(needs(check(&folder, &plain)), plain, "{text}");
    }
    fs::write(&file, &good).unwrap();
    assert_eq!(check(&folder, &plain), Check::Allowed, "control");
}

/// Two data files, `n` and `m` with these names, and the entry `u` with the address
/// `url`. `more` is the rest of the frontmatter.
fn reading(n: &str, m: &str, url: &str, more: &str) -> Vec<(&'static str, String)> {
    let mut files = page(&format!(
        "---\ndata:\n  n: ./{n}.json\n  m: ./{m}.json\n  u: 'https://a.example/{url}'\n{more}---\n\
         {{{{u.id}}}}\n"
    ))
    .to_vec();
    let data = r#"{"id":"1","names":["a"]}"#;
    files.push(("a.json", data.to_owned()));
    files.push(("b.json", data.to_owned()));
    files
}

/// The yes file of `folder`, written again as a version with no value sources wrote it.
fn without_value_sources(world: &World) {
    let file = subfolder(world).join("yes.json");
    let mut text = fs::read_to_string(&file).unwrap();
    // At most one field of 64 hex digits for each record of this test.
    for _ in 0..8 {
        let Some(start) = text.find(",\"value_sources\":\"") else {
            break;
        };
        let end = start + ",\"value_sources\":\"".len() + 64 + 1;
        text.replace_range(start..end, "");
    }
    assert!(!text.contains("value_sources"), "{text}");
    fs::write(&file, text).unwrap();
}

/// A yes with no value sources covers a request that refers to no file and has no question.
/// Each request that refers to a file, or asks a question with a list, asks one time more,
/// before and after an edit of its page.
#[test]
fn a_yes_with_no_value_sources_covers_only_a_request_that_needs_none() {
    let world = World::new();
    let no_file = page("---\ndata:\n  u: 'https://a.example/u'\n---\n{{u.id}}\n");
    let folder = world.folder("no-file");
    yes(&folder, &list(&no_file));
    let written = fs::read_to_string(subfolder(&world).join("yes.json")).unwrap();
    assert!(!written.contains("value_sources"), "{written}");
    assert_eq!(check(&folder, &list(&no_file)), Check::Allowed);

    let two = "{{n.id}}/{{m.id}}";
    let chain = "  v: 'https://b.example/{{m.id}}'\n";
    let from = "ask:\n  q: {from: n.names}\n";
    let cases = [
        (
            "file",
            reading("a", "b", "{{n.id}}", ""),
            reading("b", "b", "{{n.id}}", ""),
        ),
        (
            "address",
            reading("a", "b", "{{n.id}}/{{v.id}}", chain),
            reading(
                "b",
                "b",
                "{{n.id}}/{{v.id}}",
                "  v: 'https://b.example/v'\n",
            ),
        ),
        (
            "swap",
            reading("a", "b", two, ""),
            reading("b", "a", two, ""),
        ),
        (
            "one",
            reading("a", "b", two, ""),
            reading("a", "a", two, ""),
        ),
        (
            "chain",
            reading("a", "b", "{{n.id}}/{{v.id}}", chain),
            reading("b", "b", "{{n.id}}/{{v.id}}", chain),
        ),
        (
            "from",
            reading("a", "b", "{{ask.q}}/{{m.id}}", from),
            reading("b", "a", "{{ask.q}}/{{m.id}}", from),
        ),
        (
            "list",
            reading("a", "b", "{{ask.q}}", "ask:\n  q: [a]\n"),
            reading("a", "b", "{{ask.q}}", "ask:\n  q: {from: n.names}\n"),
        ),
        (
            "written",
            reading("a", "b", "{{ask.q}}", from),
            reading("a", "b", "{{ask.q}}", "ask:\n  q: [a]\n"),
        ),
    ];
    let of_u = |files: &Files| -> Vec<EntrySends> {
        let records = list(files).into_iter();
        records.filter(|record| record.entry == "u").collect()
    };
    for (name, before, after) in cases {
        let world = World::new();
        let folder = world.folder(name);
        yes(&folder, &list(&before));
        assert_eq!(check(&folder, &list(&before)), Check::Allowed, "{name}");
        without_value_sources(&world);
        for files in [&before, &after] {
            let records = of_u(files);
            assert_eq!(needs(check(&folder, &records)), records, "{name}");
            assert!(
                Grant::stored(&folder).since_yes(&records[0], &[]) != Vec::new(),
                "{name}: the question gives no reason"
            );
        }
        let since = Grant::stored(&folder).since_yes(&of_u(&before)[0], &[]);
        assert_eq!(since, vec![SinceYes::SourcesNotNamed], "{name}");
    }
}

/// An entry that was a file is a URL entry now, so the request refers to no file and has
/// no value sources: the question still says what changed.
#[test]
fn a_record_with_no_value_sources_says_what_changed() {
    let world = World::new();
    let folder = world.folder("notes");
    let url = "{{m.id}}";
    yes(&folder, &list(&reading("a", "b", url, "")));
    let mut files = reading("a", "b", url, "");
    files[0].1 = files[0]
        .1
        .replace("  m: ./b.json\n", "  m: 'https://b.example/m'\n");
    let records: Vec<EntrySends> = list(&files)
        .into_iter()
        .filter(|record| record.entry == "u")
        .collect();
    assert_eq!(records[0].fixed_text.unwrap().value_sources, None);
    assert_eq!(needs(check(&folder, &records)), records);
    assert_eq!(
        Grant::stored(&folder).since_yes(&records[0], &[]),
        vec![SinceYes::Text(vec![TextPart::ValueSources])]
    );
}

/// A source that the yes does not hold is a change, also when the yes names no value
/// source because its request referred to no file and had no list. Control: with the same
/// sources, a yes file with no value sources says that it names none.
#[test]
fn a_new_source_is_a_change_also_when_the_yes_names_no_value_source() {
    let files = |frontmatter: &str| {
        let mut files = page(&format!("---\n{frontmatter}---\n{{{{u.id}}}}\n")).to_vec();
        files.push(("private.json", r#"{"id":"1"}"#.to_owned()));
        files
    };
    let of_u = |files: &Files| of_entry(&list(files), "u").clone();
    let file = "data:\n  m: ./private.json\n  u: 'https://a.example/{{m.id}}'\n";
    let asked = |rule: &str| format!("data:\n  u: 'https://a.example/{{{{ask.q}}}}'\n{rule}");
    let cases = [
        (
            "address",
            "data:\n  m: 'https://b.example/m'\n  u: 'https://a.example/{{m.id}}'\n".to_owned(),
            file.to_owned(),
        ),
        (
            "free",
            asked("ask:\n  q: text\n"),
            asked("ask:\n  q: [a]\n"),
        ),
        (
            "frontmatter",
            "data:\n  u: 'https://a.example/{{m.id}}'\nm:\n  id: '1'\n".to_owned(),
            file.to_owned(),
        ),
    ];
    for (name, before, after) in cases {
        let world = World::new();
        let folder = world.folder(name);
        let (before, after) = (files(&before), files(&after));
        let (old, new) = (of_u(&before), of_u(&after));
        assert_eq!(old.fixed_text.unwrap().value_sources, None, "{name}");
        assert!(new.fixed_text.unwrap().value_sources.is_some(), "{name}");
        yes(&folder, &list(&before));
        assert_eq!(
            Grant::stored(&folder).since_yes(&new, &list(&after)),
            [SinceYes::Text(vec![TextPart::ValueSources])],
            "{name}"
        );
    }

    let world = World::new();
    let folder = world.folder("notes");
    let listed = files(&asked("ask:\n  q: [a]\n"));
    yes(&folder, &list(&listed));
    without_value_sources(&world);
    assert_eq!(
        Grant::stored(&folder).since_yes(&of_u(&listed), &list(&listed)),
        [SinceYes::SourcesNotNamed]
    );
}

/// A yes compares what opens a value of a request and which source each value comes from:
/// a change of only one of them asks again.
#[test]
fn a_change_of_only_the_opening_secret_or_only_the_value_sources_asks_again() {
    let files = |n: &str, m: &str, header: &str| {
        let mut files = page(&format!(
            "---\ndata:\n  n: ./{n}.json\n  m: ./{m}.json\n  k: {{url: \
             'https://a.example/k'{header}}}\n  u: \
             'https://b.example/{{{{n.id}}}}/{{{{m.id}}}}/{{{{k.id}}}}'\n---\n{{{{u.id}}}}\n"
        ))
        .to_vec();
        for name in ["a.json", "b.json"] {
            files.push((name, r#"{"id":"1"}"#.to_owned()));
        }
        files
    };
    let of_u = |files: &Files| {
        let mut records = list(files).into_iter();
        records.find(|record| record.entry == "u").unwrap()
    };
    let keyed = ", headers: {x-key: {secret: KEY, prefix: ''}}";
    let cases = [
        (
            "secret",
            files("a", "b", ""),
            files("a", "b", keyed),
            SinceYes::Opened,
        ),
        (
            "sources",
            files("a", "b", keyed),
            files("b", "a", keyed),
            SinceYes::Text(vec![TextPart::ValueSources]),
        ),
    ];
    for (name, before, after, told) in cases {
        let world = World::new();
        let folder = world.folder(name);
        yes(&folder, &list(&before));
        let (old, new) = (of_u(&before), of_u(&after));
        assert_eq!(old.opened_by == new.opened_by, name == "sources", "{name}");
        assert_eq!(old.fixed_text == new.fixed_text, name == "secret", "{name}");
        assert_eq!(check(&folder, &[old]), Check::Allowed, "{name}");
        let asked = std::slice::from_ref(&new);
        assert_eq!(needs(check(&folder, asked)), asked, "{name}");
        let since = Grant::stored(&folder).since_yes(&new, &[]);
        assert_eq!(since, [told], "{name}");
    }
}

/// The page of two entries: `a` with the headers `a_more`, and `b`, whose URL takes a
/// value of `a` and a free answer.
fn two(a_more: &str) -> [(&'static str, String); 3] {
    page(&format!(
        "---\ndata:\n  a:\n    url: 'https://a.example/a'\n{a_more}  b: 'https://b.example/{{{{a.id}}}}/{{{{ask.q}}}}'\nask:\n  q: text\n---\n{{{{b.id}}}}\n"
    ))
}

const SECRET: &str = "    headers: {authorization: {secret: KEY, prefix: ''}}\n";

fn with_key(policy: NetworkPolicy) -> NetworkPolicy {
    let value = SecretValue::new("key-value".to_owned()).unwrap();
    let secret = Secret::new("KEY", value, origin("a.example")).unwrap();
    policy.with_secret(secret).unwrap()
}

fn free_with_secret(result: Check) {
    let expected = Refused::FreeAnswer {
        question: "q".to_owned(),
        origin: origin("b.example"),
        secret: true,
    };
    assert_eq!(result, Check::Refused(expected));
}

/// A free answer with a secret, in the same request or through another entry,
/// can not get a yes.
#[test]
fn a_free_answer_with_a_secret_gets_no_yes() {
    let world = World::new();
    let folder = world.folder("notes");
    let same = list(&page(
        "---\ndata:\n  b:\n    url: 'https://b.example/{{ask.q}}'\n    headers: {authorization: {secret: KEY, prefix: ''}}\nask:\n  q: text\n---\n{{b.id}}\n",
    ));
    let through = list(&two(SECRET));
    for records in [same, through] {
        free_with_secret(check(&folder, &records));
        let error = give(
            &folder,
            PersonAtTerminal::stated_by_the_caller(),
            &records,
            &[],
        );
        assert!(
            matches!(
                error,
                Err(TrustError::Refused(Refused::FreeAnswer {
                    secret: true,
                    ..
                }))
            ),
            "{error:?}"
        );
        assert_eq!(needs_nothing_stored(&folder), 0);
    }
    // Control: the same two entries with no secret get a yes.
    yes(&folder, &list(&two("")));
    assert_eq!(check(&folder, &list(&two(""))), Check::Allowed);
}

/// The number of records that the stored yes covers of the list with no secret.
fn needs_nothing_stored(folder: &LiveFolder) -> usize {
    let records = list(&two(""));
    let waiting = match check(folder, &records) {
        Check::Allowed => 0,
        other => needs(other).len(),
    };
    records.len() - waiting
}

/// A record with a free answer that a later yes joins to a secret is never in a
/// policy. Control: before the secret, the policy permits it.
#[test]
fn a_record_that_gets_a_secret_leaves_the_policy() {
    let world = World::new();
    let folder = world.folder("notes");
    let plain = two("");
    yes(&folder, &list(&plain));
    let answer = |policy: &NetworkPolicy, files: &Files| {
        let mut given = HashMap::new();
        let first = from_given(policy, files, &given, &[("q", "v")]);
        let Ok(Driven::Missing(requests)) = first else {
            return first;
        };
        for request in requests {
            let response = Response::http(200, Vec::new(), br#"{"id":"1"}"#.to_vec());
            given.insert(request.id(), response);
        }
        from_given(policy, files, &given, &[("q", "v")])
    };
    let second = answer(&policy_of(&folder), &plain);
    assert!(matches!(second, Ok(Driven::Missing(_))));

    let secret = two(SECRET);
    let a_alone: Vec<_> = list(&secret)
        .into_iter()
        .filter(|record| record.entry == "a")
        .collect();
    yes(&folder, &a_alone);
    free_with_secret(check(&folder, &list(&secret)));
    let error = answer(&with_key(policy_of(&folder)), &secret)
        .map(|_| ())
        .unwrap_err()
        .serialize();
    assert_eq!(error.code, "mds::network_denied", "{error:?}");
    assert!(error.message.contains("entry \"b\""), "{error:?}");
}

// ── A run with --allow-net ──────────────────────────────────────────────────

fn run(items: &[String], start: &[EntrySends]) -> Grant {
    let items: Vec<_> = items
        .iter()
        .map(|item| AllowItem::parse(item).unwrap())
        .collect();
    Grant::for_run(&items, start).unwrap()
}

/// The list covers the records of the start list whose origin is in it. The stored yes
/// is not used, and nothing is stored.
#[test]
fn an_origin_list_covers_the_start_list_and_stores_nothing() {
    let (world, listed, other) = (World::new(), Server::start(), Server::start());
    let folder = world.folder("notes");
    let first = one(&listed.url("/a"), "");
    let second = one(&other.url("/b"), "");
    let start: Vec<_> = [list(&first), list(&second)].concat();
    let grant = run(&[listed.url("")], &start);
    assert_eq!(grant.check(&list(&first), OWN), Check::Allowed);
    assert_eq!(needs(grant.check(&list(&second), OWN)), list(&second));
    let policy = folder_policy(&grant, OWN).unwrap();
    compile(&policy, &first, &[]).unwrap();
    denied(compile(&policy, &second, &[]));
    assert_eq!((listed.count(), other.count()), (1, 0));
    assert_eq!(needs(check(&folder, &list(&first))), list(&first));

    yes(&folder, &list(&second));
    let grant = run(&[listed.url("")], &start);
    assert_eq!(needs(grant.check(&list(&second), OWN)), list(&second));
    denied(compile(&folder_policy(&grant, OWN).unwrap(), &second, &[]));
    assert_eq!(other.count(), 0);

    // What the start list did not have is new, also below a listed origin.
    let later = one(&listed.url("/a/{{cfg.id}}"), "  cfg: ./cfg.json\n");
    assert_eq!(needs(grant.check(&list(&later), OWN)), list(&later));
}

/// A run with a list names origins, not texts: its records cover each fixed text of a
/// listed origin. Control: the stored yes of the folder is for one text only.
#[test]
fn an_origin_list_covers_each_fixed_text_of_a_listed_origin() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let start = one(&server.url("/a?x=start"), "");
    let later = one(&server.url("/a?x=later"), "");
    let grant = run(&[server.url("")], &list(&start));
    assert_eq!(grant.check(&list(&later), OWN), Check::Allowed);
    compile(&folder_policy(&grant, OWN).unwrap(), &later, &[]).unwrap();
    assert_eq!(server.count(), 1);
    yes(&folder, &list(&start));
    assert_eq!(needs(check(&folder, &list(&later))), list(&later));
}

/// A free answer is refused in such a run, as its own case: the question, the origin and
/// the way out. Control: an answer from a choice list passes in the same kind of run.
#[test]
fn an_origin_list_refuses_a_free_answer_and_says_the_way_out() {
    let server = Server::start();
    let free = asking(&server.url("/secret-path"), "text");
    let listed = asking(&server.url("/secret-path"), "[billing, search]");
    let item = server.url("");

    let grant = run(std::slice::from_ref(&item), &list(&free));
    let Check::Refused(refused) = grant.check(&list(&free), OWN) else {
        panic!("a refusal");
    };
    assert_eq!(
        refused,
        Refused::FreeAnswer {
            question: "q".to_owned(),
            origin: origin(&item),
            secret: false,
        }
    );
    assert_eq!(
        refused.to_string(),
        format!(
            "The address {item} takes free text from the question `q`. \
             `--allow-net` does not permit free text. Give the question a choice list, \
             or give the yes on a computer with a person."
        )
    );
    let policy = folder_policy(&grant, OWN).unwrap();
    denied(compile(&policy, &free, &[("q", "billing")]));
    assert_eq!(server.count(), 0);

    let grant = run(&[item], &list(&listed));
    assert_eq!(grant.check(&list(&listed), OWN), Check::Allowed);
    let policy = folder_policy(&grant, OWN).unwrap();
    compile(&policy, &listed, &[("q", "billing")]).unwrap();
    assert_eq!(server.count(), 1);
}

// ── The own address, methods and limits ─────────────────────────────────────

/// The own address is refused in each form that reaches this computer, at each build of
/// the policy. Control: with another own port, the same yes opens the address.
#[test]
fn the_own_address_is_never_a_source() {
    let world = World::new();
    let folder = world.folder("notes");
    let own = 4321;
    for host in [
        "127.0.0.1",
        "127.0.0.2",
        "[::1]",
        "0.0.0.0",
        "[::]",
        "[::ffff:7f00:1]",
    ] {
        let url = format!("http://{host}:{own}/a");
        let records = list(&one(&url, ""));
        yes(&folder, &records);
        let grant = Grant::stored(&folder);
        let address: SocketAddr = format!("{host}:{own}").parse().unwrap();
        let refused = Refused::OwnAddress {
            origin: records[0].origin.clone(),
        };
        assert_eq!(
            grant.check(&records, own),
            Check::Refused(refused),
            "{host}"
        );
        let closed = folder_policy(&grant, own).unwrap();
        assert!(closed.check_address(address).is_err(), "{host}");
        assert!(
            closed.check_allow_list(&records[0].origin).is_err(),
            "{host}"
        );
        assert_eq!(grant.check(&records, own + 1), Check::Allowed, "{host}");
        let open = folder_policy(&grant, own + 1).unwrap();
        assert!(open.check_address(address).is_ok(), "control: {host}");
    }
}

/// A name such as `localhost` can not open the own address, also with a yes.
#[test]
fn a_name_does_not_open_the_own_address() {
    let (world, server) = (World::new(), Server::start());
    let folder = world.folder("notes");
    let named = one(&format!("http://localhost:{}/a", server.port), "");
    yes(&folder, &list(&named));
    let grant = Grant::stored(&folder);
    let policy = folder_policy(&grant, server.port).unwrap();
    for address in [
        format!("127.0.0.1:{}", server.port),
        format!("[::1]:{}", server.port),
    ] {
        assert!(policy.check_address(address.parse().unwrap()).is_err());
    }
    assert!(compile(&policy, &named, &[]).is_err());
    assert_eq!(server.count(), 0);
    // Control: the address written as an IP, when it is not the own one.
    let written = one(&server.url("/a"), "");
    yes(&folder, &list(&written));
    compile(&policy_of(&folder), &written, &[]).unwrap();
    assert_eq!(server.count(), 1);
}

/// Only GET and HEAD can get a yes.
#[test]
fn an_effect_method_gets_no_yes() {
    let world = World::new();
    let folder = world.folder("notes");
    for method in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS"] {
        let records = list(&page(&format!(
            "---\ndata:\n  u: {{url: 'https://a.example/a', method: {method}}}\n---\n{{{{u.id}}}}\n"
        )));
        let Check::Refused(Refused::Method { method: seen, .. }) = check(&folder, &records) else {
            panic!("{method}: a refusal");
        };
        assert_eq!(seen.as_str(), method);
        let error = give(
            &folder,
            PersonAtTerminal::stated_by_the_caller(),
            &records,
            &[],
        );
        assert!(
            matches!(error, Err(TrustError::Refused(Refused::Method { .. }))),
            "{method}: {error:?}"
        );
    }
    for (method, more) in [("GET", ""), ("HEAD", ", envelope: true")] {
        let records = list(&page(&format!(
            "---\ndata:\n  u: {{url: 'https://a.example/a', method: {method}{more}}}\n---\n{{{{u.status}}}}\n"
        )));
        yes(&folder, &records);
        assert_eq!(check(&folder, &records), Check::Allowed, "{method}");
    }
}

/// The policy has no method grant and has strict origins: with a yes too, a request with
/// a secret takes no value of another origin. Control: of the same origin it does.
#[test]
fn the_policy_has_strict_origins_and_no_method_grant() {
    let world = World::new();
    let folder = world.folder("notes");
    let from = |first: &str| {
        page(&format!(
            "---\ndata:\n  c: 'https://{first}/c'\n  d:\n    url: 'https://a.example/{{{{c.id}}}}'\n{SECRET}---\n{{{{d.id}}}}\n"
        ))
    };
    let second = |files: &Files| {
        yes(&folder, &list(files));
        let policy = with_key(policy_of(&folder));
        assert!(policy.check_method(mds::Method::Get).is_ok());
        assert!(policy.check_method(mds::Method::Post).is_err());
        let mut given = HashMap::new();
        match from_given(&policy, files, &given, &[]) {
            Ok(Driven::Missing(requests)) => {
                for request in requests {
                    let response = Response::http(200, Vec::new(), br#"{"id":"1"}"#.to_vec());
                    given.insert(request.id(), response);
                }
                from_given(&policy, files, &given, &[])
            }
            other => other,
        }
    };
    let error = second(&from("b.example"))
        .map(|_| ())
        .unwrap_err()
        .serialize();
    assert!(error.message.contains("reference-origin"), "{error:?}");
    assert!(matches!(second(&from("a.example")), Ok(Driven::Missing(_))));
}

/// A record made by hand, with hashes of a fixed text, as the list functions give one.
fn by_hand(entry: &str, origin: Origin) -> EntrySends {
    let text = mds::FixedText::new([1; 32], [2; 32], [3; 32], [4; 32]);
    EntrySends::new("main.mds", entry, origin, mds::Method::Get).with_fixed_text(text)
}

/// `count` records of at most 64 origins.
fn many(count: usize) -> Vec<EntrySends> {
    spread(count, 64)
}

/// `count` records of at most `origins` origins.
fn spread(count: usize, origins: usize) -> Vec<EntrySends> {
    (0..count)
        .map(|number| {
            let origin = origin(&format!("h{}.example", number % origins));
            by_hand(&format!("e{number}"), origin)
        })
        .collect()
}

/// A yes holds at most the 64 origins that one policy can hold: one origin more is
/// refused, and the yes of before still gives a policy.
#[test]
fn a_yes_with_too_many_origins_is_refused_and_the_folder_goes_on() {
    let world = World::new();
    let folder = world.folder("notes");
    let all = spread(65, 65);
    yes(&folder, &all[..64]);
    let person = PersonAtTerminal::stated_by_the_caller();
    let error = give(&folder, person, &all[64..], &[]).unwrap_err();
    assert!(matches!(error, TrustError::TooMany { .. }), "{error:?}");
    assert_eq!(check(&folder, &all[..64]), Check::Allowed);
    folder_policy(&Grant::stored(&folder), OWN).unwrap();

    // A file that another program wrote: the limit of the core is a typed error.
    let file = subfolder(&world).join("yes.json");
    let text = fs::read_to_string(&file).unwrap();
    let start = text.find("\"records\":[").unwrap() + "\"records\":[".len();
    let first = &text[start..start + text[start..].find("}}").unwrap() + 2];
    let more = first.replace("//h0.", "//h64.");
    assert_ne!(first, more);
    fs::write(&file, text.replacen(first, &format!("{first},{more}"), 1)).unwrap();
    let error = folder_policy(&Grant::stored(&folder), OWN).unwrap_err();
    assert!(
        matches!(error, PolicyRefused(mds::PolicyError::TooManyItems)),
        "{error:?}"
    );
}

/// A yes names at most the 16 secrets that one policy can hold, also over two answers.
#[test]
fn a_yes_with_more_than_16_secrets_is_refused() {
    let world = World::new();
    let folder = world.folder("notes");
    let sending = |number: usize| {
        by_hand(&format!("e{number}"), origin("a.example")).with_secrets(vec![format!("K{number}")])
    };
    let full: Vec<EntrySends> = (0..16).map(sending).collect();
    yes(&folder, &full);
    let person = PersonAtTerminal::stated_by_the_caller();
    let error = give(&folder, person, &[sending(16)], &[]).unwrap_err();
    assert!(
        matches!(error, TrustError::TooMany { limit: 16, .. }),
        "{error:?}"
    );
    assert_eq!(check(&folder, &full), Check::Allowed, "control: 16");
}

/// A yes holds at most 1,024 records.
#[test]
fn a_yes_over_a_limit_is_refused() {
    let world = World::new();
    let folder = world.folder("notes");
    let person = PersonAtTerminal::stated_by_the_caller;
    let error = give(&folder, person(), &many(1025), &[]).unwrap_err();
    assert!(matches!(error, TrustError::TooMany { .. }), "{error:?}");
    // The limit is checked before the work, also for one record that comes many times.
    let same = vec![many(1).remove(0); 1025];
    let error = give(&folder, person(), &same, &[]).unwrap_err();
    assert!(matches!(error, TrustError::TooMany { .. }), "{error:?}");
    yes(&folder, &many(1024));

    // A file with more records than a yes can hold is no yes.
    let file = subfolder(&world).join("yes.json");
    let good = fs::read_to_string(&file).unwrap();
    let start = good.find("\"records\":[").unwrap() + "\"records\":[".len();
    let first = &good[start..start + good[start..].find("}}").unwrap() + 2];
    fs::write(&file, good.replacen(first, &format!("{first},{first}"), 1)).unwrap();
    assert_eq!(needs(check(&folder, &many(1))), many(1));
    fs::write(&file, &good).unwrap();
    assert_eq!(check(&folder, &many(1)), Check::Allowed, "control: 1,024");

    let mut one_more = many(1025);
    one_more.drain(..1024);
    let error = give(&folder, person(), &one_more, &[]).unwrap_err();
    assert!(matches!(error, TrustError::TooMany { .. }), "{error:?}");
    let items = vec![AllowItem::parse("a.example").unwrap(); 65];
    let error = Grant::for_run(&items, &[]).unwrap_err();
    assert!(matches!(error, TrustError::TooMany { .. }), "{error:?}");
    Grant::for_run(&items[..64], &[]).unwrap();
}

// ── Change under a lock, and a damaged yes ──────────────────────────────────

/// Two changes at the same time both stay.
#[test]
fn two_yes_at_one_time_both_stay() {
    let world = World::new();
    let folder = world.folder("notes");
    let records = many(2);
    for round in 0..30 {
        remove(&folder).unwrap();
        assert_eq!(needs(check(&folder, &records)), records);
        let start = Barrier::new(2);
        thread::scope(|scope| {
            for record in records.chunks(1) {
                let (start, folder) = (&start, &folder);
                scope.spawn(move || {
                    start.wait();
                    yes(folder, record);
                });
            }
        });
        assert_eq!(check(&folder, &records), Check::Allowed, "round {round}");
    }
}

/// The one subfolder of a world with one live folder.
fn subfolder(world: &World) -> PathBuf {
    let base = world.temp.path().join("base");
    let root = mds_runtime::state::user_base(|_| Some(base.clone().into())).unwrap();
    let found: Vec<_> = fs::read_dir(root.join("mds").join("live"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_dir())
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    found[0].clone()
}

/// A change waits for the lock of the yes, for a fixed time only.
#[cfg(unix)]
#[test]
fn a_change_waits_for_the_lock_of_the_yes() {
    use std::os::fd::AsRawFd as _;

    let world = World::new();
    let folder = world.folder("notes");
    let lock = fs::File::create(subfolder(&world).join("yes.lock")).unwrap();
    // SAFETY: the descriptor is open for as long as `lock` lives.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let person = PersonAtTerminal::stated_by_the_caller();
    let given = give(&folder, person, &many(1), &[]);
    let removed = remove(&folder);
    for result in [given, removed] {
        assert!(
            matches!(result, Err(TrustError::State(StateError::Busy))),
            "{result:?}"
        );
    }
    drop(lock);
    yes(&folder, &many(1));
}

/// Each yes file that can not be trusted or read is no yes. Control: the good file.
#[test]
fn a_damaged_yes_file_is_no_yes() {
    let world = World::new();
    let folder = world.folder("notes");
    let records = list(&asking("https://a.example", "text"));
    yes(&folder, &records);
    let file = subfolder(&world).join("yes.json");
    let good = fs::read_to_string(&file).unwrap();
    let none = |case: &str| {
        assert_eq!(needs(check(&folder, &records)), records, "{case}");
        denied(compile(
            &policy_of(&folder),
            &asking("https://a.example", "text"),
            &[("q", "v")],
        ));
    };
    let hashes = good.find(",\"fixed_text\":").unwrap();
    let end = hashes + good[hashes..].find('}').unwrap() + 1;
    let damaged = [
        String::new(),
        format!("{}{}", &good[..hashes], &good[end..]),
        good.replacen("\"query\":\"", "\"query\":\"0", 1),
        good[..good.len() / 2].to_owned(),
        good.replace("\"version\":1", "\"version\":2"),
        good.replacen("\"identity\":\"", "\"identity\":\"x", 1),
        good.replacen('{', "{\"more\":1,", 1),
        good.replace("\"module\":", "\"more\":1,\"module\":"),
        good.replace("\"name\":", "\"more\":1,\"name\":"),
        good.replace("\"method\":\"GET\"", "\"method\":\"POST\""),
        good.replace("https://a.example:443", "https://a.example:443/p"),
        format!("{good}{}", " ".repeat(1024 * 1024)),
    ];
    for text in &damaged {
        assert_ne!(*text, good);
        fs::write(&file, text).unwrap();
        none(&text[..text.len().min(300)]);
    }
    fs::remove_file(&file).unwrap();
    none("no file");
    fs::create_dir(&file).unwrap();
    none("a folder in its place");
    fs::remove_dir(&file).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let copy = world.temp.path().join("yes-copy");
        fs::write(&copy, &good).unwrap();
        std::os::unix::fs::symlink(&copy, &file).unwrap();
        none("a link");
        fs::remove_file(&file).unwrap();
        fs::write(&file, &good).unwrap();
        for mode in [0o644, 0o000] {
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            none("a mode that is not private or not readable");
        }
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fs::write(&file, &good).unwrap();
    assert_eq!(check(&folder, &records), Check::Allowed, "control");
    remove(&folder).unwrap();
    assert_eq!(needs(check(&folder, &records)), records);
}

/// With no state folder there is no yes: it covers nothing. The origins of a stored yes
/// are given one time each.
#[test]
fn a_yes_gives_its_origins_and_no_yes_covers_nothing() {
    let records = list(&one("https://a.test/x", ""));
    assert_eq!(
        Grant::nothing().check(&records, 0),
        Check::Needs(records.clone())
    );
    assert!(Grant::nothing().origins().is_empty());

    let world = World::new();
    let folder = world.folder("notes");
    let second = by_hand("b", records[0].origin.clone());
    give(
        &folder,
        PersonAtTerminal::stated_by_the_caller(),
        &[records[0].clone(), second],
        &[],
    )
    .unwrap();
    let origins: Vec<String> = Grant::stored(&folder)
        .origins()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(origins, [records[0].origin.to_string()]);
}

/// A secret that an entry had in the stored yes keeps a free answer of that entry out. A
/// page alone does not show it, so a command asks this before it asks a person.
#[test]
fn a_secret_of_an_old_yes_is_told_before_the_question() {
    let origin = origin("https://a.test");
    let record = |secrets: &[&str], sources: Vec<SentSource>| {
        by_hand("a", origin.clone())
            .with_secrets(secrets.iter().map(|name| (*name).to_owned()).collect())
            .with_sources(sources)
    };
    let free = SentSource::Question {
        name: "q".to_owned(),
        free: true,
    };
    let of_entry = SentSource::UrlEntry {
        module: "main.mds".to_owned(),
        entry: "k".to_owned(),
        origin: origin.clone(),
    };
    let keyed = by_hand("k", origin.clone());
    let page = [
        record(&[], vec![free.clone(), of_entry.clone()]),
        keyed.clone(),
    ];

    let world = World::new();
    let folder = world.folder("notes");
    let person = PersonAtTerminal::stated_by_the_caller();
    give(
        &folder,
        person,
        &[keyed.clone().with_secrets(vec!["S".to_owned()])],
        &[],
    )
    .unwrap();
    assert_eq!(
        Grant::nothing().old_secret(&page),
        None,
        "control: no old yes"
    );
    let stored = Grant::stored(&folder);
    assert!(
        matches!(
            stored.old_secret(&page),
            Some(Refused::FreeAnswer { secret: true, .. })
        ),
        "{:?}",
        stored.old_secret(&page)
    );
    // A page that is refused by itself is not the work of the old yes.
    let own = [record(&["S"], vec![free])];
    assert_eq!(stored.old_secret(&own), None);
}

#[cfg(unix)]
#[test]
fn a_new_yes_does_not_drop_the_records_of_a_yes_that_can_not_be_read() {
    let world = World::new();
    let folder = world.folder("docs");
    let records = many(2);
    yes(&folder, &records[..1]);
    world.lock_yes(true);

    let added = give(
        &folder,
        PersonAtTerminal::stated_by_the_caller(),
        &records[1..],
        &[],
    );

    world.lock_yes(false);
    assert!(matches!(added, Err(TrustError::State(_))), "{added:?}");
    assert_eq!(check(&folder, &records[..1]), Check::Allowed);
}

// ── Secrets ─────────────────────────────────────────────────────────────────

/// A record of an entry that sends the secret `name` to `origin`.
fn with_secret_name(entry: &str, origin: Origin, name: &str) -> EntrySends {
    by_hand(entry, origin).with_secrets(vec![name.to_owned()])
}

/// The pages of a folder name at most the 16 secrets that one policy can hold, for a
/// yes and for a run with a list.
#[test]
fn a_folder_names_at_most_sixteen_secrets() {
    let world = World::new();
    let folder = world.folder("notes");
    let to = origin("h.example");
    let records: Vec<EntrySends> = (0..17)
        .map(|n| with_secret_name(&format!("e{n}"), to.clone(), &format!("K{n}")))
        .collect();
    yes(&folder, &records[..16]);
    for one_more in [&records[16..], &records[..]] {
        let error = give(
            &folder,
            PersonAtTerminal::stated_by_the_caller(),
            one_more,
            &[],
        );
        let Err(TrustError::TooMany { limit: 16, what }) = error else {
            panic!("a refusal: {error:?}");
        };
        assert_eq!(what, "secrets");
    }
    folder_policy(&Grant::stored(&folder).with_secrets(&folder), OWN).unwrap();

    let items = [AllowItem::parse("https://h.example").unwrap()];
    Grant::for_run(&items, &records[..16]).unwrap();
    let error = Grant::for_run(&items, &records).unwrap_err();
    assert!(matches!(error, TrustError::TooMany { limit: 16, .. }));
}

/// The policy holds a secret only for the origin that it is set for, and only when the
/// grant took it.
#[test]
fn the_policy_holds_a_secret_for_its_origin_alone() {
    let world = World::new();
    let folder = world.folder("notes");
    let (bound, other) = (origin("h.example"), origin("i.example"));
    let secrets = SecretStore::of(&world.state());
    let value = SecretValue::new("invented".to_owned()).unwrap();
    secrets.set_secret("KEY", &bound, value, None).unwrap();
    yes(&folder, &[with_secret_name("e", bound.clone(), "KEY")]);
    let bound_in = |grant: &Grant| {
        let policy = folder_policy(grant, OWN).unwrap();
        policy.bind_secret("KEY", &bound).is_ok()
    };
    assert!(bound_in(&Grant::stored(&folder).with_secrets(&folder)));
    assert!(!bound_in(&Grant::stored(&folder)));

    yes(&folder, &[with_secret_name("e", other.clone(), "KEY")]);
    let grant = Grant::stored(&folder).with_secrets(&folder);
    let policy = folder_policy(&grant, OWN).unwrap();
    for to in [&bound, &other] {
        assert!(policy.bind_secret("KEY", to).is_err(), "{to}");
    }
}

/// A yes is for one secret name, one header, one prefix and one origin: another one of
/// each needs a new yes. Control: the same text needs none.
#[test]
fn another_secret_header_prefix_or_origin_needs_a_new_yes() {
    let with = |url: &str, header: &str, secret: &str, prefix: &str| {
        list(&page(&format!(
            "---\ndata:\n  u:\n    url: '{url}'\n    headers: {{{header}: {{secret: {secret}, \
             prefix: '{prefix}'}}}}\n---\n{{{{u.id}}}}\n"
        )))
    };
    const URL: &str = "https://h.example/a";
    let world = World::new();
    let folder = world.folder("notes");
    yes(&folder, &with(URL, "authorization", "KEY", "Bearer "));
    let allowed = |records: Vec<EntrySends>| matches!(check(&folder, &records), Check::Allowed);
    assert!(allowed(with(URL, "authorization", "KEY", "Bearer ")));
    for other in [
        with(URL, "authorization", "OTHER", "Bearer "),
        with(URL, "x-key", "KEY", "Bearer "),
        with(URL, "authorization", "KEY", "Token "),
        with("https://i.example/a", "authorization", "KEY", "Bearer "),
    ] {
        assert!(!allowed(other.clone()), "{other:?}");
        assert_eq!(needs(check(&folder, &other)).len(), 1);
    }
}

/// `u` and `w` send the secret that is named for them, if one is; `v` takes a value of
/// `u`, and `e` takes one of `v` and one of `w`.
fn chain(u: Option<&str>, w: Option<&str>) -> Vec<EntrySends> {
    let header = |secret: Option<&str>| match secret {
        Some(name) => format!(", headers: {{x-key: {{secret: {name}, prefix: ''}}}}"),
        None => String::new(),
    };
    let (u, w) = (header(u), header(w));
    list(&page(&format!(
        "---\ndata:\n  u: {{url: 'https://a.test/u'{u}}}\n  w: {{url: 'https://a.test/w'{w}}}\n  \
         v: {{url: 'https://b.test/v?i={{{{u.id}}}}'}}\n  e: {{url: \
         'https://c.test/e?i={{{{v.id}}}}&j={{{{w.id}}}}'}}\n---\n{{{{e}}}}\n"
    )))
}

fn entry_names(records: &[EntrySends]) -> Vec<&str> {
    let mut names: Vec<&str> = records.iter().map(|record| record.entry.as_str()).collect();
    names.sort_unstable();
    names
}

/// Each request that a new secret opens a value of is asked again, through a chain of
/// entries too, and once more for each other secret. A yes with a secret still covers the
/// request with none.
#[test]
fn a_new_secret_asks_again_for_each_request_that_it_opens_a_value_of() {
    let world = World::new();
    let folder = world.folder("notes");
    yes(&folder, &chain(None, None));

    let one = chain(Some("A"), None);
    let asked = needs(check(&folder, &one));
    assert_eq!(entry_names(&asked), ["e", "u", "v"]);
    yes(&folder, &asked);
    assert_eq!(check(&folder, &one), Check::Allowed);
    // `u` has other text with no secret, so only the requests of the same text stay.
    let mut passed_on = chain(None, None);
    passed_on.retain(|record| record.entry == "v" || record.entry == "e");
    assert_eq!(passed_on.len(), 2);
    assert_eq!(check(&folder, &passed_on), Check::Allowed);

    let two = chain(Some("A"), Some("B"));
    let asked = needs(check(&folder, &two));
    assert_eq!(entry_names(&asked), ["e", "w"]);
    yes(&folder, &asked);
    assert_eq!(check(&folder, &two), Check::Allowed);
    let mut fewer = one;
    fewer.retain(|record| record.entry != "w");
    assert_eq!(fewer.len(), 3);
    assert_eq!(check(&folder, &fewer), Check::Allowed);
}

/// The question says why it asks again: a secret opens a value of a request whose text is
/// that of the yes.
#[test]
fn a_yes_of_the_same_text_says_that_a_secret_opens_a_value_now() {
    let world = World::new();
    let folder = world.folder("notes");
    yes(&folder, &chain(None, None));
    let now = chain(Some("A"), None);
    let stored = Grant::stored(&folder);
    let since = |name: &str| {
        let record = now.iter().find(|record| record.entry == name).unwrap();
        stored.since_yes(record, &[])
    };
    for name in ["v", "e"] {
        assert_eq!(since(name), [SinceYes::Opened], "{name}");
    }
    assert_eq!(since("w"), Vec::new(), "control: no secret opens it");
    assert!(
        matches!(since("u").as_slice(), [SinceYes::Text(_)]),
        "{:?}",
        since("u")
    );
}

/// One edit can change several things of a request: the question is told each of them.
#[test]
fn each_change_since_the_yes_is_named() {
    let files = |header: &str, url: &str| {
        page(&format!(
            "---\ndata:\n  k: {{url: 'https://a.test/k'{header}}}\n  u: {{url: \
             '{url}'}}\n---\n{{{{u.id}}}}\n"
        ))
    };
    let keyed = ", headers: {x-key: {secret: KEY, prefix: ''}}";
    let world = World::new();
    let folder = world.folder("notes");
    let before = list(&files("", "https://b.test/{{k.id}}"));
    yes(&folder, &before);
    let since = |url: &str, entry: &str| {
        let now = list(&files(keyed, url));
        Grant::stored(&folder).since_yes(of_entry(&now, entry), &now)
    };

    assert_eq!(
        since("https://b.test/{{k.id}}?x=1", "u"),
        [SinceYes::Text(vec![TextPart::Query]), SinceYes::Opened]
    );
    assert_eq!(
        since("https://c.test/{{k.id}}", "u"),
        [
            SinceYes::Origin(of_entry(&before, "u").origin.clone()),
            SinceYes::Text(vec![TextPart::Address]),
            SinceYes::Opened
        ]
    );
    // Control: the entry with the new header opens no value of itself.
    assert_eq!(
        since("https://b.test/{{k.id}}", "k"),
        [SinceYes::Text(vec![TextPart::Headers])]
    );
}

/// A yes file with no value sources names no list, so the question is told that too when a
/// secret opens a value now.
#[test]
fn a_secret_does_not_hide_that_the_yes_names_no_value_source() {
    let files = |header: &str| {
        page(&format!(
            "---\ndata:\n  k: {{url: 'https://a.test/k'{header}}}\n  u: {{url: \
             'https://b.test/{{{{ask.q}}}}/{{{{k.id}}}}'}}\nask:\n  q: [a]\n---\n{{{{u.id}}}}\n"
        ))
    };
    let world = World::new();
    let folder = world.folder("notes");
    yes(&folder, &list(&files("")));
    without_value_sources(&world);
    let now = list(&files(", headers: {x-key: {secret: KEY, prefix: ''}}"));
    assert_eq!(
        Grant::stored(&folder).since_yes(of_entry(&now, "u"), &now),
        [SinceYes::Opened, SinceYes::SourcesNotNamed]
    );
}

/// Two older yes of one entry: only the nearest says what changed. The first one names the
/// secret, but for a value of another address.
#[test]
fn an_older_yes_with_the_secret_does_not_hide_that_it_opens_a_value_now() {
    let files = |from: &str, header: &str| {
        page(&format!(
            "---\ndata:\n  d: {{url: '{from}'{header}}}\n  u: {{url: \
             'https://b.test/{{{{d.id}}}}'}}\n---\n{{{{u.id}}}}\n"
        ))
    };
    let keyed = ", headers: {x-key: {secret: KEY, prefix: ''}}";
    let world = World::new();
    let folder = world.folder("notes");
    let first = list(&files("https://a.test/d", keyed));
    yes(&folder, &first);
    yes(&folder, &list(&files("https://c.test/d", "")));
    let now = list(&files("https://c.test/d", keyed));
    let u = of_entry(&now, "u");
    assert_eq!(
        Grant::stored(&folder).since_yes(u, &now),
        [SinceYes::Opened]
    );
}

/// `u` sends `KEY`, `v` sends the secret that is named for it, if one is, and `e` takes a
/// value of each.
fn two_sources(v: Option<&str>) -> Vec<EntrySends> {
    let v = v.map_or_else(String::new, |name| {
        format!(", headers: {{x-key: {{secret: {name}, prefix: ''}}}}")
    });
    list(&page(&format!(
        "---\ndata:\n  u: {{url: 'https://a.test/u', headers: {{x-key: {{secret: KEY, prefix: \
         ''}}}}}}\n  v: {{url: 'https://a.test/v'{v}}}\n  e: {{url: \
         'https://c.test/e?i={{{{u.id}}}}&j={{{{v.id}}}}'}}\n---\n{{{{e}}}}\n"
    )))
}

/// The yes names the entry with the secret: `e` takes a value that `KEY` opens, and then
/// its other source sends `KEY` too. That is asked again.
#[test]
fn a_second_source_with_the_same_secret_asks_again() {
    let world = World::new();
    let folder = world.folder("notes");
    yes(&folder, &two_sources(None));
    assert_eq!(check(&folder, &two_sources(None)), Check::Allowed);

    let now = two_sources(Some("KEY"));
    let e = now.iter().find(|record| record.entry == "e").unwrap();
    let since = Grant::stored(&folder).since_yes(e, &[]);
    assert_eq!(since, [SinceYes::Opened]);
    let asked = needs(check(&folder, &now));
    assert_eq!(entry_names(&asked), ["e", "v"]);
    yes(&folder, &asked);
    assert_eq!(check(&folder, &now), Check::Allowed);
}

/// A run approves what the pages send at its start: a secret that a template gets after
/// that does not open a value of one of those requests.
#[test]
fn a_run_does_not_cover_what_a_later_secret_opens() {
    let items = ["https://a.test", "https://b.test", "https://c.test"].map(str::to_owned);
    let run = run(&items, &chain(None, None));
    let asked = needs(run.check(&chain(Some("A"), None), OWN));
    assert_eq!(entry_names(&asked), ["e", "u", "v"]);
}

/// A yes file from before records named what opens a value holds no secret: it stays good
/// for requests with none, and does not cover a value that a secret opens now.
#[test]
fn a_yes_file_that_names_no_opening_secret_stays_good_for_no_secret() {
    let world = World::new();
    let folder = world.folder("notes");
    yes(&folder, &chain(None, None));
    let written = || fs::read_to_string(subfolder(&world).join("yes.json")).unwrap();
    assert!(!written().contains("opened_by"), "an empty list is written");
    assert_eq!(check(&folder, &chain(None, None)), Check::Allowed);
    let now = chain(Some("A"), None);
    yes(&folder, &needs(check(&folder, &now))[..1]);
    assert_eq!(entry_names(&needs(check(&folder, &now))), ["e", "v"]);
    yes(&folder, &needs(check(&folder, &now)));
    assert!(written().contains("\"opened_by\""), "it is not kept");
    assert_eq!(check(&folder, &now), Check::Allowed);
}
