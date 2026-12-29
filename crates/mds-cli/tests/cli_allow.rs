//! `mds allow`, and the question that it shares with `mds start`: who can answer it, what
//! it says, and what a yes stores.

mod common;
mod live_support;
#[allow(dead_code)]
mod net_listener;

use live_support::{remote, run, server, Home};
use mds_runtime::folder::{list_pages, scan};
use mds_runtime::publisher::Guard;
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

#[test]
fn a_record_with_a_secret_is_not_asked() {
    let home = Home::new();
    home.template(
        "keyed",
        "---\ndata:\n  k:\n    url: 'https://127.0.0.1:1/k'\n    \
         headers: {authorization: {secret: KEY, prefix: ''}}\n---\n{{k.id}}\n",
    );
    let before = home.files();
    let (code, text) = run(home.mds(&["allow", "notes"]));
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains(
            "_templates/keyed.mds: This version can not give a secret to a live page (secret \
             `KEY`). The page waits.\n"
        ),
        "{text}"
    );
    assert!(text.contains("Nothing new to allow."), "{text}");
    assert!(!text.contains(ALLOW), "{text}");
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
    give(&live, PersonAtTerminal::stated_by_the_caller(), &[keyed]).unwrap();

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
    use live_support::{until, On, Terminal};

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
}
