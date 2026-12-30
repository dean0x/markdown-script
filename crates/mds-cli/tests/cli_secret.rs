//! `mds secret`: a value comes from the terminal with no echo or from standard input, is
//! never an argument, and no output of a command holds it. Every run has its own home
//! folder. The values here are invented.

mod common;
mod live_support;
#[allow(dead_code)]
mod net_listener;

use std::io::Write as _;
use std::path::PathBuf;
use std::process::Stdio;

use live_support::{outputs, Home};

const VALUE: &str = "invented-value-not-real-4711";
const API: &str = "https://api.example";
const HISTORY: &str = "it can stay in the history of your shell";

/// The exit code and both outputs of `mds` with `args` and `input` on standard input.
fn piped(home: &Home, args: &[&str], input: &[u8]) -> (Option<i32>, String, String) {
    let mut command = home.mds(args);
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    // A run that refuses its arguments does not read its input.
    let _ = stdin.write_all(input);
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).expect("text");
    (
        output.status.code(),
        text(output.stdout),
        text(output.stderr),
    )
}

fn set(home: &Home, name: &str, value: &str) {
    let args = ["secret", "set", name, "--for", API];
    let (code, out, errors) = piped(home, &args, format!("{value}\n").as_bytes());
    assert!(code == Some(0), "the secret is not set: {code:?}");
    assert!(out.is_empty() && !errors.contains(value));
}

/// The file of the secrets, when a run made it.
fn secrets_file(home: &Home) -> Option<PathBuf> {
    home.files()
        .into_keys()
        .find(|path| path.ends_with("secrets.json"))
        .map(|path| home.temp.path().join(path))
}

/// Whether the file of the secrets holds `value` as one whole value.
fn stored(home: &Home, value: &str) -> bool {
    secrets_file(home).is_some_and(|file| {
        let text = std::fs::read_to_string(file).unwrap();
        text.contains(&format!("\"{value}\""))
    })
}

#[test]
fn set_reads_the_value_from_standard_input_and_shows_nothing() {
    for end in ["", "\n", "\r\n"] {
        let home = Home::new();
        let args = ["secret", "set", "KEY", "--for", API];
        let (code, out, errors) = piped(&home, &args, format!("{VALUE}{end}").as_bytes());
        assert_eq!(code, Some(0), "{end:?}");
        assert!(out.is_empty());
        assert_eq!(errors, "Set the secret `KEY` for https://api.example.\n");
        assert!(stored(&home, VALUE), "not the whole value: {end:?}");
    }
    let home = Home::new();
    let args = ["secret", "set", "KEY", "--for", API, "--quiet"];
    let (code, out, errors) = piped(&home, &args, VALUE.as_bytes());
    assert_eq!(code, Some(0));
    assert!(out.is_empty() && errors.is_empty());
}

#[test]
fn a_value_that_can_not_be_a_secret_is_refused() {
    let long = "x".repeat(20_000);
    for (input, says) in [
        (&b""[..], "one or more visible ASCII characters"),
        (b"\n", "one or more visible ASCII characters"),
        (b"two words", "one or more visible ASCII characters"),
        (b"first\nsecond\n", "one or more visible ASCII characters"),
        (b"\xff\xfe", "one or more visible ASCII characters"),
        (long.as_bytes(), "at most"),
    ] {
        let home = Home::new();
        let (code, out, errors) = piped(&home, &["secret", "set", "KEY", "--for", API], input);
        assert_eq!(code, Some(1), "{says}");
        assert!(out.is_empty() && errors.contains(says), "{errors}");
        assert!(errors.len() < 300, "the input is repeated");
        assert_eq!(secrets_file(&home), None);
    }
}

#[test]
fn a_value_is_never_an_argument() {
    let joined = format!("KEY={VALUE}");
    let option = format!("--value={VALUE}");
    let v = VALUE;
    let forms: [&[&str]; 14] = [
        &["secret", "set", "KEY", v, "--for", API],
        &["secret", "set", "KEY", v],
        &["secret", "set", v],
        &["secret", "set", &joined, "--for", API],
        &["secret", "set", "KEY", "--for", API, "--value", v],
        &["secret", "set", "KEY", "--for", API, &option],
        &["secret", "set", "KEY", "--for", API, "--for", v],
        &["secret", v],
        &["secret", "KEY", v],
        &["--quiet", "secret", "add", "KEY", v],
        &["help", "secret", v],
        &["secret", "list", v],
        &["secret", "remove", "KEY", v],
        &["secret", "remove", &joined],
    ];
    for (at, args) in forms.into_iter().enumerate() {
        let home = Home::new();
        let (code, out, errors) = piped(&home, args, b"");
        assert_eq!(code, Some(2), "form {at}");
        assert!(out.is_empty(), "form {at}");
        assert!(!errors.contains(VALUE), "form {at} repeats the value");
        assert!(errors.contains(HISTORY), "form {at}: {errors}");
        assert_eq!(secrets_file(&home), None, "form {at}");
    }
    // Control: another command repeats the word that it does not take.
    let home = Home::new();
    let (code, _, errors) = piped(&home, &["build", "--nonsense-word"], b"");
    assert_eq!(code, Some(2));
    assert!(errors.contains("--nonsense-word"), "{errors}");
}

