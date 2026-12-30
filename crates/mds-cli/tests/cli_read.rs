//! `mds read`: one live page on standard output, or the reason why it has no good text,
//! with an exit code of its own.

mod common;
mod live_support;
#[allow(dead_code)]
mod net_listener;

use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use live_support::{
    answers_from, outputs, remote, replies, run, server, started, stopped, until, Home, KEYED,
};
use net_listener::{answer, Server};

const TWO: &str = "---\nask:\n  service: [billing, search]\n  env: [prod, test]\n---\n\
                   {{ask.service}} in {{ask.env}}.\n";

/// A server that gives no value.
fn broken_server() -> Server {
    Server::plain(|_| Some(answer("500 Internal Server Error", "", "")))
}

fn read(home: &Home, args: &[&str]) -> (Option<i32>, String, String) {
    outputs(home.mds(&[&["read"], args].concat()))
}

/// `read` of `args` ends with `code` and gives no byte on standard output; the result is
/// its error output.
#[track_caller]
fn refused(home: &Home, args: &[&str], code: i32) -> String {
    let (got, out, errors) = read(home, args);
    assert_eq!(got, Some(code), "{args:?}: {out}{errors}");
    assert_eq!(out, "", "{args:?}: {errors}");
    errors
}

/// `read` of `args` gives `text` and nothing else.
#[track_caller]
fn gives(home: &Home, args: &[&str], text: &str) {
    let (code, out, errors) = read(home, args);
    assert_eq!((code, errors.as_str()), (Some(0), ""), "{args:?}: {out}");
    assert_eq!(out, text, "{args:?}");
}

#[test]
fn a_live_page_goes_to_standard_output_byte_for_byte_by_both_of_its_paths() {
    let home = Home::new();
    home.template("plain", "A {% b %} é\n");
    let start = started(&home);
    let page = home.page("plain");
    assert!(page.contains('é'), "{page}");

    gives(&home, &["notes/plain.md"], &page);
    gives(&home, &["notes/_templates/plain.mds"], &page);
    gives(&home, &["-q", "notes/plain.md"], &page);

    // A reader that is gone changes nothing.
    let mut command = home.mds(&["read", "notes/plain.md"]);
    command.stdout(common::closed_pipe()).stdin(Stdio::null());
    command.stderr(Stdio::piped());
    let done = command.output().unwrap();
    assert_eq!(done.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&done.stderr), "");

    let errors = refused(&home, &["notes/other.md"], 1);
    assert_eq!(
        errors,
        "notes/other.md: the live folder has no page of this name. `mds status notes` shows \
         its pages.\n"
    );
    stopped(&home, start);
}

