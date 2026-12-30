//! `mds allow`, and the question that it shares with `mds start`: who can answer it, what
//! it says, and what a yes stores.

mod common;
mod live_support;
#[allow(dead_code)]
mod net_listener;

use live_support::{remote, run, server, Home, KEYED};
use mds::EntrySends;
use mds_runtime::folder::{list_pages, scan};
use mds_runtime::publisher::Guard;
use mds_runtime::state::LiveFolder;
use mds_runtime::trust::{give, PersonAtTerminal};

const ALLOW: &str = "Allow this for this folder?";
const NOT_A_TERMINAL: &str = "A person must run this command in a terminal. Nothing is stored.";

/// A home whose one template reads the port `port`.
fn one_remote(port: u16) -> Home {
    let home = Home::new();
    home.template("node", &remote(port));
    home
}

#[test]
fn with_no_terminal_start_and_allow_print_the_question_and_change_nothing() {
    let server = server();
    let port = server.port;
    let home = one_remote(port);
    let before = home.files();
    for command in ["start", "allow"] {
        let (code, text) = run(home.mds(&[command, "notes"]));
        assert_eq!(code, Some(2), "{command}: {text}");
        let question = format!(
            "notes has 1 template. It reads a network address:\n  \
             http://127.0.0.1:{port} (a program on this computer)\n    \
             _templates/node.mds, entry `g`: the request sends only the address and the \
             headers in the template.\n\
             No other text of this folder leaves.\n{ALLOW}\n{NOT_A_TERMINAL}\n"
        );
        assert_eq!(text, question, "{command}");
        assert_eq!(home.files(), before, "{command} made or changed a file");
    }
    assert_eq!(server.connections(), 0);
}

#[test]
fn the_question_names_each_file_value_and_question_that_a_request_sends() {
    let home = Home::new();
    home.put(
        "_templates/_lib.mds",
        "---\ntype: mds\ndata:\n  lib: {url: 'https://status.example/lib', cache: 1h}\n---\n\
         @define f():\n{{lib.id}}\n@end\n",
    );
    home.put("_templates/names.json", r#"{"team": "a"}"#);
    home.template(
        "deploy",
        "---\ndata:\n  cfg: ./names.json\n  s:\n    url: \
         'https://status.example/s?q={{ask.service}}&t={{cfg.team}}&v={{version}}&f={{ask.free}}'\n\
         version: '2'\nask:\n  service: [api, web]\n  free: text\n---\n@import \"./_lib.mds\" as lib\n\
         {{s.id}} {{lib.f()}}\n",
    );
    home.template("plain", "A\n");
    let (code, text) = run(home.mds(&["allow", "notes"]));
    assert_eq!(code, Some(2), "{text}");
    for line in [
        "notes has 2 templates. 1 of them reads network addresses:\n",
        "\n  https://status.example\n",
        "\n    _templates/deploy.mds, entry `lib` from `_templates/_lib.mds`: the request sends \
         only the address and the headers in the template.\n",
    ] {
        assert!(text.contains(line), "{line:?} is not in:\n{text}");
    }
    let sends = text
        .lines()
        .find(|line| line.contains("entry `s`"))
        .unwrap_or_else(|| panic!("no line of `s`:\n{text}"));
    for part in [
        "the answer to the question `service`, ",
        "the answer to the question `free` (a reader can type any text)",
        "the data file `_templates/names.json`",
        "the value `version` in the header of `_templates/deploy.mds`",
    ] {
        assert!(sends.contains(part), "{part:?} is not in: {sends}");
    }
    assert!(!sends.contains("sends only"), "{sends}");
}

/// A name of a file can hold a line break or an escape sign. No such name draws a line of
/// the question.
#[cfg(unix)]
#[test]
fn a_template_name_can_not_change_the_lines_of_the_question() {
    let server = server();
    let home = one_remote(server.port);
    let (_, clean) = run(home.mds(&["allow", "notes"]));
    let esc = char::from(0x1b);
    let bad = format!("x\n{ALLOW} [y{esc}[2J");
    home.template(&bad, &remote(server.port));
    let (code, text) = run(home.mds(&["allow", "notes"]));
    assert_eq!(code, Some(2), "{text}");
    assert!(!text.contains(esc), "{text:?}");
    let asked = |text: &str| text.lines().filter(|line| line.starts_with(ALLOW)).count();
    assert_eq!(asked(&text), 1, "{text}");
    // One line says why the file is no page, and the question is that of before.
    let (refused, question) = text.split_once('\n').unwrap();
    assert!(refused.starts_with("x\\u000A"), "{refused}");
    assert_eq!(question, clean, "{text}");
}

#[test]
fn a_request_that_no_yes_permits_is_left_out_and_the_others_are_asked() {
    let server = server();
    let home = one_remote(server.port);
    home.template(
        "post",
        "---\ndata:\n  p: {url: 'https://a.test/p', method: POST}\n---\n{{p.id}}\n",
    );
    let (code, text) = run(home.mds(&["allow", "notes"]));
    assert_eq!(code, Some(2), "{text}");
    let refused = "_templates/post.mds: The address https://a.test gets the method POST. Only GET \
                   and HEAD are permitted.\n";
    assert!(text.starts_with(refused), "{text}");
    assert!(
        text.contains("notes has 2 templates. 1 of them reads network addresses:\n"),
        "{text}"
    );
    assert!(!text.contains("  https://a.test\n"), "{text}");
}

/// A request with a secret is asked like each other one: the question names the secret
/// with its origin, also at a value that the secret opens. With no terminal nothing is
/// stored.
#[test]
fn the_question_names_each_secret_with_its_origin() {
    let home = Home::new();
    home.template("keyed", KEYED);
    let before = home.files();
    let (code, text) = run(home.mds(&["allow", "notes"]));
    assert_eq!(code, Some(2), "{text}");
    for line in [
        "    _templates/keyed.mds, entry `k`: the request sends the address and the headers \
         in the template, with your secret `KEY` for https://a.test.\n",
        "    _templates/keyed.mds, entry `u`: the request sends the address and the headers \
         in the template, with a value from the entry `k` of `_templates/keyed.mds` \
         (https://a.test), which your secret `KEY` opens.\n",
    ] {
        assert!(text.contains(line), "{text}");
    }
    assert!(text.contains(NOT_A_TERMINAL), "{text}");
    assert!(!text.contains("mds secret"), "{text}");
    assert_eq!(home.files(), before);
}

struct Unguarded;

impl Guard for Unguarded {
    fn run(&self, _page: &str, round: &mut dyn FnMut()) -> bool {
        round();
        false
    }
}

#[test]
fn a_secret_of_an_old_yes_says_how_to_remove_it() {
    let home = Home::new();
    home.template(
        "free",
        "---\ndata:\n  k: {url: 'https://127.0.0.1:1/k'}\n  b: {url: \
         'https://127.0.0.1:1/b?i={{k.id}}&q={{ask.q}}'}\nask:\n  q: text\n---\n{{b.id}}\n",
    );
    let live = home.live();
    let pages = scan(&home.notes(), &Default::default()).pages;
    let mut listed = list_pages(live.path(), &pages, &Unguarded);
    let records = listed.remove(0).sends.unwrap().records;
    let keyed = records.iter().find(|record| record.entry == "k").unwrap();
    let keyed = keyed.clone().with_secrets(vec!["KEY".to_owned()]);
    give(
        &live,
        PersonAtTerminal::stated_by_the_caller(),
        &[keyed],
        &[],
    )
    .unwrap();

    let (code, text) = run(home.mds(&["allow", "notes"]));
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains("Run `mds allow notes --remove`, then `mds allow notes`."),
        "{text}"
    );
    assert!(!text.contains(ALLOW), "{text}");
}