#[test]
fn the_help_of_the_command_is_shown() {
    let home = Home::new();
    for args in [
        &["secret", "--help"][..],
        &["help", "secret"],
        &["secret", "set", "--help"],
    ] {
        let (code, out, _) = piped(&home, args, b"");
        assert_eq!(code, Some(0), "{args:?}");
        assert!(out.contains("Usage:"), "{out}");
    }
    let (code, _, errors) = piped(&home, &["secret"], b"");
    assert_eq!(code, Some(2));
    assert!(errors.contains("remove"), "{errors}");
}

#[test]
fn a_secret_goes_to_an_https_origin_only() {
    for origin in [
        "http://api.example",
        "api.example",
        "https://api.example/v1",
        "https://api.example?key=1",
        "https://user:word@api.example",
        VALUE,
    ] {
        let home = Home::new();
        let args = ["secret", "set", "KEY", "--for", origin];
        let (code, out, errors) = piped(&home, &args, VALUE.as_bytes());
        assert_eq!(code, Some(2), "{origin}");
        assert!(out.is_empty());
        assert!(errors.contains("https origin only"), "{errors}");
        assert!(
            !errors.contains(origin) || origin == "api.example",
            "{origin}"
        );
        assert!(!errors.contains(VALUE) && errors.contains(HISTORY));
        assert_eq!(secrets_file(&home), None);
    }
}

#[test]
fn the_list_shows_names_and_origins_and_remove_takes_one_away() {
    let home = Home::new();
    let none = "No secret is set. `mds secret set NAME --for https://api.example` sets one.\n";
    let (code, out, errors) = outputs(home.mds(&["secret", "list"]));
    assert_eq!((code, out.as_str(), errors.as_str()), (Some(0), none, ""));
    let (code, _, errors) = outputs(home.mds(&["secret", "remove", "KEY"]));
    assert_eq!(code, Some(1));
    assert_eq!(errors, "error: no secret has this name\n");

    set(&home, "OTHER", VALUE);
    set(&home, "KEY", VALUE);
    let (code, out, errors) = outputs(home.mds(&["secret", "list"]));
    assert_eq!((code, errors.as_str()), (Some(0), ""));
    assert!(!out.contains(VALUE), "the list shows a value");
    assert_eq!(out, format!("KEY  {API}\nOTHER  {API}\n"));

    let (code, out, errors) = outputs(home.mds(&["secret", "remove", "KEY"]));
    assert_eq!((code, out.as_str()), (Some(0), ""));
    assert_eq!(errors, "Removed the secret `KEY`.\n");
    let (_, out, _) = outputs(home.mds(&["secret", "list"]));
    assert_eq!(out, format!("OTHER  {API}\n"));
    let (code, _, errors) = outputs(home.mds(&["secret", "remove", "KEY"]));
    assert_eq!(code, Some(1));
    assert_eq!(errors, "error: no secret has this name\n");
}

#[test]
fn a_name_that_is_there_is_not_replaced_without_a_terminal() {
    let home = Home::new();
    set(&home, "KEY", VALUE);
    let before = home.files();
    let args = ["secret", "set", "KEY", "--for", "https://other.example"];
    let (code, out, errors) = piped(&home, &args, b"another-invented-value\n");
    assert_eq!(code, Some(1));
    assert!(out.is_empty());
    assert!(errors.contains(API), "{errors}");
    assert!(errors.contains("`mds secret remove KEY`"), "{errors}");
    assert!(!errors.contains("another-invented-value"));
    assert!(home.files() == before, "a file changed");
}

#[cfg(unix)]
mod at_a_terminal {
    use std::fs::{self, File};
    use std::os::unix::fs::PermissionsExt as _;
    use std::os::unix::process::CommandExt as _;

    use rustix::termios::{tcgetattr, LocalModes};

    use super::*;
    use crate::live_support::{run, started, stopped, On, Terminal, KEYED};

    const PROMPT: &str = "Nothing is shown: ";

    fn echoes(terminal: &File) -> bool {
        let now = tcgetattr(terminal).unwrap().local_modes;
        now.contains(LocalModes::ECHO | LocalModes::ICANON)
    }

    /// `mds secret set KEY` at a pseudo terminal, and the program side of the terminal.
    fn setting(home: &Home, on: On) -> (Terminal, File) {
        let command = home.mds(&["secret", "set", "KEY", "--for", API]);
        Terminal::start_holding(command, on)
    }