#[test]
fn an_old_page_is_given_with_exit_0() {
    let fails = Arc::new(AtomicBool::new(false));
    let failing = fails.clone();
    let source = Server::plain(move |_| {
        Some(if failing.load(Ordering::SeqCst) {
            answer("500 Internal Server Error", "", "")
        } else {
            answer(
                "200 OK",
                "Content-Type: application/json\r\n",
                r#"{"id":"seven"}"#,
            )
        })
    });
    let home = Home::new();
    home.template("in", &remote(source.port).replace("cache: 1h", "cache: 5s"));
    home.allow_all();
    let start = started(&home);
    let (code, out, _) = read(&home, &["notes/in.md"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("id seven") && !out.contains("OLD:"), "{out}");

    fails.store(true, Ordering::SeqCst);
    // The file is written first, and then the program shows the page.
    until("the page is not old", || {
        read(&home, &["notes/in.md"]).1.contains("OLD:")
    });
    let (code, out, errors) = read(&home, &["notes/in.md"]);
    assert_eq!((code, errors.as_str()), (Some(0), ""), "{out}");
    assert!(out.contains("OLD:") && out.contains("id seven"), "{out}");
    stopped(&home, start);
}

#[test]
fn a_page_whose_source_gives_no_answer_exits_6() {
    for (source, code) in [(broken_server(), 6), (server(), 0)] {
        let home = Home::new();
        home.template("in", &remote(source.port));
        home.allow_all();
        let start = started(&home);
        let (got, out, errors) = read(&home, &["notes/in.md"]);
        assert_eq!(got, Some(code), "{out}{errors}");
        if code == 0 {
            assert!(out.contains("id seven"), "{out}");
        } else {
            assert_eq!(out, "", "{errors}");
            assert!(
                errors.starts_with("notes/in.md: No answer now. g (127.0.0.1:"),
                "{errors}"
            );
            assert_eq!(errors.lines().count(), 1, "{errors}");
        }
        stopped(&home, start);
    }
}

#[test]
fn with_no_program_and_after_a_stop_read_exits_6_and_names_start() {
    let home = Home::new();
    home.template("plain", "A\n");
    home.live();
    let no_program = "notes/plain.md: no answer now, because no program keeps notes. Run \
                      `mds start notes` in a window of its own.\n";
    let before = home.files();
    assert_eq!(refused(&home, &["notes/plain.md"], 6), no_program);
    assert_eq!(home.files(), before, "read made something");

    stopped(&home, started(&home));
    assert!(!home.page("plain").is_empty());
    assert_eq!(refused(&home, &["notes/plain.md"], 6), no_program);
}

#[test]
fn a_page_that_needs_a_yes_exits_7() {
    let source = server();
    let home = Home::new();
    home.template("plain", "A\n");
    let start = started(&home);
    // A template that comes after the start waits for a yes.
    home.template("in", &remote(source.port));
    start.wait("needs your yes");
    assert_eq!(
        refused(&home, &["notes/in.md"], 7),
        "notes/in.md: needs a yes before it reads a network address. A person must run `mds \
         allow notes` in a terminal. A program must not do this for them.\n"
    );
    assert_eq!(source.connections(), 0);
    stopped(&home, start);

    home.allow_all();
    let start = started(&home);
    let (code, out, _) = read(&home, &["notes/in.md"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("id seven"), "{out}");
    stopped(&home, start);
}

/// A page that waits for a secret exits 7 too, with the command that a person runs. The
/// status says it as well.
#[test]
fn a_page_that_needs_a_secret_exits_7_with_the_command() {
    const WHY: &str = "The secret `KEY` is not set. A person must run `mds secret set KEY \
                       --for https://a.test` in a terminal.";
    let home = Home::new();
    home.template("keyed", KEYED);
    home.allow_all();
    let start = started(&home);
    assert_eq!(
        refused(&home, &["notes/keyed.md"], 7),
        format!(
            "notes/keyed.md: needs a secret before it reads a network address. A program must \
             not set it for a person.\n  {WHY}\n"
        )
    );
    let (code, status, _) = outputs(home.mds(&["status", "notes"]));
    assert_eq!(code, Some(0), "{status}");
    let shown = Path::new("notes").join("keyed.md");
    let line = format!("  {}: needs a secret: {WHY}\n", shown.display());
    assert!(status.contains(&line), "{status}");
    stopped(&home, start);
}

/// The command that `errors` prints for the answers, as its words. A word is plain or in
/// double quotes, which a POSIX shell and Windows both read.
#[track_caller]
fn printed_command(errors: &str) -> (String, Vec<String>) {
    let line = errors
        .lines()
        .find_map(|line| line.strip_prefix("  mds "))
        .unwrap_or_else(|| panic!("no command in {errors}"));
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => quoted = !quoted,
            ' ' if !quoted => words.push(std::mem::take(&mut word)),
            _ => word.push(c),
        }
    }
    words.push(word);
    (format!("mds {line}"), words)
}

