//! Command-line answers and UTC dates.

mod common;
#[allow(dead_code)]
mod git_fixture;

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use common::{diagnostic_contains, mds_bin};

const ASK: &str = "---\nask: {n: ['5', 'a=b']}\n---\n{{ ask.n }}\n";
const DAY: &str = "{{ today }}\n";
const CONFIG: &str = r#"{"variants":{"a":{"vars":{}},"b":{"vars":{}}}}"#;
const ANSWER_HELP: &str = "--ask <name>=<value>";

fn command(dir: &Path, mode: &str, file: &str) -> Command {
    let mut cmd = mds_bin();
    cmd.current_dir(dir).args([mode, file]);
    if mode == "diff" {
        cmd.args(["--variant", "a", "--variant", "b"]);
    }
    cmd
}

fn check(out: &Output, code: i32) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(code), "{stderr}");
    stderr.into_owned()
}

#[test]
fn documented_decision_command_produces_recorded_markdown() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let readme = include_str!("../../../examples/README.md");
    let command = readme
        .lines()
        .find(|line| line.starts_with("mds build examples/decisions/"))
        .expect("documented decision command");
    let out = mds_bin()
        .current_dir(&root)
        .args(command.split_ascii_whitespace().skip(1))
        .output()
        .unwrap();
    check(&out, 0);
    let expected = fs::read_to_string(root.join("examples/decisions/expected.md"))
        .unwrap()
        .replace("\r\n", "\n");
    assert_eq!(out.stdout, expected.as_bytes());
}

fn build_stdin(dir: &Path, args: &[&str], source: &str) -> Output {
    let mut child = command(dir, "build", "-")
        .args(["-o", "-"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Err(err) = child.stdin.take().unwrap().write_all(source.as_bytes()) {
        assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
    }
    child.wait_with_output().unwrap()
}

#[test]
fn documented_json_answer_filters_items_and_keeps_the_selected_text_on_one_line() {
    let docs = include_str!("../../../docs/data.md").replace("\r\n", "\n");
    let (_, example) = docs.split_once("## Read a JSON answer").unwrap();
    let (_, command) = example.split_once("mds build - -o - --ask '").unwrap();
    let (answer, body) = command.split_once("' <<'MDS'\n").unwrap();
    let (source, _) = body.split_once("\nMDS\n").unwrap();
    let control = answer.replace("\"show\":true", "\"show\":false");
    assert_ne!(answer, control);
    let dir = tempfile::tempdir().unwrap();
    for (answer, expected) in [(answer, "- Check results # Review"), (&control, "")] {
        let out = build_stdin(dir.path(), &["--ask", answer], source);
        check(&out, 0);
        assert_eq!(String::from_utf8(out.stdout).unwrap().trim_end(), expected);
    }
}

#[test]
fn stdin_build_matches_the_shared_safe_value_vectors() {
    let rows: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../mds-core/tests/fixtures/safe-value-vectors.json"
    ))
    .unwrap();
    for row in rows {
        let name = row["name"].as_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".mdsroot"), "").unwrap();
        if let Some(modules) = row["modules"].as_object() {
            for (file, content) in modules {
                fs::write(dir.path().join(file), content.as_str().unwrap()).unwrap();
            }
        }
        let mut args = Vec::new();
        if let Some(answers) = row["ask"].as_object() {
            for (key, answer) in answers {
                args.extend([
                    "--ask".into(),
                    format!("{key}={}", answer.as_str().unwrap()),
                ]);
            }
        }
        if let Some(day) = row["today"].as_str() {
            args.extend(["--today".into(), day.into()]);
        }
        let args: Vec<_> = args.iter().map(String::as_str).collect();
        let out = build_stdin(dir.path(), &args, row["source"].as_str().unwrap());
        match row["code"].as_str() {
            // The CLI validates the date flag before compile and emits a usage error.
            Some("mds::invalid_options") => {
                let stderr = check(&out, 2);
                assert!(
                    diagnostic_contains(&stderr, "YYYY-MM-DD"),
                    "{name}: {stderr}"
                );
            }
            Some(code) => {
                let stderr = check(&out, 1);
                assert!(
                    out.stdout.is_empty() && stderr.contains(code),
                    "{name}: {stderr}"
                );
                if let Some(message) = row["message"].as_str() {
                    assert!(diagnostic_contains(&stderr, message), "{name}: {stderr}");
                }
            }
            None => {
                check(&out, 0);
                assert_eq!(
                    out.stdout,
                    row["output"].as_str().unwrap().as_bytes(),
                    "{name}"
                );
            }
        }
    }
}