    /// The exit code and the text of the run, after its echo is seen to be on.
    fn ended(terminal: Terminal, held: File) -> (Option<i32>, String) {
        crate::live_support::until("the echo stays off", || echoes(&held));
        drop(held);
        terminal.run.finish()
    }

    #[test]
    fn the_terminal_shows_nothing_of_the_value() {
        for on in [On::Both, On::InputOnly] {
            let home = Home::new();
            let (mut terminal, held) = setting(&home, on);
            assert!(echoes(&held) || terminal.run.text().contains(PROMPT));
            let asked = terminal.run.wait(PROMPT);
            assert!(asked.contains("`KEY` for https://api.example"), "{asked}");
            assert!(!echoes(&held), "the echo is on at the prompt");
            terminal.type_now(&format!("{VALUE}\n"));
            terminal.run.wait("Set the secret");
            let (code, text) = ended(terminal, held);
            assert_eq!(code, Some(0));
            assert!(!text.contains(VALUE), "the terminal shows the value");
            assert!(!text.contains('*'), "the terminal shows a length");
            assert!(stored(&home, VALUE), "the value is not stored");
        }
    }

    #[test]
    fn a_long_value_is_read_whole() {
        let home = Home::new();
        let long = "k".repeat(6_000);
        let (mut terminal, held) = setting(&home, On::Both);
        terminal.run.wait(PROMPT);
        terminal.type_now(&format!("{long}\n"));
        let (code, text) = ended(terminal, held);
        assert_eq!(code, Some(0), "{}", text.len());
        assert!(stored(&home, &long), "the value is cut");
    }

    #[test]
    fn a_value_is_edited_with_the_keys_of_a_line() {
        let home = Home::new();
        let (mut terminal, held) = setting(&home, On::Both);
        terminal.run.wait(PROMPT);
        // Ctrl-U drops the line, and Delete drops the last character.
        terminal.type_now("wrong\u{15}kept-wrong\u{7f}\u{7f}\u{7f}\u{7f}\u{7f}\u{7f}\n");
        let (code, _) = ended(terminal, held);
        assert_eq!(code, Some(0));
        assert!(stored(&home, "kept"));
    }

    #[test]
    fn the_echo_is_on_again_after_the_end_of_input_and_an_empty_line() {
        for typed in ["\u{4}", "\n"] {
            let home = Home::new();
            let (mut terminal, held) = setting(&home, On::Both);
            terminal.run.wait(PROMPT);
            terminal.type_now(typed);
            let (code, text) = ended(terminal, held);
            assert_eq!(code, Some(1), "{text}");
            assert!(text.contains("one or more visible ASCII"), "{text}");
            assert_eq!(secrets_file(&home), None);
        }
    }