/// Run the command of `errors` as it stands, with `values` for each VALUE in turn, and
/// give its page.
#[track_caller]
fn answered(home: &Home, errors: &str, values: &[&str]) -> String {
    let (mut line, mut words) = printed_command(errors);
    for value in values {
        line = line.replacen("=VALUE", &format!("={value}"), 1);
        let open = words.iter_mut().find(|word| word.ends_with("=VALUE"));
        let open = open.unwrap_or_else(|| panic!("no VALUE left in {errors}"));
        *open = open.replace("=VALUE", &format!("={value}"));
    }
    assert!(!line.contains("=VALUE"), "{line}");
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let (code, out, errors) = outputs(home.mds(&words));
    assert_eq!(code, Some(0), "{line}: {errors}");
    by_a_shell(home, &line, &out);
    out
}

/// A POSIX shell reads `line` as the words that gave `out`.
#[cfg(unix)]
#[track_caller]
fn by_a_shell(home: &Home, line: &str, out: &str) {
    let script = home.temp.path().join("command.sh");
    let mds = home.mds(&[]).get_program().to_string_lossy().into_owned();
    fs::write(&script, line.replacen("mds ", &format!("'{mds}' "), 1)).unwrap();
    let mut shell = std::process::Command::new("/bin/sh");
    shell.arg(&script).current_dir(home.temp.path());
    for (name, value) in home.mds(&[]).get_envs() {
        if let Some(value) = value {
            shell.env(name, value);
        }
    }
    let (code, got, errors) = outputs(shell);
    assert_eq!(code, Some(0), "{line}: {errors}");
    assert_eq!(got, out, "{line}");
    fs::remove_file(script).unwrap();
}

#[cfg(not(unix))]
fn by_a_shell(_: &Home, _: &str, _: &str) {}

#[test]
fn a_missing_and_a_wrong_answer_exit_8_with_the_command_that_answers() {
    let home = Home::new();
    home.template("two", TWO);
    let start = started(&home);

    let missing = refused(&home, &["notes/two.md"], 8);
    assert_eq!(
        missing,
        "notes/two.md: \"two\" needs a value for a question.\n  \
         ask `service`: billing | search\n    \
         line 6: {{ask.service}} in {{ask.env}}.\n  \
         ask `env`: prod | test\n    \
         line 6: {{ask.service}} in {{ask.env}}.\n\
         To answer, put a value in the place of each VALUE:\n  \
         mds read notes/two.md --ask service=VALUE --ask env=VALUE\n"
    );
    let page = answered(&home, &missing, &["search", "test"]);
    assert!(page.contains("search in test."), "{page}");

    let one = refused(&home, &["notes/two.md", "--ask", "env=test"], 8);
    assert_eq!(
        one,
        "notes/two.md: \"two\" needs a value for a question.\n  \
         ask `service`: billing | search\n    \
         line 6: {{ask.service}} in {{ask.env}}.\n\
         To answer, put a value in the place of each VALUE:\n  \
         mds read notes/two.md --ask service=VALUE --ask env=test\n"
    );

    let wrong = [
        "notes/two.md",
        "--ask",
        "service=nothing",
        "--ask",
        "env=prod",
    ];
    let wrong = refused(&home, &wrong, 8);
    assert_eq!(
        wrong,
        "notes/two.md: \"two\" needs a value for a question.\n  \
         ask `service` (the answer is wrong): billing | search\n    \
         line 6: {{ask.service}} in {{ask.env}}.\n\
         To answer, put a value in the place of each VALUE:\n  \
         mds read notes/two.md --ask service=VALUE --ask env=prod\n"
    );
    let page = answered(&home, &wrong, &["billing"]);
    assert!(page.contains("billing in prod."), "{page}");

    let not_known = [
        "notes/two.md",
        "--ask",
        "colour=red",
        "--ask",
        "env=prod",
        "--ask",
        "service=search",
    ];
    let not_known = refused(&home, &not_known, 8);
    assert_eq!(
        not_known,
        "notes/two.md: \"two\" needs a value for a question.\n  \
         the page has no question `colour`\n\
         To answer, run:\n  \
         mds read notes/two.md --ask service=search --ask env=prod\n"
    );
    let page = answered(&home, &not_known, &[]);
    assert!(page.contains("search in prod."), "{page}");
    stopped(&home, start);
}

