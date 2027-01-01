//! `mds status`: what a live folder does now, and with no folder what each folder that
//! this computer knows does. It only reads.

mod common;
mod live_support;
#[allow(dead_code)]
mod net_listener;

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use live_support::{
    answers_from, outputs, remote, replies, server, started, stopped, until, Home, Run,
};
use mds_runtime::state::StateFolder;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// `file` of the folder as typed, as a message shows it.
fn shown(file: &str) -> String {
    Path::new("notes").join(file).display().to_string()
}

/// The standard output of a status that could be read.
#[track_caller]
fn status(home: &Home, args: &[&str]) -> String {
    let (code, out, errors) = outputs(home.mds(&[&["status"], args].concat()));
    assert_eq!((code, errors.as_str()), (Some(0), ""), "{args:?}: {out}");
    out
}

/// The answer of a program for a status, with `over` in the place of its fields.
fn answer(over: serde_json::Value) -> String {
    let mut answer = serde_json::json!({
        "program": VERSION, "revision": 1, "pages": [], "refused": [], "limit": null,
        "kept": [], "add_to_ignore": [], "faults": [], "watching_off": null, "gone": false,
        "allow_net": false,
    });
    for (name, value) in over.as_object().unwrap() {
        answer[name] = value.clone();
    }
    answer.to_string()
}

fn page(
    name: &str,
    state: Option<&str>,
    end: Option<&str>,
    error: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "page": name, "template": format!("_templates/{name}.mds"),
        "state": state, "end": end, "error": error, "answer_errors": 0, "no_use": [],
    })
}

/// Run `status` while the program of `notes` answers with `body`.
fn with_answer(home: &Home, body: String) -> (Option<i32>, String, String) {
    let fake = replies(body);
    let (file, real) = answers_from(home, fake.port);
    let done = outputs(home.mds(&["status", "notes"]));
    fs::write(file, real).unwrap();
    done
}

#[test]
fn a_folder_that_this_computer_does_not_know_is_said_and_nothing_is_made() {
    let home = Home::new();
    home.template("plain", "A\n");
    let before = home.files();
    assert_eq!(
        status(&home, &["notes"]),
        "This computer does not know notes as a live folder. `mds start notes` makes it one.\n"
    );
    assert_eq!(
        status(&home, &[]),
        "This computer knows no live folder. `mds start <folder>` makes one.\n"
    );
    let (code, out, errors) = outputs(home.mds(&["status", "missing"]));
    assert_eq!((code, out.as_str()), (Some(2), ""), "{errors}");
    assert!(errors.contains("no folder at missing"), "{errors}");
    assert_eq!(home.files(), before);
}

/// The command between the backticks of `text`.
#[track_caller]
fn quoted_command(text: &str) -> &str {
    let command = text.split('`').nth(1);
    command.unwrap_or_else(|| panic!("no command in {text}"))
}

/// A real shell of this system reads the printed command from a script file, and the
/// program that it starts finds the exact folder.
#[cfg(any(unix, windows))]
#[test]
fn a_script_of_this_system_gives_the_folder_of_the_printed_command_to_the_program() {
    let name = "my it's notes";
    let home = Home::new();
    let templates = home.temp.path().join(name).join("_templates");
    fs::create_dir_all(&templates).unwrap();
    fs::write(templates.join("node.mds"), remote(1)).unwrap();
    let said = status(&home, &[name]);
    let line = quoted_command(&said);

    let program = Path::new(env!("CARGO_BIN_EXE_mds"));
    let path = program.parent().unwrap().display();
    #[cfg(unix)]
    let (file, script, mut shell) = (
        "command.sh",
        format!("PATH=\"{path}:$PATH\"\n{line}\n"),
        Command::new("/bin/sh"),
    );
    #[cfg(windows)]
    let (file, script, mut shell) = (
        "command.cmd",
        format!("@echo off\r\nset \"PATH={path};%PATH%\"\r\n{line}\r\n"),
        Command::new("cmd.exe"),
    );
    let file = home.temp.path().join(file);
    fs::write(&file, script).unwrap();
    #[cfg(windows)]
    shell.arg("/c");
    shell.arg(&file).current_dir(home.temp.path());
    for (name, value) in home.mds(&[]).get_envs() {
        if let Some(value) = value {
            shell.env(name, value);
        }
    }
    let (code, _, errors) = outputs(shell);
    // With no terminal, `start` asks for the folder by its name and starts nothing.
    assert_eq!(code, Some(2), "{line}: {errors}");
    assert!(
        errors.starts_with("my it's notes has 1 template."),
        "{line}: {errors}"
    );
}