#[test]
fn build_and_diff_list_questions_and_accept_text_and_day() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("mds.json"), CONFIG).unwrap();
    fs::write(dir.path().join("ask.mds"), ASK).unwrap();
    fs::write(dir.path().join("day.mds"), DAY).unwrap();
    for mode in ["build", "diff"] {
        let missing = command(dir.path(), mode, "ask.mds").output().unwrap();
        let text = check(&missing, 1);
        for expected in ["mds::ask", "n: 5, a=b", ANSWER_HELP] {
            assert!(diagnostic_contains(&text, expected), "{mode}: {text}");
        }
        let missing = command(dir.path(), mode, "day.mds").output().unwrap();
        let text = check(&missing, 2);
        assert!(diagnostic_contains(&text, "--today YYYY-MM-DD"));
        for (file, args) in [
            ("ask.mds", ["--ask", "n=5"]),
            ("day.mds", ["--today", "2024-02-29"]),
        ] {
            check(
                &command(dir.path(), mode, file).args(args).output().unwrap(),
                0,
            );
        }
    }
    assert_eq!(
        fs::read_to_string(dir.path().join("ask.md")).unwrap(),
        "5\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("day.md")).unwrap(),
        "2024-02-29\n"
    );
}

#[test]
fn duplicate_answers_warn_and_last_value_keeps_the_first_equals_after_the_name() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("main.mds"), ASK).unwrap();
    let out = command(dir.path(), "build", "main.mds")
        .args(["-o", "-", "--ask", "n=5", "--ask", "n=a=b"])
        .output()
        .unwrap();
    let stderr = check(&out, 0);
    assert!(stderr.contains("more than once in --ask"), "{stderr}");
    assert_eq!(out.stdout, b"a=b\n");
}

#[test]
fn bad_day_precedes_any_input_read_or_output_write() {
    let dir = tempfile::tempdir().unwrap();
    for mode in ["build", "diff"] {
        for invalid in ["2023-02-29", "2024-01-01T00:00:00Z"] {
            let out = command(dir.path(), mode, "absent.mds")
                .args(["--today", invalid])
                .output()
                .unwrap();
            let stderr = check(&out, 2);
            assert!(stderr.contains("YYYY-MM-DD"), "{stderr}");
            assert!(!stderr.contains("not found"), "{stderr}");
        }
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn check_lint_fmt_accept_pending_values_but_refuse_the_flags() {
    let dir = tempfile::tempdir().unwrap();
    for (file, source) in [("ask.mds", ASK), ("day.mds", DAY)] {
        fs::write(dir.path().join(file), source).unwrap();
        let flags = if file == "ask.mds" {
            ["--ask", "n=5"]
        } else {
            ["--today", "2024-02-29"]
        };
        for mode in ["check", "lint", "fmt"] {
            check(&command(dir.path(), mode, file).output().unwrap(), 0);
            let out = command(dir.path(), mode, file)
                .args(flags)
                .output()
                .unwrap();
            let stderr = check(&out, 2);
            assert!(stderr.contains("unexpected argument"), "{stderr}");
        }
    }
    assert!(fs::read_to_string(dir.path().join("ask.mds"))
        .unwrap()
        .contains("ask:"));
    assert!(fs::read_to_string(dir.path().join("day.mds"))
        .unwrap()
        .contains("today"));
}

#[test]
fn watch_help_lists_answers_but_the_command_refuses_a_day_flag() {
    let dir = tempfile::tempdir().unwrap();
    let help = command(dir.path(), "watch", "--help").output().unwrap();
    check(&help, 0);
    assert!(String::from_utf8_lossy(&help.stdout).contains("--ask <NAME=VALUE>"));
    let out = command(dir.path(), "watch", "missing.mds")
        .args(["--today", "2024-02-29"])
        .output()
        .unwrap();
    let stderr = check(&out, 2);
    assert!(stderr.contains("unexpected argument"), "{stderr}");
}

#[test]
fn directory_delivers_answers_only_to_entries_with_questions() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("plain.mds"), "Plain\n").unwrap();
    let run = || {
        command(dir.path(), "build", ".")
            .args(["--ask", "n=5"])
            .output()
            .unwrap()
    };
    let stderr = check(&run(), 1);
    assert!(
        diagnostic_contains(&stderr, "No page declares ask:"),
        "{stderr}"
    );
    assert!(!dir.path().join("plain.md").exists());
    fs::write(dir.path().join("questions.mds"), ASK).unwrap();
    check(&run(), 0);
    assert_eq!(
        fs::read_to_string(dir.path().join("plain.md")).unwrap(),
        "Plain\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("questions.md")).unwrap(),
        "5\n"
    );
}