/// The reader sees the title of the page, each choice and the lines that use a question,
/// and hears of a question that no line uses.
#[test]
fn a_question_comes_with_the_title_of_its_page_and_the_lines_that_use_it() {
    let home = Home::new();
    let team = "Review team: {{ask.team}}\n".repeat(7);
    home.template(
        "note",
        &format!(
            "---\nask:\n  team: [Support, Operations]\n  who: text\n  colour: [red]\n---\n\
             # Ticket note\n\n{team}@if ask.who == \"x\":\nWrite to them.\n@end\n"
        ),
    );
    let start = started(&home);

    let errors = refused(&home, &["notes/note.md"], 8);

    let lines: String = (9..14)
        .map(|line| format!("    line {line}: Review team: {{{{ask.team}}}}\n"))
        .collect();
    assert_eq!(
        errors,
        format!(
            "notes/note.md: \"Ticket note\" needs a value for a question.\n  \
             ask `team`: Support | Operations\n{lines}    and 2 more\n  \
             ask `who`: free text\n    \
             line 16: @if ask.who == \"x\":\n    \
             line 17: Write to them.\n  \
             ask `colour`: red\n    \
             no line of the template uses this question\n\
             To answer, put a value in the place of each VALUE:\n  \
             mds read notes/note.md --ask team=VALUE --ask who=VALUE --ask colour=VALUE\n"
        )
    );
    let (code, status, errors) = outputs(home.mds(&["status", "notes"]));
    assert_eq!((code, errors.as_str()), (Some(0), ""), "{status}");
    let line = status.lines().find(|line| line.contains("note.md"));
    let line = line.unwrap_or_else(|| panic!("{status}"));
    assert!(
        line.ends_with(": needs a value; no line of the template uses `colour`"),
        "{line}"
    );
    stopped(&home, start);
}

/// A path and an answer with a space stay one word of the printed command.
#[test]
fn the_printed_command_works_for_a_page_with_a_space_in_its_path() {
    let home = Home::new();
    home.template(
        "ops/my page",
        "---\nask:\n  who: text\n  env: [prod, test]\n---\n{{ask.who}} in {{ask.env}}.\n",
    );
    let start = started(&home);
    let args = ["notes/ops/my page.md", "--ask", "who=John Smith"];
    let errors = refused(&home, &args, 8);
    assert!(
        errors.ends_with(
            "\n  mds read \"notes/ops/my page.md\" --ask \"who=John Smith\" --ask env=VALUE\n"
        ),
        "{errors}"
    );
    let page = answered(&home, &errors, &["test"]);
    assert!(page.contains("John Smith in test."), "{page}");

    // A shell reads `$` also in double quotes, so there is no ready command.
    let args = ["notes/ops/my page.md", "--ask", "who=$HOME"];
    let errors = refused(&home, &args, 8);
    let file = Path::new("notes/ops/my page.md").display();
    let sentence = format!(
        "\nTo answer, run `mds read` for the page {file} with `--ask name=VALUE` for each of: \
         who, env.\n"
    );
    assert!(errors.ends_with(&sentence), "{errors}");
    assert!(!errors.contains("$HOME"), "{errors}");
    stopped(&home, start);
}

#[test]
fn an_answer_that_left_its_list_names_the_page_of_the_list() {
    let one = "---\nask:\n  service: [billing, search]\n---\n{{ask.service}} now.\n";
    let home = Home::new();
    home.template("deploy", one);
    let start = started(&home);
    until("no answer page", || {
        home.page("deploy/service-search").contains("search now.")
    });
    home.template("deploy", &one.replace(", search", ""));
    until("the answer page stays", || {
        read(&home, &["notes/deploy/service-search.md"]).0 == Some(8)
    });

    let errors = refused(&home, &["notes/deploy/service-search.md"], 8);
    // The page of the list is named below the folder as typed, as Windows joins it too.
    let list = Path::new("notes").join("deploy.md").display().to_string();
    // A command quotes a path with the separator of Windows.
    let list = if cfg!(windows) {
        format!("\"{list}\"")
    } else {
        list
    };
    assert!(
        errors.ends_with(&format!("\n  mds read {list} --ask service=VALUE\n")),
        "{errors}"
    );
    let page = answered(&home, &errors, &["billing"]);
    assert!(page.contains("billing now."), "{page}");
    stopped(&home, start);
}