/// A shell reads `$` also in double quotes, so there is no ready command.
#[test]
fn a_folder_that_no_shell_can_quote_is_named_in_a_sentence() {
    let home = Home::new();
    fs::create_dir_all(home.temp.path().join("a$b")).unwrap();
    assert_eq!(
        status(&home, &["a$b"]),
        "This computer does not know a$b as a live folder. `mds start` in the folder a$b \
         makes it one.\n"
    );
}

#[test]
fn with_no_program_status_names_start_and_shows_the_kept_edits_and_the_stored_yes() {
    let source = server();
    let home = Home::new();
    home.template("in", &remote(source.port));
    home.allow_all();
    stopped(&home, started(&home));
    // A page is read-only, so a person who edits it makes the file again.
    let edited = format!("my edit\n{}", home.page("in"));
    fs::remove_file(home.notes().join("in.md")).unwrap();
    home.put("in.md", &edited);
    let start = started(&home);
    until("the page is not made again", || {
        !home.page("in").contains("my edit")
    });
    stopped(&home, start);

    let before = home.files();
    let out = status(&home, &["notes"]);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 5, "{out}");
    assert_eq!(
        lines[..2],
        [
            "notes: no program keeps it. Run `mds start notes` in a window of its own.",
            "Edits that were kept:",
        ]
    );
    let (edit, file) = lines[2].split_once(" bytes: ").expect("no kept edit");
    let start_of_line = format!("  {}, 20", shown("in.md"));
    assert!(edit.starts_with(&start_of_line), "{out}");
    assert!(edit.contains("Z, "), "{out}");
    assert!(fs::read_to_string(file).unwrap().starts_with("my edit\n"));
    assert_eq!(
        lines[3..],
        [
            "Addresses of the stored yes:".to_owned(),
            format!("  http://127.0.0.1:{}", source.port),
        ]
    );
    assert_eq!(home.files(), before, "status made something");
}

#[test]
fn a_running_program_is_named_with_its_pages_and_what_it_does_not_write() {
    let source = server();
    let home = Home::new();
    home.template("plain", "A\n");
    home.template("in", &remote(source.port));
    home.template(".hidden", "B\n");
    home.put(".ignore", "mine\n");
    let start = Run::start(home.mds(&["start", "notes", "--allow-net", "http://127.0.0.1:1"]));
    start.wait("Ctrl-C stops it");
    let pid = start.child.id();

    let out = status(&home, &["notes"]);
    let head = format!(
        "notes is kept by a window (process {pid}), mds {VERSION}.\n\
         Pages:\n  {}: needs a new start: the run permits only the addresses that its templates \
         read at its start. Start the folder again with an --allow-net that names \
         http://127.0.0.1:{}\n  {}: live\n\
         Not a page, or not written:\n  .hidden: a part of the name begins with `.`\n",
        shown("in.md"),
        source.port,
        shown("plain.md"),
    );
    assert!(out.starts_with(&head), "{out}");
    let ignore = format!(
        "\nAdd these lines to {}, so that a search finds the pages and not the templates:\n",
        shown(".ignore")
    );
    assert!(out.contains(&ignore), "{out}");
    assert!(out.contains("\n/_templates/\n"), "{out}");
    assert!(
        out.ends_with(
            "\nAddresses of the stored yes (this run uses its --allow-net and not the stored \
             yes): none\n"
        ),
        "{out}"
    );
    // The watch can begin between two looks, so only the lines of the pages are compared.
    let quiet = status(&home, &["-q", "notes"]);
    assert!(quiet.starts_with(&head), "{quiet}");
    stopped(&home, start);
}