#[test]
fn remove_takes_the_yes_and_needs_no_terminal() {
    let server = server();
    let home = one_remote(server.port);
    let before = home.files();
    let (code, text) = run(home.mds(&["allow", "notes", "--remove"]));
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(text, "No address is allowed for notes.\n");
    assert_eq!(home.files(), before, "made state for an unknown folder");

    home.allow_all();
    assert_eq!(home.allowed().len(), 1);
    let (code, text) = run(home.mds(&["allow", "notes"]));
    assert_eq!(code, Some(0), "{text}");
    let listed = format!(
        "Nothing new to allow.\nAllowed addresses of notes:\n  http://127.0.0.1:{}\n",
        server.port
    );
    assert_eq!(text, listed);

    let (code, text) = run(home.mds(&["allow", "notes", "--remove"]));
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(text, "Removed the yes of notes.\n");
    assert!(home.allowed().is_empty());
}

#[cfg(unix)]
mod at_a_terminal {
    use super::*;
    use live_support::{outputs, stopped, until, On, Terminal};
    use mds::SecretValue;
    use mds_runtime::secrets::{https_origin, SecretStore};
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    /// The printed `mds allow` of a folder that needs one quoted word, typed as `name`.
    #[track_caller]
    fn allow_line_of(name: &str) -> (Home, String) {
        let home = Home::new();
        let template = home.temp.path().join(name).join("_templates");
        fs::create_dir_all(&template).unwrap();
        fs::write(template.join("node.mds"), remote(1)).unwrap();
        let mut terminal = Terminal::start(home.mds(&["start", name]), On::Both);
        terminal.answer("n\n");
        let text = terminal.run.wait("Ctrl-C stops it");
        let line = text
            .lines()
            .find_map(|line| line.split_once("needs your yes. Run `"))
            .and_then(|(_, rest)| rest.strip_suffix("`."))
            .unwrap_or_else(|| panic!("no command in {text}"))
            .to_owned();
        let (code, stop) = live_support::run(home.mds(&["stop", name]));
        assert_eq!(code, Some(0), "{stop}");
        terminal.run.finish();
        (home, line)
    }

    #[test]
    fn the_printed_allow_command_of_a_folder_with_a_space_is_quoted() {
        let (_, line) = allow_line_of("my notes");
        assert_eq!(line, "mds allow \"my notes\"");
    }

    /// A real shell reads the printed command from a script, and the program that it
    /// starts finds the exact folder.
    #[test]
    fn a_shell_gives_the_folder_of_the_printed_command_to_the_program() {
        let (home, line) = allow_line_of("my it's notes");
        let program = Path::new(env!("CARGO_BIN_EXE_mds"));
        let script = home.temp.path().join("command.sh");
        let path = program.parent().unwrap().display();
        fs::write(&script, format!("PATH=\"{path}:$PATH\"\n{line}\n")).unwrap();
        let mut shell = Command::new("/bin/sh");
        shell.arg(&script).current_dir(home.temp.path());
        for (name, value) in home.mds(&[]).get_envs() {
            if let Some(value) = value {
                shell.env(name, value);
            }
        }
        let (code, _, errors) = outputs(shell);
        // With no terminal, `allow` asks for one folder by its name and stores nothing.
        assert_eq!(code, Some(2), "{line}: {errors}");
        assert!(
            errors.starts_with("my it's notes has 1 template."),
            "{line}: {errors}"
        );
    }

    #[test]
    fn a_yes_stores_what_was_shown() {
        for typed in ["y\n", "YES\n", "Yes\n"] {
            let server = server();
            let home = one_remote(server.port);
            let mut terminal = Terminal::start(home.mds(&["allow", "notes"]), On::Both);
            terminal.answer(typed);
            let (code, text) = terminal.run.finish();
            assert_eq!(code, Some(0), "{typed:?}: {text}");
            assert!(text.contains("Allowed."), "{typed:?}: {text}");
            let origin = format!("http://127.0.0.1:{}", server.port);
            assert_eq!(home.allowed(), [origin], "{typed:?}");
        }
    }