#[test]
fn a_template_with_an_error_exits_1() {
    let home = Home::new();
    home.template("bad", "@if nothing:\nx\n");
    let start = started(&home);
    let errors = refused(&home, &["notes/bad.md"], 1);
    assert!(
        errors.starts_with(
            "notes/bad.md: No answer now. The template of this page has an error (mds::"
        ),
        "{errors}"
    );
    let lines: Vec<&str> = errors.lines().collect();
    assert_eq!(lines.len(), 2, "{errors}");
    assert!(lines[1].starts_with("  "), "{errors}");
    assert!(lines[1].contains("unclosed @if block"), "{errors}");
    assert!(!errors.contains("<!--"), "{errors}");
    stopped(&home, start);
}

#[test]
fn wrong_use_and_a_path_in_no_live_folder_exit_2() {
    let home = Home::new();
    home.template("plain", "A\n");
    let before = home.files();
    let outside = "notes/plain.md: is not in a live folder. A live folder is a folder that \
                   `mds start` keeps current.\n";
    assert_eq!(refused(&home, &["notes/plain.md"], 2), outside);
    assert_eq!(home.files(), before, "read made something");

    home.template("two", TWO);
    let start = started(&home);
    assert_eq!(
        refused(&home, &["plain.md"], 2),
        outside.replace("notes/", "")
    );
    let errors = refused(&home, &["notes/plain.md", "--ask", "nothing"], 2);
    assert!(errors.contains("Use --ask <name>=<value>."), "{errors}");
    let errors = refused(&home, &["notes/plain.md", "--ask", "=x"], 2);
    assert!(errors.contains("each with a name"), "{errors}");

    let long = "é".repeat(200);
    let answers: Vec<String> = "abcdefgh".chars().map(|n| format!("{n}={long}")).collect();
    let mut args = vec!["notes/plain.md"];
    for answer in &answers {
        args.extend(["--ask", answer]);
    }
    let errors = refused(&home, &args, 2);
    assert!(errors.contains("too large"), "{errors}");

    // A name that is given two times warns as in `mds build`, and the last one counts.
    let twice = ["notes/two.md", "--ask", "env=no", "--ask", "env=test"];
    let errors = refused(&home, &twice, 8);
    assert!(
        errors.starts_with("warning: answer 'env' is set more than once in --ask")
            && errors.ends_with(" --ask service=VALUE --ask env=test\n"),
        "{errors}"
    );
    stopped(&home, start);
}

/// A state folder that another user could read is a fault, and no page is given.
#[cfg(unix)]
#[test]
fn a_fault_of_the_state_folder_exits_2() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = Home::new();
    home.template("plain", "A\n");
    home.live();
    let files = home.files();
    let state = files.keys().find(|path| path.ends_with("mds")).unwrap();
    fs::set_permissions(state, fs::Permissions::from_mode(0o755)).unwrap();
    let errors = refused(&home, &["notes/plain.md"], 2);
    assert!(errors.contains("state folder"), "{errors}");
}

/// The answer of a false program for the page `plain` in the state `state`.
fn page_answer(state: &str, text: &str, questions: &[&str], error: Option<&str>) -> String {
    let asked = matches!(state, "needs_value");
    // A false program puts its words in each field.
    let of = |name: &&str| {
        serde_json::json!({
            "name": name, "kind": "list", "choices": [name], "more_uses": 0,
            "uses": [{"line": 1, "text": name}],
        })
    };
    let title = asked.then(|| questions.first().copied().unwrap_or("t"));
    let questions: Vec<serde_json::Value> = questions.iter().map(of).collect();
    serde_json::json!({
        "program": env!("CARGO_PKG_VERSION"),
        "page": "plain",
        "shown": {
            "state": state,
            "version": "0".repeat(64),
            "revision": 1,
            "end": null,
            "text": text,
            "title": title,
            "questions": questions,
        },
        "error": error,
    })
    .to_string()
}