#[test]
fn each_state_of_a_page_and_each_note_of_a_folder_has_its_line() {
    let home = Home::new();
    home.template("plain", "A\n");
    let start = started(&home);
    let pid = start.child.id();
    let end = Some("2026-12-28T12:05:00Z");
    let body = answer(serde_json::json!({
        "pages": [
            page("a", Some("now"), end, None),
            page("b", Some("old"), None, Some("no answer from g")),
            page("c", Some("no_answer"), None, None),
            page("d", Some("needs_yes"), None, None),
            ({
                let mut unused = page("e", Some("needs_value"), None, None);
                unused["no_use"] = serde_json::json!(["env", "who"]);
                unused
            }),
            page("f", Some("error"), None, Some("a `@if` has no end")),
            page("g", Some("stopped"), None, None),
            page("h", Some("left"), None, None),
            page("i", None, None, None),
            page("j", Some("needs_start"), None, Some("the run permits no more")),
        ],
        "refused": [{"name": "x.y", "why": "why one"}, {"name": "", "why": "and 3 more"}],
        "limit": "the folder has too many templates",
        "faults": ["a fault of the folder"],
        "watching_off": "too many open files",
        "gone": true,
        "add_to_ignore": ["_templates/", "!*.md"],
    }));
    let (code, out, errors) = with_answer(&home, body);
    assert_eq!((code, errors.as_str()), (Some(0), ""), "{out}");
    let [a, b, c, d, e, f, g, h, i, j] =
        ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"].map(|name| shown(&format!("{name}.md")));
    assert_eq!(
        out,
        format!(
            "notes is kept by a window (process {pid}), mds {VERSION}.\n\
             The folder is gone, or it is another folder now. No page is made.\n\
             Pages:\n  \
             {a}: live, until 2026-12-28T12:05:00Z\n  \
             {b}: live but old: no answer from g\n  \
             {c}: no answer now\n  \
             {d}: needs a yes\n  \
             {e}: needs a value; no line of the template uses `env`, `who`\n  \
             {f}: has an error: a `@if` has no end\n  \
             {g}: stopped\n  \
             {h}: no longer in its list\n  \
             {i}: not written yet\n  \
             {j}: needs a new start: the run permits no more\n\
             Not a page, or not written:\n  x.y: why one\n  and 3 more\n\
             the folder has too many templates\n\
             a fault of the folder\n\
             The folder is not watched: too many open files. A regular look still finds \
             changes, each 2 seconds.\n\
             Add these lines to {}, so that a search finds the pages and not the templates:\n\
             _templates/\n!*.md\n\
             Addresses of the stored yes: none\n",
            shown(".ignore"),
        )
    );
    stopped(&home, start);
}