    /// Two pages extend one base, and each reads its own file for a value of the shared
    /// entry: a yes for one page keeps the yes of the other. Control: a yes that is taken
    /// away while the question is open is not stored again for a page that the question
    /// does not show.
    #[test]
    fn a_yes_for_one_page_keeps_the_yes_of_a_page_with_the_same_base() {
        let home = Home::new();
        home.put(
            "_templates/_base.mds",
            "---\ndata:\n  u: 'https://a.test/{{d.id}}'\n---\n@block body:\n{{u.id}}\n@end\n",
        );
        let page = |name: &str| {
            home.put(&format!("{name}.json"), r#"{"id":"1"}"#);
            home.template(
                name,
                &format!("---\ndata:\n  d: ../{name}.json\n---\n@extends \"./_base.mds\"\n"),
            );
        };
        let asked = |name: &str| format!("_templates/{name}.mds, entry `u`");
        let allow = || {
            let mut terminal = Terminal::start(home.mds(&["allow", "notes"]), On::Both);
            terminal.answer("y\n");
            let (code, text) = terminal.run.finish();
            assert_eq!(code, Some(0), "{text}");
            text.replace('\r', "")
        };
        page("one");
        allow();
        page("two");
        let text = allow();
        assert!(text.contains(&asked("two")), "{text}");
        assert!(!text.contains(&asked("one")), "{text}");
        assert!(!text.contains("your yes:"), "{text}");
        // Each page has its yes: nothing is asked.
        let (code, text) = live_support::run(home.mds(&["allow", "notes"]));
        assert_eq!(code, Some(0), "{text}");
        assert!(!text.contains(ALLOW), "{text}");

        page("three");
        let mut terminal = Terminal::start(home.mds(&["allow", "notes"]), On::Both);
        terminal.run.wait("[y/N]");
        let (code, text) = live_support::run(home.mds(&["allow", "notes", "--remove"]));
        assert_eq!(code, Some(0), "{text}");
        terminal.answer("y\n");
        let (code, text) = terminal.run.finish();
        assert_eq!(code, Some(0), "{text}");
        let text = question_of(&home, "allow");
        assert!(text.contains(&asked("one")), "{text}");
        assert!(text.contains(&asked("two")), "{text}");
        assert!(!text.contains(&asked("three")), "{text}");
    }

    /// After the yes, a person sees the command for each secret that is not set for its
    /// origin. Control: with the secret set there is none.
    #[test]
    fn a_yes_names_the_command_for_each_missing_secret() {
        const RUN: &str = "A person must run `mds secret set KEY --for https://a.test` in a \
                           terminal.";
        let other = "The secret `KEY` is set for https://c.test, and the page sends it to \
                     https://a.test.";
        for (set_for, says) in [
            (None, Some("The secret `KEY` is not set.")),
            (Some("https://c.test"), Some(other)),
            (Some("https://a.test"), None),
        ] {
            let home = Home::new();
            home.template("keyed", KEYED);
            if let Some(set_for) = set_for {
                let to = https_origin(set_for).unwrap();
                let value = SecretValue::new("invented".to_owned()).unwrap();
                SecretStore::beside(&home.live())
                    .set_secret("KEY", &to, value, None)
                    .unwrap();
            }
            let mut terminal = Terminal::start(home.mds(&["allow", "notes"]), On::Both);
            terminal.answer("y\n");
            let (code, text) = terminal.run.finish();
            assert_eq!(code, Some(0), "{text}");
            let text = text.replace('\r', "");
            match says {
                Some(says) => {
                    let line = format!("Allowed.\n{says} {RUN}\n");
                    assert!(text.ends_with(&line), "{set_for:?}: {text}");
                }
                None => assert!(text.ends_with("Allowed.\n"), "{text}"),
            }
        }
    }

    /// `mds start` asks too, names the command after the yes, and its window says that the
    /// page waits for the secret.
    #[test]
    fn a_start_names_the_command_and_the_page_waits_for_the_secret() {
        let home = Home::new();
        home.template("keyed", KEYED);
        let mut terminal = Terminal::start(home.mds(&["start", "notes"]), On::Both);
        terminal.answer("y\n");
        let text = terminal.run.wait("Ctrl-C stops it").replace('\r', "");
        const WHY: &str = "The secret `KEY` is not set. A person must run `mds secret set \
                           KEY --for https://a.test` in a terminal.";
        assert!(text.contains(&format!("Allowed.\n{WHY}\n")), "{text}");
        let line =
            format!("notes/keyed.md: needs a secret. {WHY} A program must not do this for them.");
        assert!(text.contains(&line), "{text}");
        let (code, stop) = live_support::run(home.mds(&["stop", "notes"]));
        assert_eq!(code, Some(0), "{stop}");
        terminal.run.finish();
    }

    #[test]
    fn each_other_answer_is_no() {
        // An empty line, the end of the input, another word and a line with no end.
        for typed in ["n\n", "\n", "\u{4}", "yess\n", "y\u{4}\u{4}"] {
            let server = server();
            let home = one_remote(server.port);
            let mut terminal = Terminal::start(home.mds(&["allow", "notes"]), On::Both);
            terminal.answer(typed);
            let (code, text) = terminal.run.finish();
            assert_eq!(code, Some(1), "{typed:?}: {text}");
            assert!(text.contains("Nothing is stored."), "{typed:?}: {text}");
            assert!(home.allowed().is_empty(), "{typed:?}");
            assert_eq!(server.connections(), 0, "{typed:?}");
        }
    }

    #[test]
    fn one_stream_that_is_no_terminal_means_no_question() {
        for on in [On::ErrorOnly, On::InputOnly] {
            let server = server();
            let home = one_remote(server.port);
            let before = home.files();
            for command in ["allow", "start"] {
                let mut terminal = Terminal::start(home.mds(&[command, "notes"]), on);
                // The run can have ended already.
                if matches!(on, On::InputOnly) {
                    terminal.type_now("y\n");
                }
                let (code, text) = terminal.run.finish();
                assert_eq!(code, Some(2), "{command}: {text}");
                assert!(text.contains(NOT_A_TERMINAL), "{command}: {text}");
                assert!(!text.contains("[y/N]"), "{command}: {text}");
                assert_eq!(home.files(), before, "{command}");
            }
        }
    }

    #[test]
    fn a_yes_at_start_gives_the_page_its_value() {
        let server = server();
        let home = one_remote(server.port);
        let mut terminal = Terminal::start(home.mds(&["start", "notes"]), On::Both);
        terminal.answer("y\n");
        let text = terminal.run.wait("This window keeps it fresh.");
        assert!(text.contains("1 page is live: notes/node.md."), "{text}");
        assert!(
            home.page("node").contains("id seven"),
            "{}",
            home.page("node")
        );
        assert_eq!(home.allowed().len(), 1);
        terminal.run.signal(libc::SIGINT);
        let (code, text) = terminal.run.finish();
        assert_eq!(code, Some(0), "{text}");
        assert!(server.connections() >= 1);
    }

    /// A mark in each fixed text of [`fixed`], so a print of that text is found.
    const MARK: &str = "PLANTEDMARK";

    /// A template whose entry has the address path `path`, the query `query` and the
    /// header value `header`, each with [`MARK`], at the port `port`.
    fn fixed(port: u16, path: &str, query: &str, header: &str) -> String {
        format!(
            "---\ndata:\n  g: {{url: 'http://127.0.0.1:{port}/{path}-{MARK}?x={query}-{MARK}', \
             headers: {{x-a: '{header}-{MARK}'}}, cache: 1h}}\n---\nid {{{{g.id}}}}\n"
        )
    }

    /// No file of the home or of the live folder holds [`MARK`], but for the templates.
    #[track_caller]
    fn no_file_holds_the_mark(home: &Home) {
        let holds = |bytes: &[u8]| {
            bytes
                .windows(MARK.len())
                .any(|part| part == MARK.as_bytes())
        };
        let templates = home.notes().join("_templates");
        for (path, bytes) in home.files() {
            if path.starts_with(&templates) {
                assert!(path == templates || holds(&bytes), "control: {path:?}");
            } else {
                assert!(!holds(&bytes), "{path:?}");
            }
        }
    }

    #[track_caller]
    fn has_line(text: &str, line: &str) {
        assert!(text.lines().any(|found| found == line), "{line:?}:\n{text}");
    }

    #[test]
    fn the_question_says_what_changed_since_the_yes() {
        let (server, other) = (server(), server());
        let (port, moved) = (server.port, other.port);
        let home = Home::new();
        home.template("node", &fixed(port, "a", "b", "c"));
        let mut terminal = Terminal::start(home.mds(&["allow", "notes"]), On::Both);
        terminal.answer("y\n");
        let (code, text) = terminal.run.finish();
        assert_eq!(code, Some(0), "{text}");
        assert!(!text.contains("changed since"), "no yes before: {text}");
        assert!(!text.contains("was:"), "no yes before: {text}");

        let changed = |parts: &str| format!("      changed since your yes: {parts}");
        let origin = format!("      was: http://127.0.0.1:{port}, now: http://127.0.0.1:{moved}");
        let cases = [
            (fixed(port, "d", "b", "c"), changed("the address")),
            (fixed(port, "a", "d", "c"), changed("the query")),
            (fixed(port, "a", "b", "d"), changed("the headers")),
            (
                fixed(port, "d", "d", "d"),
                changed("the address, the query, the headers"),
            ),
            (fixed(moved, "d", "b", "c"), origin),
        ];
        for (template, line) in cases {
            home.template("node", &template);
            let mut terminal = Terminal::start(home.mds(&["allow", "notes"]), On::Both);
            terminal.answer("n\n");
            let (code, text) = terminal.run.finish();
            assert_eq!(code, Some(1), "{text}");
            has_line(&text, &line);
            assert!(!text.contains(MARK), "{text}");
            no_file_holds_the_mark(&home);
        }
        assert_eq!(server.connections() + other.connections(), 0);
    }

    /// The yes is for what the question showed, not for what the template says at the
    /// time of the answer.
    #[test]
    fn a_template_that_changes_while_the_question_is_open_gets_no_yes() {
        const CHANGED: &str = "      changed since your yes: the query";
        let server = server();
        let home = Home::new();
        let shown = fixed(server.port, "a", "b", "c");
        let other = fixed(server.port, "a", "d", "c");
        home.template("node", &shown);
        let mut allow = Terminal::start(home.mds(&["allow", "notes"]), On::Both);
        allow.run.wait("[y/N]");
        home.template("node", &other);
        allow.type_now("y\n");
        let (code, text) = allow.run.finish();
        assert_eq!(code, Some(0), "{text}");

        let mut allow = Terminal::start(home.mds(&["allow", "notes"]), On::Both);
        allow.answer("n\n");
        let (code, text) = allow.run.finish();
        assert_eq!(code, Some(1), "{text}");
        has_line(&text, CHANGED);
        assert_eq!(server.connections(), 0);

        // Control: the text that was shown has its yes.
        home.template("node", &shown);
        let (code, text) = live_support::run(home.mds(&["allow", "notes"]));
        assert_eq!(code, Some(0), "{text}");
        assert!(text.starts_with("Nothing new to allow.\n"), "{text}");
    }

    /// The same at the question of `mds start`: the page of the new text waits.
    #[test]
    fn a_template_that_changes_at_the_question_of_start_waits_for_a_yes() {
        let server = server();
        let home = Home::new();
        home.template("node", &fixed(server.port, "a", "b", "c"));
        let mut start = Terminal::start(home.mds(&["start", "notes"]), On::Both);
        start.run.wait("[y/N]");
        home.template("node", &fixed(server.port, "a", "d", "c"));
        start.type_now("y\n");
        start
            .run
            .wait("notes/node.md: needs your yes. Run `mds allow notes`.");
        let page = home.page("node");
        assert!(page.contains("This page waits for a yes"), "{page}");
        assert!(!page.contains("id seven"), "{page}");
        stopped(&home, start.run);
        assert_eq!(server.connections(), 0);
    }

    #[test]
    fn a_changed_template_waits_with_its_last_text_and_prints_no_fixed_text() {
        let server = server();
        let port = server.port;
        let home = Home::new();
        home.template("node", &fixed(port, "a", "b", "c"));
        let mut terminal = Terminal::start(home.mds(&["start", "notes"]), On::Both);
        terminal.answer("y\n");
        terminal.run.wait("This window keeps it fresh.");
        assert!(home.page("node").contains("id seven"));
        stopped(&home, terminal.run);
        let asked = server.connections();

        home.template("node", &fixed(port, "a", "d", "c"));
        let mut terminal = Terminal::start(home.mds(&["start", "notes"]), On::Both);
        terminal.answer("n\n");
        let text = terminal.run.wait("Ctrl-C stops it");
        has_line(&text, "      changed since your yes: the query");
        let page = home.page("node");
        assert!(page.contains("This page waits for a yes"), "{page}");
        assert!(page.contains("OLD: The value below is from "), "{page}");
        assert!(page.contains("\nid seven\n"), "{page}");
        let (code, out, errors) = outputs(home.mds(&["read", "notes/node.md"]));
        assert_eq!((code, out.as_str()), (Some(7), ""), "{errors}");
        let (code, status) = live_support::run(home.mds(&["status", "notes"]));
        assert_eq!(code, Some(0), "{status}");
        for said in [&text, &errors, &status] {
            assert!(!said.contains(MARK), "{said}");
        }
        no_file_holds_the_mark(&home);
        stopped(&home, terminal.run);
        assert_eq!(server.connections(), asked);
        no_file_holds_the_mark(&home);
    }

    #[test]
    fn after_a_no_at_start_the_other_pages_are_live_and_a_later_yes_counts() {
        let server = server();
        let home = one_remote(server.port);
        home.template("plain", "A\n");
        let mut terminal = Terminal::start(home.mds(&["start", "notes"]), On::Both);
        terminal.answer("n\n");
        let text = terminal.run.wait("This window keeps it fresh.");
        assert!(text.contains("1 page is live: notes/plain.md."), "{text}");
        assert!(
            text.contains("notes/node.md: needs your yes. Run `mds allow notes`."),
            "{text}"
        );
        assert!(home.page("plain").contains('A'));
        assert!(!home.page("node").contains("id seven"));
        assert!(home.allowed().is_empty());
        assert_eq!(server.connections(), 0);

        let mut allow = Terminal::start(home.mds(&["allow", "notes"]), On::Both);
        allow.answer("y\n");
        let (code, text) = allow.run.finish();
        assert_eq!(code, Some(0), "{text}");
        terminal.run.wait("notes/node.md: good again.");
        until("the page has no value", || {
            home.page("node").contains("id seven")
        });
        let (code, _) = live_support::run(home.mds(&["stop", "notes"]));
        assert_eq!(code, Some(0));
        let (code, text) = terminal.run.finish();
        assert_eq!(code, Some(0), "{text}");
    }

    /// A run with a list does not read the stored yes. `mds allow` says so after each
    /// change that it reports, also with `--quiet`. Control: a run with no list reads
    /// the yes, so there is no such line.
    #[test]
    fn during_a_run_with_a_list_allow_says_that_the_yes_counts_later() {
        const COUNTS_LATER: &str = "The program that runs now uses the addresses of its \
                                    `--allow-net` and not this yes. The yes counts from the \
                                    next start without `--allow-net`.\n";
        const REMOVED_LATER: &str = "The program that runs now uses the addresses of its \
                                     `--allow-net` and not the stored yes. The removal counts \
                                     from the next start without `--allow-net`.\n";
        const STORED: &str = "Addresses of the stored yes";
        for listed in [true, false] {
            let server = server();
            let home = one_remote(server.port);
            let origin = format!("http://127.0.0.1:{}", server.port);
            let start = if listed {
                let start = home.mds(&["start", "notes", "--allow-net", "http://127.0.0.1:1"]);
                let start = Terminal::start(start, On::Both);
                start.run.wait("Ctrl-C stops it");
                start
            } else {
                let mut start = Terminal::start(home.mds(&["start", "notes"]), On::Both);
                start.answer("n\n");
                start.run.wait("Ctrl-C stops it");
                start
            };
            let later = if listed { COUNTS_LATER } else { "" };
            let removed = if listed { REMOVED_LATER } else { "" };
            let allowed =
                format!("Nothing new to allow.\nAllowed addresses of notes:\n  {origin}\n{later}");

            let mut allow = Terminal::start(home.mds(&["allow", "notes"]), On::Both);
            allow.answer("y\n");
            let (code, text) = allow.run.finish();
            let text = text.replace("\r\n", "\n");
            assert_eq!(code, Some(0), "{text}");
            assert!(text.ends_with(&format!("Allowed.\n{later}")), "{text}");

            let (code, text) = live_support::run(home.mds(&["allow", "notes"]));
            assert_eq!((code, text), (Some(0), allowed));
            let (code, text) = live_support::run(home.mds(&["allow", "notes", "--quiet"]));
            assert_eq!((code, text.as_str()), (Some(0), later));
            let (code, status, errors) = outputs(home.mds(&["status", "notes"]));
            assert_eq!(code, Some(0), "{status}{errors}");
            let stored = if listed {
                format!("{STORED} (this run uses its --allow-net and not the stored yes):\n")
            } else {
                format!("{STORED}:\n")
            };
            assert!(
                status.ends_with(&format!("{stored}  {origin}\n")),
                "{status}"
            );

            let (code, text) = live_support::run(home.mds(&["allow", "notes", "--remove"]));
            let said = format!("Removed the yes of notes.\n{removed}");
            assert_eq!((code, text), (Some(0), said));
            // With no yes to remove, nothing changed, and `--quiet` stays silent.
            let (code, text) = live_support::run(home.mds(&["allow", "notes", "-q", "--remove"]));
            assert_eq!((code, text.as_str()), (Some(0), ""));
            stopped(&home, start.run);
        }
    }
}

/// Write `text` as the template `pass` and list what its requests send.
fn listed_pass(home: &Home, text: &str) -> (LiveFolder, Vec<EntrySends>) {
    home.template("pass", text);
    let live = home.live();
    let pages = scan(&home.notes(), &Default::default()).pages;
    let mut listed = list_pages(live.path(), &pages, &Unguarded);
    (live, listed.remove(0).sends.unwrap().records)
}

/// The choices of a question come from another place after the yes: the question shows
/// the request that sends the answer, and says what changed.
#[test]
fn another_source_of_the_choices_is_shown_again() {
    let home = Home::new();
    let pages = |from: &str| {
        format!(
            "---\ndata:\n  u: {{url: 'https://a.test/u'}}\n  e: {{url: \
             'https://b.test/{{{{ask.q}}}}'}}\nask:\n  q: {{from: {from}}}\n---\n{{{{e.id}}}}\n"
        )
    };
    let (live, records) = listed_pass(&home, &pages("u.names"));
    give(
        &live,
        PersonAtTerminal::stated_by_the_caller(),
        &records,
        &[],
    )
    .unwrap();
    home.template("pass", &pages("u.others"));

    let (code, text) = run(home.mds(&["allow", "notes"]));
    assert_eq!(code, Some(2), "{text}");
    assert!(
        text.contains("\n      changed since your yes: which source a value comes from\n"),
        "{text}"
    );
    assert!(!text.contains("entry `u`:"), "{text}");
}

/// Give a yes for all that the templates of the folder send now.
fn yes_for_all(home: &Home) {
    let live = home.live();
    let pages = scan(&home.notes(), &Default::default()).pages;
    let records: Vec<EntrySends> = list_pages(live.path(), &pages, &Unguarded)
        .into_iter()
        .flat_map(|page| page.sends.unwrap().records)
        .collect();
    give(
        &live,
        PersonAtTerminal::stated_by_the_caller(),
        &records,
        &[],
    )
    .unwrap();
}

/// The text of the question of `command`, which nothing can answer here.
#[track_caller]
fn question_of(home: &Home, command: &str) -> String {
    let (code, text) = run(home.mds(&[command, "notes"]));
    assert_eq!(code, Some(2), "{command}: {text}");
    text
}

/// The start of each line about a value that goes on.
const ALSO: &str = "A value that comes from its answer can also go to";

/// A request changes its path, and another one that was allowed sends a
/// value of its answer: the question names the address that gets the new answer.
#[test]
fn the_question_names_each_allowed_address_that_gets_the_new_answer() {
    let home = Home::new();
    let pages = |path: &str| {
        format!(
            "---\ndata:\n  u: {{url: 'https://a.test/{path}'}}\n  e: {{url: 'https://c.test/{{{{u.id}}}}'}}\n---\n{{{{e.id}}}}\n"
        )
    };
    home.template("pass", &pages("me"));
    yes_for_all(&home);
    home.template("pass", &pages("other"));

    for command in ["allow", "start"] {
        let text = question_of(&home, command);
        assert!(
            text.contains(
                "\n      changed since your yes: the address\n      A value that comes from its \
                 answer can also go to https://c.test (entry `e`), which you allowed before.\n"
            ),
            "{command}: {text}"
        );
        assert!(!text.contains("entry `e`:"), "{command}: {text}");
        assert_eq!(text.matches(ALSO).count(), 1, "{command}: {text}");
    }
}

/// An address that gets the value through another entry is named too. A request that the
/// question asks itself has no such line.
#[test]
fn the_question_names_an_address_that_gets_the_value_through_another_entry() {
    let home = Home::new();
    let pages = |path: &str, last: &str| {
        format!(
            "---\ndata:\n  u: {{url: 'https://a.test/{path}'}}\n  v: {{url: \
             'https://b.test/{{{{u.id}}}}'}}\n  e: {{url: 'https://c.test/{last}{{{{v.id}}}}'}}\n\
             ---\n{{{{e.id}}}}\n"
        )
    };
    home.template("pass", &pages("me", ""));
    yes_for_all(&home);
    home.template("pass", &pages("other", ""));
    let text = question_of(&home, "allow");
    let line = |to: &str, entry: &str| {
        format!("      {ALSO} https://{to} (entry `{entry}`), which you allowed before.\n")
    };
    let both = format!("{}{}", line("b.test", "v"), line("c.test", "e"));
    assert!(text.contains(&both), "{text}");
    assert_eq!(text.matches(ALSO).count(), 2, "{text}");

    home.template("pass", &pages("other", "new/"));
    let text = question_of(&home, "allow");
    assert!(text.contains("entry `e`:"), "{text}");
    assert!(text.contains(&line("b.test", "v")), "{text}");
    assert_eq!(text.matches(ALSO).count(), 1, "{text}");
}

/// The request that takes the value is on other pages, in another file than the one that
/// changed: the line names that file, one time. The yes of a request of a page that is
/// left out stays, so the line names it too.
#[test]
fn the_question_names_a_request_of_another_page_that_takes_the_value() {
    let home = Home::new();
    let base = |path: &str| {
        format!(
            "---\ndata:\n  u: {{url: 'https://a.test/{path}'}}\n---\n@block body:\n{{{{u.id}}}}\n\
             @end\n"
        )
    };
    let child = |more: &str| {
        format!(
            "---\ndata:\n  e: {{url: 'https://c.test/{{{{u.id}}}}'}}\n{more}---\n@extends \
             \"./_base.mds\"\n"
        )
    };
    home.put("_templates/_base.mds", &base("me"));
    home.template("one", "@extends \"./_base.mds\"\n");
    home.template("two", &child(""));
    home.put("_templates/three.mds", &child(""));
    yes_for_all(&home);
    home.put("_templates/_base.mds", &base("other"));

    let text = question_of(&home, "allow");
    let line = |file: &str| {
        format!(
            "      {ALSO} https://c.test (entry `e` from `_templates/{file}`), which you \
             allowed before.\n"
        )
    };
    assert!(text.contains(&line("two.mds")), "{text}");
    assert!(text.contains(&line("three.mds")), "{text}");
    assert!(!text.contains("entry `e`:"), "{text}");

    // A page with a request that can get no yes is left out.
    let post = "  p: {url: 'https://a.test/p', method: POST}\n";
    home.template("two", &child(post));
    home.put("_templates/three.mds", &child(post));
    let text = question_of(&home, "allow");
    assert!(text.contains("entry `u`"), "{text}");
    assert!(text.contains(&line("two.mds")), "{text}");
    assert!(text.contains(&line("three.mds")), "{text}");
    assert_eq!(text.matches(ALSO).count(), 2, "{text}");
}

/// A page with the entry `u` for the path `path` and the data entries `more`.
fn with_u(path: &str, more: &str) -> String {
    format!("---\ndata:\n  u: {{url: 'https://a.test/{path}'}}\n{more}---\n{{{{u.id}}}}\n")
}

/// The entry `e`, whose address takes a value of the entry `from`.
fn e_takes(from: &str) -> String {
    format!("  e: {{url: 'https://c.test/{{{{{from}.id}}}}'}}\n")
}

/// The line about the entry `e` of the same file.
fn e_line() -> String {
    format!("      {ALSO} https://c.test (entry `e`), which you allowed before.\n")
}

/// The records of the templates of the folder, those of the entry `e`.
fn records_of_e(home: &Home) -> Vec<EntrySends> {
    let live = home.live();
    let pages = scan(&home.notes(), &Default::default()).pages;
    list_pages(live.path(), &pages, &Unguarded)
        .into_iter()
        .flat_map(|page| page.sends.unwrap().records)
        .filter(|record| record.entry == "e")
        .collect()
}

/// A first question has no line about a request that was allowed before. An entry that is
/// out of the folder keeps its yes, so the line names it.
#[test]
fn the_question_names_an_allowed_request_that_is_out_of_the_folder() {
    let home = Home::new();
    home.template("pass", &with_u("me", &e_takes("u")));
    let text = question_of(&home, "allow");
    assert!(text.contains("entry `e`:"), "{text}");
    assert!(!text.contains(ALSO), "{text}");

    yes_for_all(&home);
    home.template("pass", &with_u("other", ""));
    let text = question_of(&home, "allow");
    assert!(text.contains(&e_line()), "{text}");
    assert_eq!(text.matches(ALSO).count(), 1, "{text}");
}

/// A page that has an error gives no list, and the yes of its request stays.
#[test]
fn the_question_names_an_allowed_request_of_a_page_with_an_error() {
    let home = Home::new();
    let child = format!(
        "---\ndata:\n{}---\n@extends \"./_base.mds\"\n",
        e_takes("u")
    );
    let base = |path: &str| {
        format!(
            "---\ndata:\n  u: {{url: 'https://a.test/{path}'}}\n---\n@block body:\n{{{{u.id}}}}\n\
             @end\n"
        )
    };
    home.put("_templates/_base.mds", &base("me"));
    home.template("one", "@extends \"./_base.mds\"\n");
    home.template("two", &child);
    yes_for_all(&home);
    home.put("_templates/_base.mds", &base("other"));
    home.template("two", "{{nope}}\n");

    let text = question_of(&home, "allow");
    assert!(text.contains("_templates/two.mds: has an error."), "{text}");
    let line = format!(
        "      {ALSO} https://c.test (entry `e` from `_templates/two.mds`), which you allowed \
         before.\n"
    );
    assert!(text.contains(&line), "{text}");
    assert_eq!(text.matches(ALSO).count(), 1, "{text}");
}

/// The lines name each request that a new yes keeps, and no other one. A request that
/// is asked again with other text loses its old yes. One that is not asked keeps it, also
/// when it takes no value of the changed one now.
#[test]
fn the_question_names_what_the_new_yes_keeps() {
    let home = Home::new();
    let pages = |path: &str, v: &str, e: &str| {
        with_u(path, &format!("  v: {{url: 'https://b.test/{v}'}}\n{e}"))
    };
    let through = "{{u.id}}";
    home.template("pass", &pages("me", through, &e_takes("v")));
    yes_for_all(&home);

    // `v` takes no value of `u` now. `e` did not change, and its yes names `u`.
    home.template("pass", &pages("other", "v", &e_takes("v")));
    let text = question_of(&home, "allow");
    assert!(!text.contains("entry `e`:"), "{text}");
    assert!(text.contains(&e_line()), "{text}");

    // `e` changed: the question asks it, and the new yes takes the place of the old one.
    let fixed = "  e: {url: 'https://c.test/e'}\n";
    home.template("pass", &pages("other", through, fixed));
    let text = question_of(&home, "allow");
    assert!(text.contains("entry `e`:"), "{text}");
    assert!(!text.contains("(entry `e`), which"), "{text}");
}

/// Two stored requests of one entry give one line.
#[test]
fn two_stored_requests_of_one_entry_give_one_line() {
    let home = Home::new();
    let page = |e: &str| {
        with_u(
            "me",
            &format!("  e: {{url: 'https://c.test/{e}{{{{u.id}}}}'}}\n"),
        )
    };
    let mut records = Vec::new();
    for path in ["one/", "two/"] {
        home.template("pass", &page(path));
        records.extend(records_of_e(&home));
    }
    home.template("pass", &page("one/"));
    yes_for_all(&home);
    give(
        &home.live(),
        PersonAtTerminal::stated_by_the_caller(),
        &records,
        &[],
    )
    .unwrap();
    home.template("pass", &with_u("other", ""));

    let text = question_of(&home, "allow");
    assert_eq!(text.matches(&e_line()).count(), 1, "{text}");
    assert_eq!(text.matches(ALSO).count(), 1, "{text}");
}

/// One edit gives a secret to a source and a query to the request that takes its value:
/// the question names each change.
#[test]
fn the_question_names_each_change_since_the_yes() {
    let home = Home::new();
    let pages = |header: &str, query: &str| {
        format!(
            "---\ndata:\n  k: {{url: 'https://a.test/k'{header}}}\n  u: {{url: \
             'https://b.test/{{{{k.id}}}}{query}'}}\n---\n{{{{u.id}}}}\n"
        )
    };
    home.template("pass", &pages("", ""));
    yes_for_all(&home);
    home.template(
        "pass",
        &pages(", headers: {x-key: {secret: KEY, prefix: ''}}", "?x=1"),
    );
    let text = question_of(&home, "allow");
    assert!(
        text.contains(
            "which your secret `KEY` opens.\n      changed since your yes: the query\n      \
             since your yes: a secret opens a value of it now\n"
        ),
        "{text}"
    );
}

/// A request that takes no value of the one that changed has no line.
#[test]
fn a_request_that_takes_no_value_of_the_answer_is_not_named() {
    let home = Home::new();
    let pages = |path: &str| {
        format!(
            "---\ndata:\n  u: {{url: 'https://a.test/{path}'}}\n  w: {{url: 'https://b.test/w'}}\n  \
             e: {{url: 'https://c.test/{{{{w.id}}}}'}}\n---\n{{{{u.id}}}} {{{{e.id}}}}\n"
        )
    };
    home.template("pass", &pages("me"));
    yes_for_all(&home);
    home.template("pass", &pages("other"));
    let text = question_of(&home, "allow");
    assert!(text.contains("entry `u`:"), "{text}");
    assert!(!text.contains(ALSO), "{text}");
}

/// A yes for a request that passes a value on, then a secret opens that value: the
/// question shows the request again and says why, also after the yes to the secret.
#[test]
fn a_request_that_a_new_secret_opens_a_value_of_is_shown_again() {
    let home = Home::new();
    let pages = |header: &str| {
        format!(
            "---\ndata:\n  k: {{url: 'https://a.test/k'{header}}}\n  u: {{url: \
             'https://b.test/{{{{k.id}}}}'}}\n---\n{{{{u.id}}}}\n"
        )
    };
    let records = |header: &str| {
        home.template("pass", &pages(header));
        let live = home.live();
        let pages = scan(&home.notes(), &Default::default()).pages;
        let mut listed = list_pages(live.path(), &pages, &Unguarded);
        (live, listed.remove(0).sends.unwrap().records)
    };
    let person = || PersonAtTerminal::stated_by_the_caller();
    let (live, plain) = records("");
    give(&live, person(), &plain, &[]).unwrap();

    let (live, keyed) = records(", headers: {x-key: {secret: KEY, prefix: ''}}");
    let sender: Vec<_> = keyed.into_iter().filter(|one| one.entry == "k").collect();
    give(&live, person(), &sender, &[]).unwrap();

    let (code, text) = run(home.mds(&["allow", "notes"]));
    assert_eq!(code, Some(2), "{text}");
    assert!(
        text.contains(
            "    _templates/pass.mds, entry `u`: the request sends the address and the headers \
             in the template, with a value from the entry `k` of `_templates/pass.mds` \
             (https://a.test), which your secret `KEY` opens.\n      since your yes: a secret \
             opens a value of it now\n"
        ),
        "{text}"
    );
    assert!(!text.contains("entry `k`:"), "{text}");
}

/// A second source of a request gets the secret that already opens its first one: the
/// question shows the request again, and which secret opens each source.
#[test]
fn a_second_source_with_the_same_secret_is_shown_again() {
    let home = Home::new();
    let pages = |header: &str| {
        format!(
            "---\ndata:\n  k: {{url: 'https://a.test/k', headers: {{x-key: {{secret: KEY, \
             prefix: ''}}}}}}\n  v: {{url: 'https://a.test/v'{header}}}\n  u: {{url: \
             'https://b.test/{{{{k.id}}}}/{{{{v.id}}}}'}}\n---\n{{{{u.id}}}}\n"
        )
    };
    let records = |header: &str| {
        home.template("pass", &pages(header));
        let live = home.live();
        let pages = scan(&home.notes(), &Default::default()).pages;
        let mut listed = list_pages(live.path(), &pages, &Unguarded);
        (live, listed.remove(0).sends.unwrap().records)
    };
    let person = || PersonAtTerminal::stated_by_the_caller();
    let (live, plain) = records("");
    give(&live, person(), &plain, &[]).unwrap();

    let (live, keyed) = records(", headers: {x-key: {secret: KEY, prefix: ''}}");
    let source: Vec<_> = keyed.into_iter().filter(|one| one.entry == "v").collect();
    give(&live, person(), &source, &[]).unwrap();

    let (code, text) = run(home.mds(&["allow", "notes"]));
    assert_eq!(code, Some(2), "{text}");
    let from = |entry: &str| {
        format!(
            "a value from the entry `{entry}` of `_templates/pass.mds` (https://a.test), which \
             your secret `KEY` opens"
        )
    };
    assert!(
        text.contains(&format!(
            "entry `u`: the request sends the address and the headers in the template, with \
             {}, {}.\n      since your yes: a secret opens a value of it now\n",
            from("k"),
            from("v")
        )),
        "{text}"
    );
}
