//! `mds changes`: what changed in the values from addresses of a live folder. It reads
//! the records, so it needs no program.

mod common;
mod live_support;
#[allow(dead_code)]
mod net_listener;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use live_support::{outputs, started, stopped, until, Home};
use net_listener::{answer, Server};

/// The standard output of a `mds changes` that could be read.
#[track_caller]
fn changes(home: &Home, args: &[&str]) -> String {
    let (code, out, errors) = outputs(home.mds(&[&["changes"], args].concat()));
    assert_eq!((code, errors.as_str()), (Some(0), ""), "{args:?}: {out}");
    out
}

/// `file` of `folder` as typed, as a message shows it.
fn shown_in(folder: &str, file: &str) -> String {
    Path::new(folder).join(file).display().to_string()
}

fn shown(file: &str) -> String {
    shown_in("notes", file)
}

/// A server whose `id` the test sets. The answer of the path `/s` may be in no store.
fn source() -> (Server, Arc<Mutex<&'static str>>) {
    let id = Arc::new(Mutex::new("seven"));
    let said = Arc::clone(&id);
    let server = Server::plain(move |head| {
        let body = format!(r#"{{"id":"{}"}}"#, said.lock().unwrap());
        let no_store = match head.starts_with("GET /s") {
            true => "Cache-Control: no-store\r\n",
            false => "",
        };
        let headers = format!("Content-Type: application/json\r\n{no_store}");
        Some(answer("200 OK", &headers, &body))
    });
    (server, id)
}

/// A template that reads `path` of the port `port`, and asks again after 5 seconds.
fn reading(port: u16, path: &str) -> String {
    format!(
        "---\ndata:\n  g: {{url: 'http://127.0.0.1:{port}{path}', cache: 5s}}\n---\n\
         id {{{{g.id}}}}\n"
    )
}

#[test]
fn a_change_is_shown_newest_first_with_no_program_too() {
    let home = Home::new();
    let (server, id) = source();
    home.template("deploy", &reading(server.port, "/g"));
    home.template("quiet", &reading(server.port, "/s"));
    home.allow_all();
    let start = started(&home);
    until("no first text", || {
        home.page("deploy").contains("id seven") && home.page("quiet").contains("id seven")
    });
    assert_eq!(
        changes(&home, &["notes"]),
        "No change is recorded for the pages of notes.\n"
    );

    *id.lock().unwrap() = "eight";
    until("no new text", || {
        home.page("deploy").contains("id eight") && home.page("quiet").contains("id eight")
    });
    // The record is written after the page.
    until("no record", || {
        changes(&home, &["notes"]).matches("Z ").count() == 2
    });
    stopped(&home, start);

    let all = changes(&home, &["notes"]);
    let origin = format!("http://127.0.0.1:{}", server.port);
    let block = format!("g from {origin}\n  id: \"seven\" -> \"eight\"\n");
    let deploy = format!(" {}: {block}", shown("deploy.md"));
    assert!(all.contains(&deploy), "{all}");
    let quiet = format!(" {}: g from {origin}\n  changed\n", shown("quiet.md"));
    assert!(all.contains(&quiet), "{all}");
    assert_eq!(all.lines().count(), 4, "{all}");
    let when = all.split(' ').next().unwrap();
    assert!(when.len() == 20 && when.ends_with('Z'), "{when}");

    // The page file, its template, and a folder that is not named.
    let one = changes(&home, &["notes/deploy.md"]);
    assert!(one.ends_with(&deploy), "{one}");
    assert_eq!(one.lines().count(), 2, "{one}");
    assert_eq!(changes(&home, &["notes/_templates/deploy.mds"]), one);
    let mut here = home.mds(&["changes"]);
    here.current_dir(home.notes());
    let from_inside = all
        .replace(&shown("deploy.md"), &shown_in(".", "deploy.md"))
        .replace(&shown("quiet.md"), &shown_in(".", "quiet.md"));
    assert_eq!(outputs(here), (Some(0), from_inside, String::new()));
    assert_eq!(
        changes(&home, &["notes/other.md"]),
        format!("No change is recorded for {}.\n", shown("other.md"))
    );
}

/// The record files of the folder.
fn records(home: &Home) -> Vec<PathBuf> {
    home.files()
        .into_keys()
        .filter(|path| {
            path.is_file()
                && path
                    .parent()
                    .is_some_and(|folder| folder.ends_with("history"))
        })
        .collect()
}

fn millis_ago(seconds: u64) -> u128 {
    let now = SystemTime::now() - Duration::from_secs(seconds);
    now.duration_since(UNIX_EPOCH).unwrap().as_millis()
}

/// One change of a record file, `seconds` old.
fn change(seconds: u64, entry: &str, fields: &str, more: usize, uncounted: bool) -> String {
    format!(
        r#"{{"at":{},"entry":"{entry}","origin":"https://a.test","fields":[{fields}],"more":{more},"uncounted":{uncounted}}}"#,
        millis_ago(seconds)
    )
}

fn field(path: &str, before: &str, after: &str) -> String {
    format!(r#"{{"path":"{path}","before":{before},"after":{after}}}"#)
}

/// The command shows of a record at most 20 changes for each entry and 30 days, also when
/// the file holds more.
#[test]
fn the_21st_change_and_a_change_of_31_days_are_not_shown() {
    let home = Home::new();
    let (server, _id) = source();
    home.template("deploy", &reading(server.port, "/g"));
    home.allow_all();
    let start = started(&home);
    until("no record of the first text", || records(&home).len() == 1);
    stopped(&home, start);

    let mut held = vec![
        change(31 * 24 * 60 * 60, "old", "", 0, false),
        change(29 * 24 * 60 * 60, "month", "", 0, false),
    ];
    // Twenty-one changes of one entry, the oldest first: that of `20` is the oldest.
    for n in (0..21).rev() {
        let one = field("n", &format!(r#""{n}""#), r#""x""#);
        held.push(change(100 + n, "many", &one, 0, false));
    }
    let came = field("b.c[0]", "null", r#""1""#);
    let fields = [
        came,
        field("", r#""\"a\"""#, r#""2""#),
        field("d", r#""3""#, "null"),
    ]
    .join(",");
    held.push(change(60, "shapes", &fields, 2, false));
    // A text of a file is made safe again.
    let unsafe_one = field("e\\u001b", r#""\u001b[2J""#, r#""\n""#);
    held.push(change(30, "wide", &unsafe_one, 7, true));

    let record = records(&home).remove(0);
    let text = fs::read_to_string(&record).unwrap();
    assert!(text.contains(r#""changes":[]"#), "{text}");
    let changes_of = format!(r#""changes":[{}]"#, held.join(","));
    fs::write(&record, text.replace(r#""changes":[]"#, &changes_of)).unwrap();

    let shown = changes(&home, &["notes"]);
    let entries = |name: &str| shown.matches(&format!(": {name} from ")).count();
    assert_eq!((entries("old"), entries("month")), (0, 1), "{shown}");
    assert_eq!(entries("many"), 20, "{shown}");
    assert!(!shown.contains("  n: 20 -> x\n"), "the 21st stays: {shown}");
    assert!(shown.contains("  n: 19 -> x\n"), "{shown}");
    let shapes = "shapes from https://a.test\n  b.c[0]: (no field) -> 1\n  \"a\" -> 2\n  \
                  d: 3 -> (no field)\n  and 2 more\n";
    assert!(shown.contains(shapes), "{shown}");
    let wide = "wide from https://a.test\n  e\\u001B: \\u001B[2J -> \\u000A\n  and more\n";
    assert!(shown.contains(wide), "{shown}");
    assert!(!shown.contains('\u{1b}'), "a control character");
    // The newest first.
    assert!(
        shown.find("wide from") < shown.find("shapes from"),
        "{shown}"
    );
    assert!(
        shown.find("shapes from") < shown.find("many from"),
        "{shown}"
    );
    assert!(
        shown.find("many from") < shown.find("month from"),
        "{shown}"
    );
}

#[test]
fn a_folder_with_no_record_says_so_in_one_sentence_and_makes_nothing() {
    let home = Home::new();
    let before = home.files();
    let shown = changes(&home, &["notes"]);
    assert_eq!(
        shown,
        "This computer does not know notes as a live folder. `mds start notes` makes it one.\n"
    );
    assert_eq!(home.files(), before);

    let (code, out, errors) = outputs(home.mds(&["changes", "notes/deploy.md"]));
    assert_eq!((code, out.as_str()), (Some(2), ""), "{errors}");
    assert!(
        errors.contains("is not a page of a live folder"),
        "{errors}"
    );
    let (code, out, errors) = outputs(home.mds(&["changes", "missing"]));
    let (status, _, said) = outputs(home.mds(&["status", "missing"]));
    assert_eq!((code, out.as_str()), (status, ""), "{errors}");
    assert_eq!(errors, said);
}

#[test]
fn the_help_says_which_changes_it_shows() {
    let home = Home::new();
    let help = changes(&home, &["--help"]);
    let words: Vec<&str> = help.split_whitespace().collect();
    assert!(
        words.join(" ").contains(
            "It shows only the values from addresses, and Git shows the changes of local files."
        ),
        "{help}"
    );
}