#[test]
fn a_program_of_another_version_is_shown_and_one_with_no_answer_exits_2() {
    let home = Home::new();
    home.template("plain", "A\n");
    let start = started(&home);
    let pid = start.child.id();

    let older = answer(serde_json::json!({"program": "0.0.1"}));
    let (code, out, errors) = with_answer(&home, older);
    assert_eq!((code, errors.as_str()), (Some(0), ""), "{out}");
    assert_eq!(
        out,
        format!(
            "notes is kept by a window (process {pid}), mds 0.0.1.\n\
             That program is mds 0.0.1, and this command is mds {VERSION}. This command changes \
             nothing.\n\
             Pages: none\n\
             Addresses of the stored yes: none\n"
        )
    );

    let (code, out, errors) = with_answer(&home, r#"{"program":"0.0.1"}"#.to_owned());
    assert_eq!(code, Some(2), "{out}{errors}");
    assert!(
        errors.starts_with("notes is kept by mds 0.0.1, and this is mds "),
        "{errors}"
    );
    assert_eq!(
        out,
        format!("notes is kept by a window (process {pid}).\nAddresses of the stored yes: none\n")
    );

    let (code, out, errors) = with_answer(&home, "{}".to_owned());
    assert_eq!((code, errors.as_str()), (Some(2), ""), "{out}");
    assert_eq!(
        out,
        format!(
            "notes is kept by a window (process {pid}). Its pages are not known: the program of \
             this folder does not answer: its answer has another form.\n\
             Addresses of the stored yes: none\n"
        )
    );
    let live = home.live();
    let owner = live.owner_now().unwrap().expect("the program still runs");
    assert!(!live.stop_asked(&owner), "a request was written");
    stopped(&home, start);
}

/// The pages of answers are not named, so the line of their list counts those with an
/// error, and `mds read` of one shows it. Control: a list with no error has no such part.
#[test]
fn the_line_of_a_list_counts_its_answer_pages_with_an_error() {
    const SHOWS: &str = "\n`mds read` of an answer page shows its error.\n";
    for (bad, part) in [
        (&[][..], ""),
        (&["support"], "; 1 answer page has an error"),
        // `con` has no page, so its error is of an answer on demand: it is not counted.
        (
            &["support", "sales", "con"],
            "; 2 answer pages have an error",
        ),
    ] {
        let branches: String = bad
            .iter()
            .map(|team| format!("@if ask.team == \"{team}\":\n{{{{rota.nmae}}}}\n@end\n"))
            .collect();
        let home = Home::new();
        home.put("_templates/rota.json", r#"{"name": "ada"}"#);
        home.template(
            "escalate",
            &format!(
                "---\nask:\n  team: [support, sales, ops, con]\ndata:\n  rota: ./rota.json\n---\n\
                 {branches}Call {{{{rota.name}}}} for {{{{ask.team}}}}.\n"
            ),
        );
        let start = started(&home);
        for team in ["support", "sales", "ops"] {
            let page = format!("escalate/team-{team}");
            until(&format!("{page} is not made"), || {
                !home.page(&page).is_empty()
            });
        }

        let out = status(&home, &["notes"]);
        let head = format!("  {}: live, until ", shown("escalate.md"));
        let line = out.lines().find_map(|line| line.strip_prefix(&head));
        let after_end = line.map(|line| line.trim_start_matches(|c| "0123456789-:TZ".contains(c)));
        assert_eq!(after_end, Some(part), "{out}");
        assert_eq!(out.contains(SHOWS), !bad.is_empty(), "{out}");
        assert!(!out.contains("team-"), "a name holds a value: {out}");

        for team in bad {
            let page = format!("notes/escalate/team-{team}.md");
            let ask = format!("team={team}");
            let args: &[&str] = match *team {
                "con" => &["read", "notes/escalate.md", "--ask", &ask],
                _ => &["read", &page],
            };
            let (code, text, errors) = outputs(home.mds(args));
            assert_eq!((code, text.as_str()), (Some(1), ""), "{errors}");
            let lines: Vec<&str> = errors.lines().collect();
            assert_eq!(lines.len(), 2, "{errors}");
            assert!(
                lines[0].ends_with("Do not use an earlier copy. mds read shows the error."),
                "{errors}"
            );
            assert!(lines[1].starts_with("  "), "{errors}");
            // Of an answer on demand, the error is its code alone.
            let said = if *team == "con" { "mds::" } else { "nmae" };
            assert!(lines[1].contains(said), "{errors}");
        }
        stopped(&home, start);
    }
}

/// A reader that is gone changes nothing, also while the status has lines to give.
#[test]
fn a_closed_output_pipe_keeps_exit_0() {
    let home = Home::new();
    home.template("plain", "A\n");
    home.live();
    for args in [&["status", "notes"][..], &["status"]] {
        let mut command = home.mds(args);
        command.stdout(common::closed_pipe()).stdin(Stdio::null());
        command.stderr(Stdio::piped());
        let done = command.output().unwrap();
        assert_eq!(done.status.code(), Some(0), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&done.stderr), "", "{args:?}");
    }
}

/// No text of another program makes a line or reaches the terminal as it is.
#[test]
fn a_false_program_makes_no_new_line() {
    let home = Home::new();
    home.template("plain", "A\n");
    let start = started(&home);
    let forged = "x\u{1b}[31m\r\nAllowed.\n";
    let body = answer(serde_json::json!({
        "pages": [page(forged, Some("error"), None, Some(forged))],
        "refused": [{"name": forged, "why": forged}],
        "limit": forged,
        "faults": [forged],
        "watching_off": forged,
        "add_to_ignore": [forged],
    }));
    let (code, out, errors) = with_answer(&home, body);
    assert_eq!((code, errors.as_str()), (Some(0), ""), "{out}");
    assert!(!out.contains('\u{1b}') && !out.contains('\r'), "{out:?}");
    // The head, two headings with one line each, three notes, the ignore heading and its
    // line, and the stored yes.
    assert_eq!(out.lines().count(), 11, "{out:?}");
    assert_eq!(out.matches("Allowed.").count(), 8, "{out:?}");
    stopped(&home, start);
}

#[test]
fn with_no_folder_each_known_folder_has_one_line_by_path() {
    let source = server();
    let home = Home::new();
    home.template("plain", "A\n");
    home.template("in", &remote(source.port));
    home.template("bad", "@if nothing:\nx\n");
    let start = Run::start(home.mds(&["start", "notes", "--allow-net", "http://127.0.0.1:1"]));
    start.wait("Ctrl-C stops it");
    let pid = start.child.id();

    let state = StateFolder::open(|name| home.var(name)).unwrap();
    for name in ["zeta", "gone"] {
        let folder = home.temp.path().join(name);
        fs::create_dir(&folder).unwrap();
        state.live(&folder).unwrap();
    }
    let subfolders = || -> Vec<_> {
        let files = home.files();
        let records = files.keys().filter(|path| path.ends_with("record.json"));
        records.cloned().collect()
    };
    let before = subfolders();
    let broken = home.temp.path().join("broken");
    fs::create_dir(&broken).unwrap();
    state.live(&broken).unwrap();
    let damaged = subfolders()
        .into_iter()
        .find(|record| !before.contains(record))
        .unwrap();
    fs::write(&damaged, "x").unwrap();
    fs::remove_dir(home.temp.path().join("gone")).unwrap();

    let top = home.temp.path().canonicalize().unwrap();
    let path = |name: &str| {
        mds::display_native_path(&top.join(name))
            .display()
            .to_string()
    };
    // A folder of the state folder is named below the state folder as it was given.
    let damaged = damaged.parent().unwrap();
    let damaged = mds::display_native_path(damaged).display().to_string();
    let list = |notes: &str| {
        format!(
            "{}: the folder is gone.\n{}: kept by a window (process {pid}){notes}\n\
             {}: no program keeps it.\n\
             {damaged}: this folder of the state folder cannot be read.\n\
             `mds status <folder>` shows the pages of one folder.\n",
            path("gone"),
            path("notes"),
            path("zeta"),
        )
    };
    assert_eq!(
        status(&home, &[]),
        list(". Pages: live: 1; needs a new start: 1; has an error: 1.")
    );

    // A program that gives no answer does not stop the others.
    let fake = replies("{}".to_owned());
    let (file, real) = answers_from(&home, fake.port);
    assert_eq!(status(&home, &[]), list(". It gives no answer."));
    fs::write(&file, real).unwrap();
    let older = replies(r#"{"program":"0.0.1"}"#.to_owned());
    let (file, real) = answers_from(&home, older.port);
    assert_eq!(
        status(&home, &[]),
        list(&format!(", mds 0.0.1, and this is mds {VERSION}."))
    );
    fs::write(file, real).unwrap();
    stopped(&home, start);

    let before = home.files();
    let out = status(&home, &[]);
    assert!(
        out.contains(&format!("{}: no program keeps it.\n", path("notes"))),
        "{out}"
    );
    assert_eq!(home.files(), before, "status made something");
}