    #[test]
    fn the_echo_is_on_again_after_a_signal_that_stops_the_run() {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            let home = Home::new();
            let (mut terminal, held) = setting(&home, On::Both);
            terminal.run.wait(PROMPT);
            terminal.type_now(VALUE);
            assert!(!echoes(&held));
            terminal.run.signal(signal);
            let (code, text) = ended(terminal, held);
            assert_eq!(code, Some(130), "signal {signal}");
            assert!(!text.contains(VALUE), "the terminal shows the value");
            assert_eq!(secrets_file(&home), None, "signal {signal}");
        }
    }

    #[test]
    fn the_keys_that_stop_or_quit_a_program_leave_the_prompt_as_it_is() {
        let home = Home::new();
        let (mut terminal, held) = setting(&home, On::Both);
        terminal.run.wait(PROMPT);
        terminal.run.signal(libc::SIGTSTP);
        terminal.run.signal(libc::SIGQUIT);
        terminal.type_now(&format!("{VALUE}\n"));
        let (code, _) = ended(terminal, held);
        assert_eq!(code, Some(0));
        assert!(stored(&home, VALUE));
    }

    #[test]
    fn a_name_that_is_there_is_replaced_only_after_a_yes() {
        let other = ["secret", "set", "KEY", "--for", "https://other.example"];
        for no in ["n\n", "\n", "\u{4}"] {
            let home = Home::new();
            set(&home, "KEY", VALUE);
            let before = home.files();
            let (mut terminal, held) = Terminal::start_holding(home.mds(&other), On::Both);
            terminal.answer(no);
            let (code, text) = ended(terminal, held);
            assert_eq!(code, Some(1), "{text}");
            assert!(text.contains(&format!("is set for {API}. Replace it?")));
            assert!(!text.contains(PROMPT), "it asks for a value after a no");
            assert!(home.files() == before, "a file changed");
        }
        let home = Home::new();
        set(&home, "KEY", "the-old-invented-value");
        let (mut terminal, held) = Terminal::start_holding(home.mds(&other), On::Both);
        // What was typed before the prompt is not a part of the value.
        terminal.answer("y\ntyped-too-early\n");
        terminal.run.wait(PROMPT);
        terminal.type_now(&format!("{VALUE}\n"));
        let (code, _) = ended(terminal, held);
        assert_eq!(code, Some(0));
        assert!(stored(&home, VALUE), "not the typed value alone");
        let (_, out, _) = outputs(home.mds(&["secret", "list"]));
        assert_eq!(out, "KEY  https://other.example\n");
    }

    #[test]
    fn a_change_by_another_program_after_the_question_refuses() {
        let home = Home::new();
        set(&home, "KEY", VALUE);
        let (mut terminal, held) = setting(&home, On::Both);
        terminal.answer("y\n");
        terminal.run.wait(PROMPT);
        let (code, _, _) = outputs(home.mds(&["secret", "remove", "KEY"]));
        assert_eq!(code, Some(0));
        terminal.type_now("another-invented-value\n");
        let (code, text) = ended(terminal, held);
        assert_eq!(code, Some(1), "{text}");
        assert!(text.contains("changed meanwhile"), "{text}");
        assert!(!text.contains("another-invented-value"));
        assert!(!stored(&home, "another-invented-value"));
    }

    #[test]
    fn a_question_that_no_person_can_see_is_not_asked() {
        let home = Home::new();
        set(&home, "KEY", VALUE);
        let before = home.files();
        let (terminal, held) = setting(&home, On::InputOnly);
        let (code, text) = ended(terminal, held);
        assert_eq!(code, Some(1), "{text}");
        assert!(text.contains("`mds secret remove KEY`"), "{text}");
        assert!(home.files() == before, "a file changed");
    }

    #[test]
    fn the_file_is_for_its_owner_only() {
        let home = Home::new();
        let mut command = home.mds(&["secret", "set", "KEY", "--for", API]);
        // SAFETY: `umask` only sets a number of the new process, and is safe to call
        // between `fork` and `exec`.
        unsafe {
            command.pre_exec(|| {
                libc::umask(0);
                Ok(())
            });
        }
        command.stdin(Stdio::piped()).stderr(Stdio::null());
        let mut child = command.spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(VALUE.as_bytes()).unwrap();
        drop(input);
        assert!(child.wait().unwrap().success());
        let file = secrets_file(&home).unwrap();
        let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode(&file) & 0o7777, 0o600);

        // A file that others can read is not used, and not changed.
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let before = fs::read(&file).unwrap();
        for args in [
            &["secret", "list"][..],
            &["secret", "remove", "KEY"],
            &["secret", "set", "MORE", "--for", API],
        ] {
            let (code, out, errors) = piped(&home, args, VALUE.as_bytes());
            assert_eq!(code, Some(1), "{args:?}");
            assert!(
                out.is_empty() && errors.contains("can not be used"),
                "{errors}"
            );
            assert!(!errors.contains(VALUE), "the output shows the value");
        }
        assert!(fs::read(&file).unwrap() == before, "the file changed");
        assert_eq!(mode(&file) & 0o7777, 0o644);
    }

    /// The commands of a live folder that uses the secret never show its value, and no
    /// file but that of the secrets holds it.
    #[test]
    fn no_command_of_a_live_folder_shows_the_value() {
        let home = Home::new();
        home.template("keyed", KEYED);
        let mut outputs_of_all = Vec::new();
        set(&home, "KEY", VALUE);
        let mut allow = Terminal::start(home.mds(&["allow", "notes"]), On::Both);
        allow.answer("y\n");
        let (code, text) = allow.run.finish();
        assert_eq!(code, Some(0), "{text}");
        outputs_of_all.push(text);
        let start = started(&home);
        for args in [
            &["status", "notes"][..],
            &["read", "notes/keyed.md"],
            &["status"],
            &["secret", "list"],
        ] {
            let (_, out, errors) = outputs(home.mds(args));
            outputs_of_all.extend([out, errors]);
        }
        outputs_of_all.push(start.text());
        stopped(&home, start);
        let (_, text) = run(home.mds(&["status", "notes"]));
        outputs_of_all.push(text);

        for (at, text) in outputs_of_all.iter().enumerate() {
            assert!(!text.contains(VALUE), "output {at} shows the value");
        }
        let holds = |bytes: &[u8]| {
            bytes
                .windows(VALUE.len())
                .any(|part| part == VALUE.as_bytes())
        };
        let found: Vec<PathBuf> = home
            .files()
            .into_iter()
            .filter(|(path, bytes)| holds(bytes) || holds(path.to_string_lossy().as_bytes()))
            .map(|(path, _)| path)
            .collect();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].ends_with("secrets.json"), "{found:?}");
    }
}
