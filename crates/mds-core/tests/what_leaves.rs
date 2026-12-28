//! What each URL entry sends: the list a host reads before it sends, and the closed list
//! that the core holds each request to.

use std::collections::HashMap;

use mds::{list_sends_virtual_fs, EntrySends, MdsError, Method, SentSource, Value, VirtualFs};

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

/// An answer lists its question. A question with a list from data lists that data too:
/// the answer is a copy of one of its values.
#[test]
fn a_question_lists_the_source_of_its_choices() {
    let list = list(&[
        ("names.json", r#"["a"]"#),
        (
            "main.mds",
            "---\ndata:\n  names: ./names.json\n  u: https://a.example/{{ask.free}}\n  v: https://a.example/{{ask.picked}}\nask:\n  free: text\n  picked: {from: names}\n---\n{{u}}{{v}}\n",
        ),
    ])
    .unwrap();
    let question = |name: &str| SentSource::Question { name: name.into() };
    assert_sources(entry(&list, "u"), &[question("free")]);
    assert_sources(entry(&list, "v"), &[question("picked"), file("names.json")]);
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