#[test]
fn folder_shares_answers_and_names_only_unused_questions() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.mds"), ASK).unwrap();
    fs::write(
        dir.path().join("b.mds"),
        "---\nask: {x: text}\n---\n{{ ask.x }}\n",
    )
    .unwrap();
    let run = |extra: &[&str]| {
        command(dir.path(), "build", ".")
            .args(["--ask", "n=5", "--ask", "x=yes"])
            .args(extra)
            .output()
            .unwrap()
    };
    check(&run(&[]), 0);
    assert_eq!(fs::read_to_string(dir.path().join("a.md")).unwrap(), "5\n");
    assert_eq!(
        fs::read_to_string(dir.path().join("b.md")).unwrap(),
        "yes\n"
    );
    let stderr = check(&run(&["--ask", "tyop=value-marker"]), 1);
    assert_eq!(stderr.matches("mds::ask").count(), 1, "{stderr}");
    assert!(stderr.contains("tyop"), "{stderr}");
    assert!(!stderr.contains("value-marker"), "{stderr}");
}

#[test]
fn folder_does_not_add_an_unused_answer_error_when_a_page_fails() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("bad.mds"), "{{ unknown_variable }}\n").unwrap();
    let out = command(dir.path(), "build", ".")
        .args(["--ask", "tyop=value-marker"])
        .output()
        .unwrap();
    let stderr = check(&out, 1);
    assert!(stderr.contains("unknown_variable"), "{stderr}");
    assert!(!stderr.contains("tyop"), "{stderr}");
}

#[test]
fn file_and_stdin_leave_extra_answer_checks_to_the_core() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("main.mds"), "Plain\n").unwrap();
    let out = command(dir.path(), "build", "main.mds")
        .args(["--ask", "n=5"])
        .output()
        .unwrap();
    assert!(check(&out, 1).contains("mds::ask"));
    for (answer, code) in [("n=5", 0), ("other=5", 1)] {
        let mut child = command(dir.path(), "build", "-")
            .args(["--ask", answer])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(ASK.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        let text = check(&out, code);
        if code == 0 {
            assert_eq!(out.stdout, b"5\n");
        } else {
            assert!(diagnostic_contains(&text, ANSWER_HELP), "{text}");
        }
    }
}

#[test]
fn revision_diff_supplies_identical_runtime_inputs_to_both_sides() {
    let repo = git_fixture::Repo::new();
    repo.write("main.mds", format!("{ASK}{DAY}"));
    repo.commit("first");
    repo.write("main.mds", format!("{ASK}{DAY}New\n"));
    repo.commit("second");
    let mut cmd = mds_bin();
    repo.git_env(&mut cmd);
    let out = cmd
        .current_dir(&repo.repo)
        .args([
            "diff",
            "main.mds",
            "--rev",
            "first",
            "--rev",
            "second",
            "--ask",
            "n=5",
            "--today",
            "2024-02-29",
        ])
        .output()
        .unwrap();
    check(&out, 4);
    let patch = String::from_utf8(out.stdout).unwrap();
    assert!(patch.contains(" 5\n 2024-02-29\n+New\n"), "{patch}");
}

#[test]
fn answer_errors_do_not_echo_controls_or_long_answers() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("main.mds"), ASK).unwrap();
    let long = "bad".repeat(1024);
    for value in [
        format!("n=bad{}line\nnext", char::from(0x1b)),
        format!("n={long}"),
    ] {
        let out = command(dir.path(), "build", "main.mds")
            .args(["--ask", &value])
            .output()
            .unwrap();
        let stderr = check(&out, 1);
        assert!(!out.stderr.contains(&0x1b));
        assert!(!stderr.contains("\nnext") && !stderr.contains(&long));
        assert!(diagnostic_contains(&stderr, ANSWER_HELP), "{stderr}");
    }
}

#[test]
fn fault_policy_has_no_build_effect_and_tools_keep_the_valid_header() {
    let dir = tempfile::tempdir().unwrap();
    let source = "---\non_fault: old\n---\nBody\n";
    fs::write(dir.path().join("main.mds"), source).unwrap();
    fs::write(dir.path().join("mds.json"), CONFIG).unwrap();
    for mode in ["build", "diff", "check", "lint", "fmt"] {
        check(&command(dir.path(), mode, "main.mds").output().unwrap(), 0);
    }
    assert_eq!(
        fs::read_to_string(dir.path().join("main.md")).unwrap(),
        "Body\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("main.mds")).unwrap(),
        source
    );
}

#[test]
fn malformed_answer_flags_exit_two_without_echoing_the_input() {
    let dir = tempfile::tempdir().unwrap();
    let value = format!("{}{}", char::from(0x1b), "unshown answer".repeat(1024));
    for mode in ["build", "diff", "watch"] {
        let out = command(dir.path(), mode, "missing.mds")
            .args(["--ask", &value])
            .output()
            .unwrap();
        let text = check(&out, 2);
        assert!(diagnostic_contains(&text, ANSWER_HELP));
        assert!(!text.contains("unshown answer") && !out.stderr.contains(&0x1b));
    }
}