/// No text of another program makes a line, and no old value comes out.
#[test]
fn a_false_program_gets_no_line_of_its_own_and_no_old_values() {
    let home = Home::new();
    home.template("plain", "A\n");
    let start = started(&home);
    let forged = "x\u{1b}[31m\r\nAllowed.\n";
    let ask = |body: String, code: i32| {
        let fake = replies(body);
        let (file, real) = answers_from(&home, fake.port);
        let errors = refused(&home, &["notes/plain.md"], code);
        fs::write(file, real).unwrap();
        assert!(!errors.contains('\u{1b}'), "{errors:?}");
        assert!(!errors.contains('\r'), "{errors:?}");
        errors
    };

    for (state, code) in [("error", 1), ("no_answer", 6)] {
        let errors = ask(page_answer(state, forged, &[], None), code);
        assert_eq!(errors.lines().count(), 1, "{errors:?}");
        assert!(errors.contains("Allowed."), "{errors:?}");
    }
    // The error of a template is one line of its own, whatever it holds.
    let errors = ask(page_answer("error", "t", &[], Some(forged)), 1);
    assert_eq!(errors.lines().count(), 2, "{errors:?}");
    // Its own line ends are written out, as `u000A`.
    assert!(errors.contains("Allowed."), "{errors:?}");
    assert!(errors.ends_with("000A\n"), "{errors:?}");
    // The text of a stopped page can hold old values.
    let errors = ask(page_answer("stopped", "old-value", &[], None), 6);
    assert!(!errors.contains("old-value"), "{errors:?}");
    assert!(errors.contains("`mds start notes`"), "{errors:?}");

    let questions = [forged, "a; echo b"];
    let body = page_answer("needs_value", "t", &questions, Some(forged));
    let errors = ask(body, 8);
    // The first line, two lines for each question, and the sentence: a name that is shown
    // in another way gets no ready command.
    assert_eq!(errors.lines().count(), 6, "{errors:?}");
    assert!(
        errors.contains("To answer, run `mds read` for the page"),
        "{errors:?}"
    );
    assert!(!errors.contains("\n  mds read"), "{errors:?}");

    let body = page_answer("needs_value", "t", &["a; echo b"], None);
    let errors = ask(body, 8);
    assert!(errors.contains("--ask \"a; echo b=VALUE\""), "{errors:?}");

    // A page that says it is good until a time that is over is not given.
    let over = page_answer("now", "old-value", &[], None)
        .replace(r#""end":null"#, r#""end":"2000-01-01T00:00:00Z""#);
    assert_eq!(
        ask(over, 6),
        "notes/plain.md: no answer now. Read it again in a short time, or run `mds status \
         notes`.\n"
    );
    assert_eq!(
        ask("{}".to_owned(), 6),
        "notes/plain.md: no answer now: the program of this folder does not answer: its \
         answer has another form. `mds status notes` shows more.\n"
    );

    let errors = ask(r#"{"program":"0.0.1"}"#.to_owned(), 6);
    assert_eq!(
        errors,
        format!(
            "notes is kept by mds 0.0.1, and this is mds {}. Stop it with Ctrl-C in its \
             window, then run `mds start notes` again.\n",
            env!("CARGO_PKG_VERSION")
        )
    );
    // The control: the real program still answers.
    gives(&home, &["notes/plain.md"], &home.page("plain"));
    let (code, text) = run(home.mds(&["stop", "notes"]));
    assert_eq!(code, Some(0), "{text}");
    start.finish();
}

/// Two pages read one address, one with the envelope. The status goes 200, 404, 200 and
/// 404 again, and then the program starts again. The page with the envelope shows each
/// status. The other one keeps its good value with the line `OLD:`, also in a new
/// compile, and has no answer when it starts with the 404: exit 6.
#[test]
fn an_error_status_is_a_value_with_the_envelope_and_no_answer_without_it() {
    let missing = Arc::new(AtomicBool::new(false));
    let not_found = missing.clone();
    let source = Server::plain(move |_| {
        let status = if not_found.load(Ordering::SeqCst) {
            "404 Not Found"
        } else {
            "200 OK"
        };
        Some(answer(
            status,
            "Content-Type: application/json\r\n",
            r#"{"id":"seven"}"#,
        ))
    });
    let home = Home::new();
    let bare = remote(source.port).replace("cache: 1h", "cache: 5s");
    home.template("bare", &bare);
    let wrapped = bare
        .replace("cache: 5s", "cache: 5s, envelope: true")
        .replace("id {{g.id}}", "status {{g.status}}");
    home.template("wrapped", &wrapped);
    // A page that decides shows no old value, so it says why it has no answer.
    let chooses = bare.replace("id {{g.id}}", "@if g.id == \"seven\":\nyes\n@end");
    home.template("chooses", &chooses);
    home.allow_all();
    let shown = |page: &str| read(&home, &[page]).1;
    let text = |page: &str| {
        let (code, out, errors) = read(&home, &[page]);
        assert_eq!((code, errors.as_str()), (Some(0), ""), "{page}: {out}");
        out
    };
    let good = |status: &str| {
        let bare = shown("notes/bare.md");
        shown("notes/wrapped.md").contains(status)
            && bare.contains("id seven")
            && !bare.contains("OLD:")
    };
    let start = started(&home);
    assert!(good("status 200"));

    missing.store(true, Ordering::SeqCst);
    until("the page without the envelope is not old", || {
        shown("notes/bare.md").contains("OLD:")
    });
    let old = text("notes/bare.md");
    assert!(old.contains("id seven"), "{old}");
    until("the page that decides still has a text", || {
        read(&home, &["notes/chooses.md"]).0 == Some(6)
    });
    let errors = refused(&home, &["notes/chooses.md"], 6);
    assert!(errors.contains("HTTP status 404"), "{errors}");
    let wrapped = text("notes/wrapped.md");
    assert!(
        wrapped.contains("status 404") && !wrapped.contains("OLD:"),
        "{wrapped}"
    );

    home.template("bare", &bare.replace("id {{g.id}}", "now id {{g.id}}"));
    until("the page was not made again", || {
        shown("notes/bare.md").contains("now id seven")
    });
    let again = text("notes/bare.md");
    assert!(again.contains("OLD:"), "{again}");

    missing.store(false, Ordering::SeqCst);
    until("the pages are not good again", || good("status 200"));

    missing.store(true, Ordering::SeqCst);
    until("the status is not shown", || {
        shown("notes/wrapped.md").contains("status 404")
    });
    stopped(&home, start);
    let start = started(&home);
    let errors = refused(&home, &["notes/bare.md"], 6);
    assert!(
        errors.starts_with("notes/bare.md: No answer now. g (127.0.0.1:")
            && errors.contains("HTTP status 404"),
        "{errors}"
    );
    assert!(text("notes/wrapped.md").contains("status 404"));

    // A page that loses the envelope has no value of its own to keep.
    home.template("wrapped", &bare);
    until("the page without the envelope still has a text", || {
        read(&home, &["notes/wrapped.md"]).0 == Some(6)
    });
    stopped(&home, start);
}

/// A page that can never have a text says why, and does not ask for a second read.
#[test]
fn a_page_that_can_never_have_a_text_says_why() {
    let home = Home::new();
    home.template("chat", "@message system:\nhi\n@end\n");
    let start = started(&home);
    let errors = refused(&home, &["notes/chat.md"], 1);
    assert!(errors.contains("`@message`"), "{errors}");
    assert!(!errors.contains("Read it again"), "{errors}");
    stopped(&home, start);
}
