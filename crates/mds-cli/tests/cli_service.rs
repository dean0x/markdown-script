//! `mds start --autostart`: the entry of each system, the copy and the list, the program
//! that the entry starts, and what the commands say about them.
//!
//! No test that runs by default calls a program of the system: the runner is a fake one,
//! and a run of `mds` here has a home that is not the home of the account, so its real
//! runner runs nothing. The tests with the real programs are ignored and stop at once
//! outside a runner of GitHub.

mod common;
mod live_support;
#[allow(dead_code)]
mod net_listener;

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use live_support::{outputs, run, started, stopped, until, Home, Run};
use mds_runtime::autostart::entry_text::{self, Named};
use mds_runtime::autostart::{
    self, AutostartError, Call, Found, Os, Ran, Runner, System, SystemRunner,
};
use mds_runtime::state::StateFolder;

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The text on a page after its folder stopped.
const STOPPED: &str = "the engine stopped";
/// The bytes of a program that no test runs.
const BYTES: &[u8] = b"not a program";

// ── A fake runner ───────────────────────────────────────────────────────────

/// Keeps each call. A call fails when one of `failing` is its first or second word. A good
/// `schtasks /Create` or `/Delete` changes the task that `/Query` prints.
#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<String>>,
    failing: Vec<&'static str>,
    /// What `schtasks /Query` prints; `None`: there is no task.
    task: Mutex<Option<String>>,
    refused: bool,
}

impl Fake {
    fn taken(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }

    /// A fake that refuses `failing`, with the task that this one has.
    fn refusing(&self, failing: &[&'static str]) -> Self {
        Self {
            failing: failing.to_vec(),
            task: Mutex::new(self.task.lock().unwrap().clone()),
            ..Self::default()
        }
    }
}

/// The text of the file of a task: UTF-16 with its byte order mark.
fn task_text(file: &Path) -> String {
    let bytes = fs::read(file).unwrap();
    assert_eq!(&bytes[..2], [0xff, 0xfe], "UTF-16 with its mark");
    let units: Vec<u16> = bytes[2..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|two| u16::from_le_bytes(*two))
        .collect();
    String::from_utf16(&units).unwrap()
}

impl Runner for Fake {
    fn allowed(&self) -> Result<(), String> {
        if self.refused {
            Err("a test says no".to_owned())
        } else {
            Ok(())
        }
    }

    fn run(&self, call: &Call) -> Result<Ran, String> {
        let args: Vec<String> = call
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        self.calls.lock().unwrap().push(args.join(" "));
        let fails = args
            .iter()
            .take(2)
            .any(|arg| self.failing.contains(&arg.as_str()));
        let mut ran = Ran {
            ok: !fails,
            out: Vec::new(),
            err: if fails {
                b"  refused\x1b[31m\nmore\n".to_vec()
            } else {
                Vec::new()
            },
        };
        let mut task = self.task.lock().unwrap();
        match args.first().map(String::as_str) {
            Some("/Query") => match &*task {
                Some(xml) => ran.out = xml.clone().into_bytes(),
                None => ran.ok = false,
            },
            Some("/Create") if ran.ok => *task = Some(task_text(Path::new(&args[4]))),
            Some("/Delete") if ran.ok => *task = None,
            _ => {}
        }
        Ok(ran)
    }
}

/// The system `os` with its entry file below `home`, reached by `fake`.
fn system<'a>(os: Os, fake: &'a Fake, home: &Home) -> System<'a> {
    System {
        os,
        runner: fake,
        tool: PathBuf::from("/the/tool"),
        entries: home.temp.path().join("entries"),
        uid: 501,
        account: "PC\\sam".to_owned(),
        pause: Duration::ZERO,
    }
}

/// The system of this computer, with its entry where a command of a test looks for it.
fn here<'a>(fake: &'a Fake, home: &Home) -> System<'a> {
    let entries = if cfg!(target_os = "macos") {
        "home/Library/LaunchAgents"
    } else {
        "home/config/systemd/user"
    };
    System {
        entries: home.temp.path().join(entries),
        ..system(Os::this(), fake, home)
    }
}

/// A home whose folders are closed to other users, with the folder `notes` that has one
/// page.
fn home() -> Home {
    let home = Home::new();
    home.template("plain", "A\n");
    #[cfg(unix)]
    close(home.temp.path());
    home
}

/// Take the rights of other users from `folder` and each folder in it, whatever the umask
/// of the test run is.
#[cfg(unix)]
fn close(folder: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
    for entry in fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            close(&entry.path());
        }
    }
}

/// The state folder of the home.
fn state(home: &Home) -> StateFolder {
    StateFolder::open(|name| home.var(name)).unwrap()
}

fn root(home: &Home) -> PathBuf {
    let base = mds_runtime::state::user_base(|name| home.var(name)).unwrap();
    fs::canonicalize(base.join("mds")).unwrap()
}

/// Make the folder `name` beside `notes`, with one page that says `text`.
fn folder(home: &Home, name: &str, text: &str) -> PathBuf {
    let templates = home.temp.path().join(name).join("_templates");
    fs::create_dir_all(&templates).unwrap();
    fs::write(templates.join("plain.mds"), format!("{text}\n")).unwrap();
    #[cfg(unix)]
    close(&home.temp.path().join(name));
    fs::canonicalize(home.temp.path().join(name)).unwrap()
}

fn notes(home: &Home) -> PathBuf {
    fs::canonicalize(home.notes()).unwrap()
}

fn page(folder: &Path) -> String {
    fs::read_to_string(folder.join("plain.md")).unwrap_or_default()
}

fn listed(state: &StateFolder) -> Vec<PathBuf> {
    let listed = autostart::listed(state).unwrap();
    listed
        .into_iter()
        .map(|one| PathBuf::from(one.path))
        .collect()
}

/// The names of the copies of the program.
fn copies(home: &Home) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root(home).join("bin")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn copy_name(version: &str) -> String {
    let suffix = if cfg!(windows) { ".exe" } else { "" };
    format!("mds-{version}{suffix}")
}

/// Turn the start by itself on for `folder`, with a fake system of macOS.
fn on(home: &Home, folder: &Path, fake: &Fake, program: &[u8]) -> PathBuf {
    let system = system(Os::Macos, fake, home);
    autostart::turn_on(&system, &state(home), folder, program, VERSION)
        .unwrap()
        .program
}

// ── The text of each entry ──────────────────────────────────────────────────

/// A path with each character that a format of an entry gives a meaning.
const HARD: &str = "/a b&c<d>%e$f\"g\\h'/é";

#[test]
fn the_launchd_agent_escapes_each_value_as_xml() {
    let text = entry_text::launchd_plist(&Named {
        program: "/state/bin/mds-1.2.3",
        state: HARD,
        version: "1.2.3",
    })
    .unwrap();
    let state = "/a b&amp;c&lt;d&gt;%e$f&quot;g\\h&apos;/é";
    assert!(
        text.contains(&format!(
            "    <string>/state/bin/mds-1.2.3</string>\n    <string>autostart-run</string>\n    \
             <string>{state}</string>\n"
        )),
        "{text}"
    );
    for part in [
        "<string>io.github.dean0x.mdscript.autostart</string>",
        "<key>RunAtLoad</key>\n  <true/>",
        "<key>KeepAlive</key>\n  <true/>",
        "<key>ThrottleInterval</key>\n  <integer>10</integer>",
        "<!-- mds-autostart 1.2.3 -->",
    ] {
        assert!(text.contains(part), "no {part:?} in:\n{text}");
    }
    assert_eq!(entry_text::version_of(&text), Some("1.2.3"));
}

/// The reader of property lists of macOS gives each value back as it was.
#[cfg(target_os = "macos")]
#[test]
fn macos_reads_each_argument_of_the_agent_as_it_is() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("agent.plist");
    let text = entry_text::launchd_plist(&Named {
        program: HARD,
        state: HARD,
        version: "1.2.3",
    })
    .unwrap();
    fs::write(&file, text).unwrap();
    let mut plutil = Command::new("/usr/bin/plutil");
    plutil
        .args(["-convert", "json", "-o", "-", "--"])
        .arg(&file);
    let (code, out, errors) = outputs(plutil);
    assert_eq!(code, Some(0), "{errors}");
    let read: serde_json::Value = serde_json::from_str(&out).unwrap();
    let arguments = read["ProgramArguments"].as_array().unwrap();
    assert_eq!(arguments.len(), 3);
    assert_eq!(arguments[0], HARD);
    assert_eq!(arguments[1], "autostart-run");
    assert_eq!(arguments[2], HARD);
}

#[test]
fn the_systemd_unit_quotes_each_word_and_keeps_percent_and_dollar() {
    let text = entry_text::systemd_unit(&Named {
        program: "/a b&c<d>%e$f/é/bin/mds-1.2.3",
        state: HARD,
        version: "1.2.3",
    })
    .unwrap();
    // `%%` is one `%`; with `:` a `$` is itself; in quotes `\` and `"` take a `\`.
    let line = "ExecStart=:\"/a b&c<d>%%e$f/é/bin/mds-1.2.3\" \"autostart-run\" \
                \"/a b&c<d>%%e$f\\\"g\\\\h'/é\"\n";
    assert!(text.contains(line), "{text}");
    for part in [
        "# mds-autostart 1.2.3\n",
        "Restart=always\n",
        "RestartSec=5\n",
        "WantedBy=default.target\n",
    ] {
        assert!(text.contains(part), "no {part:?} in:\n{text}");
    }
    assert!(!text.to_lowercase().contains("linger"), "{text}");
    for program in ["/a\"b/mds-1", "/a\\b/mds-1", "/a'b/mds-1"] {
        let refused = entry_text::systemd_unit(&Named {
            program,
            state: "/s",
            version: "1",
        });
        assert!(
            matches!(refused, Err(AutostartError::Value(_))),
            "{program}"
        );
    }
}

#[test]
fn the_windows_task_is_for_this_user_alone_and_has_no_time_limit() {
    let named = Named {
        program: r"C:\Users\a b&c<é$\mds\bin\mds-1.2.3.exe",
        state: r"C:\Users\a b&c<é$\mds",
        version: "1.2.3",
    };
    let text = entry_text::task_xml(&named, "PC\\s&m").unwrap();
    for part in [
        "<Command>C:\\Users\\a b&amp;c&lt;é$\\mds\\bin\\mds-1.2.3.exe</Command>",
        "<Arguments>autostart-run &quot;C:\\Users\\a b&amp;c&lt;é$\\mds&quot;</Arguments>",
        "<UserId>PC\\s&amp;m</UserId>",
        "<LogonType>InteractiveToken</LogonType>",
        "<RunLevel>LeastPrivilege</RunLevel>",
        "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
        "<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
        "<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>",
        "<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
        "<RestartOnFailure>",
        "<LogonTrigger>",
        &entry_text::task_mark(named.state),
    ] {
        assert!(text.contains(part), "no {part:?} in:\n{text}");
    }
    assert_eq!(text.matches("<UserId>PC\\s&amp;m</UserId>").count(), 2);
    for state in [r"C:\a%TEMP%", r"C:\$(Arg0)"] {
        let refused = entry_text::task_xml(&Named { state, ..named }, "PC\\sam");
        assert!(matches!(refused, Err(AutostartError::Value(_))), "{state}");
    }
}

#[test]
fn no_entry_holds_a_line_break() {
    for broken in ["/a\nb", "/a\rb", "/a\u{0}b", "/a\tb"] {
        let good = Named {
            program: "/p",
            state: "/s",
            version: "1",
        };
        for named in [
            Named {
                program: broken,
                ..good
            },
            Named {
                state: broken,
                ..good
            },
            Named {
                version: broken,
                ..good
            },
        ] {
            assert!(entry_text::launchd_plist(&named).is_err(), "{named:?}");
            assert!(entry_text::systemd_unit(&named).is_err(), "{named:?}");
            assert!(
                entry_text::task_xml(&named, "PC\\sam").is_err(),
                "{named:?}"
            );
        }
    }
}

// ── The calls ───────────────────────────────────────────────────────────────

/// The systems that take a path of this computer. A systemd unit refuses a backslash, which
/// each path of Windows has.
fn systems() -> impl Iterator<Item = Os> {
    [Os::Macos, Os::Linux, Os::Windows]
        .into_iter()
        .filter(|os| !cfg!(windows) || *os != Os::Linux)
}

#[test]
fn each_system_gets_exactly_these_calls_to_turn_on_and_off() {
    for os in systems() {
        let home = home();
        let state = state(&home);
        let fake = Fake::default();
        let system = system(os, &fake, &home);
        let two = folder(&home, "two", "B");

        let on = autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION).unwrap();
        let first = fake.taken();
        let entries = home.temp.path().join("entries");
        let base = mds_runtime::state::user_base(|name| home.var(name)).unwrap();
        let task = base.join("mds").join("autostart").join("task.xml");
        let expected: Vec<String> = match os {
            Os::Macos => vec![
                "enable gui/501/io.github.dean0x.mdscript.autostart".to_owned(),
                "bootout gui/501/io.github.dean0x.mdscript.autostart".to_owned(),
                format!(
                    "bootstrap gui/501 {}",
                    entries
                        .join("io.github.dean0x.mdscript.autostart.plist")
                        .display()
                ),
            ],
            Os::Linux => [
                "--user show-environment",
                "--user daemon-reload",
                "--user enable mds-autostart.service",
                "--user restart mds-autostart.service",
            ]
            .map(str::to_owned)
            .to_vec(),
            Os::Windows => vec![
                "/Query /TN mds-autostart-sam /XML".to_owned(),
                "/End /TN mds-autostart-sam".to_owned(),
                format!("/Create /TN mds-autostart-sam /XML {} /F", task.display()),
                "/Run /TN mds-autostart-sam".to_owned(),
            ],
        };
        assert_eq!(first, expected, "{os:?}");
        // The entry names the copy with no verbatim prefix of Windows.
        assert_eq!(
            fs::canonicalize(&on.program).unwrap(),
            root(&home).join("bin").join(copy_name(VERSION))
        );
        let written = match system.entry_file() {
            Some(file) => fs::read_to_string(file).unwrap(),
            None => task_text(&task),
        };
        assert!(written.contains(&copy_name(VERSION)), "{written}");
        assert!(
            !written.contains("notes"),
            "a live folder is named:\n{written}"
        );

        // A second folder: the entry is the same, so nothing is replaced.
        autostart::turn_on(&system, &state, &two, BYTES, VERSION).unwrap();
        let second: Vec<String> = match os {
            Os::Macos => vec!["print gui/501/io.github.dean0x.mdscript.autostart".to_owned()],
            Os::Linux => [
                "--user show-environment",
                "--user enable mds-autostart.service",
                "--user start mds-autostart.service",
            ]
            .map(str::to_owned)
            .to_vec(),
            Os::Windows => vec![
                "/Query /TN mds-autostart-sam /XML".to_owned(),
                "/Run /TN mds-autostart-sam".to_owned(),
            ],
        };
        assert_eq!(fake.taken(), second, "{os:?}");
        assert_eq!(listed(&state), [notes(&home), two.clone()]);

        // One off: the entry and the copy stay.
        let removed = autostart::unlist(&state, &notes(&home)).unwrap();
        assert!(removed.was && removed.left == 1, "{removed:?}");
        let kept = autostart::tear_down(&system, &state, VERSION).unwrap();
        assert_eq!(kept.entry, Found::Nothing);
        assert_eq!(fake.taken(), Vec::<String>::new(), "{os:?}");
        assert_eq!(copies(&home), [copy_name(VERSION)]);

        // The last off: no entry and no copy.
        let removed = autostart::unlist(&state, &two).unwrap();
        assert!(removed.was && removed.left == 0, "{removed:?}");
        let gone = autostart::tear_down(&system, &state, VERSION).unwrap();
        assert!(matches!(gone.entry, Found::Ours { .. }), "{gone:?}");
        assert!(gone.left.is_empty(), "{gone:?}");
        let last: Vec<String> = match os {
            Os::Macos => vec!["bootout gui/501/io.github.dean0x.mdscript.autostart".to_owned()],
            Os::Linux => [
                "--user disable --now mds-autostart.service",
                "--user daemon-reload",
            ]
            .map(str::to_owned)
            .to_vec(),
            Os::Windows => vec![
                "/Query /TN mds-autostart-sam /XML".to_owned(),
                "/End /TN mds-autostart-sam".to_owned(),
                "/Delete /TN mds-autostart-sam /F".to_owned(),
            ],
        };
        assert_eq!(fake.taken(), last, "{os:?}");
        assert!(copies(&home).is_empty());
        assert!(!system.entry_file().is_some_and(|file| file.exists()));
        assert!(!task.exists());
    }
}

#[test]
fn a_start_that_the_system_refuses_leaves_no_folder_entry_or_copy() {
    for os in systems() {
        let failing = match os {
            Os::Macos => "bootstrap",
            Os::Linux => "restart",
            Os::Windows => "/Create",
        };
        let home = home();
        let state = state(&home);
        let fake = Fake {
            failing: vec![failing],
            ..Fake::default()
        };
        let system = system(os, &fake, &home);
        let error = autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION)
            .unwrap_err()
            .to_string();
        assert!(error.contains("failed: refused"), "{os:?}: {error}");
        assert!(
            !error.contains('\u{1b}') && !error.contains('\n'),
            "not one safe line: {error:?}"
        );
        assert!(listed(&state).is_empty(), "{os:?}");
        assert!(copies(&home).is_empty(), "{os:?}");
        assert!(!system.entry_file().is_some_and(|file| file.exists()));
    }
}

// ── A removal that the system refuses ───────────────────────────────────────

/// The file of the entry, or the private copy of the task.
fn entry_at(home: &Home, system: &System<'_>) -> PathBuf {
    system
        .entry_file()
        .unwrap_or_else(|| root(home).join("autostart").join("task.xml"))
}

const AGENT: &str = "gui/501/io.github.dean0x.mdscript.autostart";

/// The calls of a removal, the one that is refused in the middle of them.
fn removal(os: Os) -> (&'static str, Vec<String>, Vec<String>) {
    let owned = |calls: &[&str]| calls.iter().map(|call| (*call).to_owned()).collect();
    match os {
        Os::Macos => (
            "bootout",
            vec![format!("bootout {AGENT}"), format!("print {AGENT}")],
            vec![format!("bootout {AGENT}")],
        ),
        Os::Linux => (
            "disable",
            owned(&["--user disable --now mds-autostart.service"]),
            owned(&[
                "--user disable --now mds-autostart.service",
                "--user daemon-reload",
            ]),
        ),
        Os::Windows => {
            let calls = [
                "/Query /TN mds-autostart-sam /XML",
                "/End /TN mds-autostart-sam",
                "/Delete /TN mds-autostart-sam /F",
            ];
            ("/Delete", owned(&calls), owned(&calls))
        }
    }
}

#[test]
fn a_refused_removal_keeps_the_entry_and_the_copy_and_the_next_one_tries_again() {
    for os in systems() {
        let home = home();
        let state = state(&home);
        let fake = Fake::default();
        let good = system(os, &fake, &home);
        autostart::turn_on(&good, &state, &notes(&home), BYTES, VERSION).unwrap();
        autostart::unlist(&state, &notes(&home)).unwrap();
        let entry = entry_at(&home, &good);
        let written = fs::read(&entry).unwrap();
        let (word, refused, removed) = removal(os);

        let refusing = fake.refusing(&[word]);
        let error = autostart::tear_down(&system(os, &refusing, &home), &state, VERSION)
            .unwrap_err()
            .to_string();
        assert!(error.contains("failed: refused"), "{os:?}: {error}");
        assert!(
            error.ends_with(". The entry stays, and the next `mds stop` tries again"),
            "{os:?}: {error}"
        );
        assert_eq!(refusing.taken(), refused, "{os:?}");
        assert_eq!(fs::read(&entry).unwrap(), written, "{os:?}");
        assert_eq!(copies(&home), [copy_name(VERSION)], "{os:?}");

        fake.taken();
        let torn = autostart::tear_down(&good, &state, VERSION).unwrap();
        assert!(matches!(torn.entry, Found::Ours { .. }), "{os:?}: {torn:?}");
        assert_eq!(fake.taken(), removed, "{os:?}");
        assert!(!entry.exists(), "{os:?}");
        assert!(copies(&home).is_empty(), "{os:?}");
    }
}

#[test]
fn an_agent_that_is_not_loaded_is_removed_with_no_error() {
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    on(&home, &notes(&home), &fake, BYTES);
    autostart::unlist(&state, &notes(&home)).unwrap();

    let not_loaded = fake.refusing(&["bootout", "print"]);
    let system = system(Os::Macos, &not_loaded, &home);
    autostart::tear_down(&system, &state, VERSION).unwrap();
    assert!(!system.entry_file().unwrap().exists());
    assert!(copies(&home).is_empty());
}

#[test]
fn with_an_empty_list_an_entry_that_can_not_be_removed_keeps_its_copy() {
    for os in systems() {
        let failing: &[&'static str] = match os {
            Os::Macos => &["bootstrap", "bootout"],
            Os::Linux => &["restart", "disable"],
            Os::Windows => &["/Run", "/Delete"],
        };
        let home = home();
        let state = state(&home);
        let fake = Fake::default().refusing(failing);
        let system = system(os, &fake, &home);
        let error = autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION)
            .unwrap_err()
            .to_string();
        assert!(error.contains("failed: refused"), "{os:?}: {error}");
        assert!(listed(&state).is_empty(), "{os:?}");
        assert!(entry_at(&home, &system).exists(), "{os:?}");
        assert_eq!(copies(&home), [copy_name(VERSION)], "{os:?}");
    }
}

/// The unit is disabled and goes; only the reload of systemd fails after it.
#[test]
fn a_refused_reload_alone_takes_the_unit_and_says_so() {
    if cfg!(windows) {
        return;
    }
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    let good = system(Os::Linux, &fake, &home);
    autostart::turn_on(&good, &state, &notes(&home), BYTES, VERSION).unwrap();
    autostart::unlist(&state, &notes(&home)).unwrap();

    let refusing = fake.refusing(&["daemon-reload"]);
    let system = system(Os::Linux, &refusing, &home);
    let error = autostart::tear_down(&system, &state, VERSION)
        .unwrap_err()
        .to_string();
    assert!(
        error.starts_with("`systemctl daemon-reload` failed: refused"),
        "{error}"
    );
    assert!(!error.contains("stays"), "{error}");
    assert!(!system.entry_file().unwrap().exists());

    // In a start that fails, the unit is gone, so its copy goes too.
    let error = autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION).unwrap_err();
    assert!(error.to_string().contains("daemon-reload"), "{error}");
    assert!(!system.entry_file().unwrap().exists());
    assert!(copies(&home).is_empty(), "{:?}", copies(&home));
}

/// A stop with nothing to turn off still tries the removal that an earlier one could not
/// do, and the real runner of a test run may call nothing.
#[test]
fn a_later_stop_tries_the_removal_again_and_does_not_hide_a_refusal() {
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    autostart::turn_on(&here(&fake, &home), &state, &notes(&home), BYTES, VERSION).unwrap();
    autostart::unlist(&state, &notes(&home)).unwrap();

    let (code, text) = run(mds(&home, &["stop", "notes"]));
    assert_eq!(code, Some(2), "{text}");
    assert!(text.contains("did not run"), "{text}");
    assert!(text.contains("The entry stays"), "{text}");
    assert_eq!(copies(&home), [copy_name(VERSION)]);
}

#[test]
fn a_computer_with_no_manager_of_the_user_gets_nothing() {
    let home = home();
    let state = state(&home);
    let fake = Fake {
        failing: vec!["show-environment"],
        ..Fake::default()
    };
    let error = autostart::turn_on(
        &system(Os::Linux, &fake, &home),
        &state,
        &notes(&home),
        BYTES,
        VERSION,
    )
    .unwrap_err();
    assert!(matches!(error, AutostartError::NoManager), "{error}");
    assert_eq!(fake.taken(), ["--user show-environment"]);
    assert!(listed(&state).is_empty() && copies(&home).is_empty());
}

#[test]
fn a_runner_that_may_not_change_the_system_gets_no_call_and_nothing_is_made() {
    let home = home();
    let state = state(&home);
    let fake = Fake {
        refused: true,
        ..Fake::default()
    };
    let before = home.files();
    let error = autostart::turn_on(
        &system(Os::Macos, &fake, &home),
        &state,
        &notes(&home),
        BYTES,
        VERSION,
    )
    .unwrap_err()
    .to_string();
    assert_eq!(
        error,
        "the start by itself is not possible here: a test says no"
    );
    assert!(fake.taken().is_empty());
    assert_eq!(home.files(), before);
}

/// The guard of this computer: the real runner runs nothing for a home that is not the
/// home of the account. The program that it is given here does nothing.
#[cfg(unix)]
#[test]
fn the_real_runner_runs_nothing_for_a_home_that_is_not_of_the_account() {
    let home = home();
    let runner = SystemRunner::for_environment(|name| home.var(name));
    let call = Call {
        program: PathBuf::from("/usr/bin/true"),
        args: Vec::new(),
    };
    let why = runner.run(&call).unwrap_err();
    assert!(
        why.starts_with("HOME is not the folder of your account"),
        "{why}"
    );
    assert_eq!(runner.allowed(), Err(why));
}

// ── The copy, and what is already there ─────────────────────────────────────

#[test]
fn the_copy_is_the_program_and_for_its_owner_alone() {
    let home = home();
    let program = on(&home, &notes(&home), &Fake::default(), BYTES);
    assert_eq!(fs::read(&program).unwrap(), BYTES);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&program), 0o700);
        assert_eq!(mode(program.parent().unwrap()), 0o700);
    }
}

#[test]
fn another_version_puts_in_its_copy_and_replaces_the_program() {
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    let system = system(Os::Macos, &fake, &home);
    autostart::turn_on(&system, &state, &notes(&home), b"old", "0.0.1").unwrap();
    fake.taken();

    let on = autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION).unwrap();
    assert_eq!(fs::read(on.program).unwrap(), BYTES);
    assert_eq!(copies(&home), [copy_name(VERSION)], "the old copy goes");
    let text = fs::read_to_string(system.entry_file().unwrap()).unwrap();
    assert!(text.contains(&copy_name(VERSION)), "{text}");
    assert_eq!(fake.taken().len(), 3, "enable, bootout and bootstrap again");
    assert_eq!(listed(&state), [notes(&home)]);
}

#[test]
fn an_entry_that_mds_did_not_write_is_left_as_it_is() {
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    let system = system(Os::Macos, &fake, &home);
    let file = system.entry_file().unwrap();
    let elsewhere = entry_text::launchd_plist(&Named {
        program: "/elsewhere/bin/mds-1.0.0",
        state: "/elsewhere",
        version: "1.0.0",
    })
    .unwrap();
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    for other in [elsewhere, "made by a person\n".to_owned()] {
        fs::write(&file, &other).unwrap();
        let error = autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION).unwrap_err();
        assert!(matches!(error, AutostartError::Foreign(_)), "{error}");
        assert!(error.to_string().contains("did not write it"), "{error}");
        assert_eq!(fs::read_to_string(&file).unwrap(), other);
        assert!(listed(&state).is_empty() && copies(&home).is_empty());
    }

    // Our own text with one line that a person added is another text.
    fs::remove_file(&file).unwrap();
    autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION).unwrap();
    let edited = fs::read_to_string(&file).unwrap() + "<!-- mine -->\n";
    fs::write(&file, &edited).unwrap();
    autostart::unlist(&state, &notes(&home)).unwrap();
    fake.taken();
    let torn = autostart::tear_down(&system, &state, VERSION).unwrap();
    assert_eq!(torn.entry, Found::Foreign);
    assert!(fake.taken().is_empty(), "the other entry is not touched");
    assert_eq!(fs::read_to_string(&file).unwrap(), edited);
}

#[test]
fn a_task_of_another_state_folder_is_not_replaced() {
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    *fake.task.lock().unwrap() = Some(format!(
        "<Description>{}</Description>",
        entry_text::task_mark("/elsewhere")
    ));
    let error = autostart::turn_on(
        &system(Os::Windows, &fake, &home),
        &state,
        &notes(&home),
        BYTES,
        VERSION,
    )
    .unwrap_err();
    assert!(matches!(error, AutostartError::Foreign(_)), "{error}");
    assert_eq!(fake.taken(), ["/Query /TN mds-autostart-sam /XML"]);
}

#[cfg(unix)]
#[test]
fn a_folder_that_another_user_can_write_stops_the_start() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = home();
    let state = state(&home);
    let base = root(&home).parent().unwrap().to_owned();
    let mode = |mode| fs::set_permissions(&base, fs::Permissions::from_mode(mode)).unwrap();
    // Linux permits a group of the user alone, which this account can have: the tests of
    // the runtime crate cover that.
    let group = (!cfg!(target_os = "linux")).then_some(0o770);
    for open in group.into_iter().chain([0o707, 0o777]) {
        mode(open);
        let fake = Fake::default();
        let system = system(Os::Macos, &fake, &home);
        let error = autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION).unwrap_err();
        assert!(
            matches!(&error, AutostartError::Writable { folder, .. } if folder == &base),
            "{open:o}: {error}"
        );
        assert!(
            error.to_string().contains("nothing is registered"),
            "{error}"
        );
        assert!(fake.taken().is_empty());
        assert!(listed(&state).is_empty() && copies(&home).is_empty());
        assert!(!system.entry_file().unwrap().exists());
    }
    // Control: closed to the others, it passes.
    mode(0o755);
    on(&home, &notes(&home), &Fake::default(), BYTES);
}

#[cfg(unix)]
#[test]
fn a_link_in_the_place_of_the_state_folder_is_refused() {
    let home = home();
    let real = home.temp.path().join("elsewhere");
    fs::create_dir(&real).unwrap();
    close(&real);
    let base = mds_runtime::state::user_base(|name| home.var(name)).unwrap();
    fs::create_dir_all(&base).unwrap();
    std::os::unix::fs::symlink(&real, base.join("mds")).unwrap();
    assert!(StateFolder::open(|name| home.var(name)).is_err());
    assert_eq!(fs::read_dir(&real).unwrap().count(), 0);
}

#[test]
fn a_damaged_list_stops_each_change_and_stays_as_it_is() {
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    on(&home, &notes(&home), &fake, BYTES);
    fake.taken();
    let list = root(&home).join("autostart").join("folders.json");
    let system = system(Os::Macos, &fake, &home);
    for text in ["", "{", "{\"version\":2,\"folders\":[]}", "[]"] {
        fs::write(&list, text).unwrap();
        let two = folder(&home, "two", "B");
        let damaged = |error: AutostartError| {
            assert!(
                matches!(error, AutostartError::Damaged(_)),
                "{text:?}: {error}"
            );
        };
        damaged(autostart::listed(&state).unwrap_err());
        damaged(autostart::turn_on(&system, &state, &two, BYTES, VERSION).unwrap_err());
        damaged(autostart::unlist(&state, &notes(&home)).unwrap_err());
        damaged(autostart::tear_down(&system, &state, VERSION).unwrap_err());
        assert_eq!(fs::read_to_string(&list).unwrap(), text);
        assert!(fake.taken().is_empty());
        assert!(system.entry_file().unwrap().exists());
    }
}

/// The text of the list is good here; what says it is damaged is the file.
#[test]
fn a_list_that_is_too_large_or_open_to_another_user_is_not_used() {
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    on(&home, &notes(&home), &fake, BYTES);
    let list = root(&home).join("autostart").join("folders.json");
    let good = fs::read_to_string(&list).unwrap();
    let refused = || {
        let error = autostart::listed(&state).unwrap_err();
        assert!(matches!(error, AutostartError::Damaged(_)), "{error}");
    };

    fs::write(&list, format!("{good}{}", " ".repeat(2 << 20))).unwrap();
    refused();

    fs::write(&list, &good).unwrap();
    assert_eq!(autostart::listed(&state).unwrap().len(), 1);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&list, fs::Permissions::from_mode(0o666)).unwrap();
        refused();
    }
}

// ── The program that the entry starts ───────────────────────────────────────

/// The program of the built `mds`.
fn program() -> Vec<u8> {
    fs::read(common::mds_bin().get_program()).unwrap()
}

/// A run of `mds` whose variables of the system are those of the home.
fn hermetic(home: &Home, mut command: Command) -> Command {
    command
        .env("XDG_CONFIG_HOME", home.temp.path().join("home/config"))
        .env("MDS_TEST_NO_SYSTEM_PROGRAMS", "1");
    command
}

fn mds(home: &Home, args: &[&str]) -> Command {
    hermetic(home, home.mds(args))
}

/// The program `copy` as the entry starts it.
fn entry_run(home: &Home, copy: &Path) -> Run {
    let mut command = Command::new(copy);
    command
        .arg(entry_text::COMMAND)
        .arg(root(home))
        .current_dir(home.temp.path());
    for name in ["HOME", "XDG_STATE_HOME", "LOCALAPPDATA"] {
        command.env(name, home.var(name).unwrap());
    }
    Run::start(hermetic(home, command))
}

#[test]
fn the_program_of_the_entry_runs_each_folder_of_the_list_and_follows_it() {
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    let two = folder(&home, "two", "B");
    let broken = folder(&home, "broken", "X");
    let program = program();
    on(&home, &notes(&home), &fake, &program);
    on(&home, &broken, &fake, &program);
    let copy = on(&home, &two, &fake, &program);
    fs::remove_dir_all(&broken).unwrap();

    let run = entry_run(&home, &copy);
    until("notes is live", || page(&notes(&home)).contains('A'));
    until("two is live", || page(&two).contains('B'));
    until("the broken folder has its reason", || {
        autostart::last_failure(&state, &broken).is_some()
    });
    assert!(autostart::last_failure(&state, &notes(&home)).is_none());

    // A folder that is added while it runs, with no new start.
    let three = folder(&home, "three", "C");
    on(&home, &three, &fake, &program);
    until("three is live", || page(&three).contains('C'));

    // A folder that is removed gets its stop texts; the others stay.
    autostart::unlist(&state, &two).unwrap();
    until("two has its stop text", || page(&two).contains(STOPPED));
    assert!(!page(&notes(&home)).contains(STOPPED));

    #[cfg(unix)]
    {
        run.signal(libc::SIGTERM);
        let (code, text) = run.finish();
        assert_eq!(code, Some(0), "{text}");
        assert!(
            page(&notes(&home)).contains(STOPPED),
            "{}",
            page(&notes(&home))
        );
        assert!(page(&three).contains(STOPPED), "{}", page(&three));
    }
    #[cfg(not(unix))]
    drop(run);
}

#[test]
fn the_program_of_the_entry_takes_only_the_state_folder_that_holds_it() {
    let home = home();
    on(&home, &notes(&home), &Fake::default(), &program());
    // The built program is no copy of the state folder.
    let mut command = mds(&home, &[entry_text::COMMAND]);
    command.arg(root(&home));
    let (code, text) = run(command);
    assert_eq!(code, Some(2), "{text}");
    assert!(
        text.contains("is not the copy that the state folder holds"),
        "{text}"
    );
    assert!(page(&notes(&home)).is_empty(), "no page was made");
}

// ── The commands ────────────────────────────────────────────────────────────

/// What `--autostart` says where the real runner may not change the system.
const NOT_HERE: &str = if cfg!(windows) {
    "the start by itself is not possible here: LOCALAPPDATA is not the folder of your account"
} else {
    "the start by itself is not possible here: HOME is not the folder of your account"
};

/// The files of an entry, of a copy and of the list below the home.
fn traces(home: &Home) -> Vec<PathBuf> {
    home.files()
        .into_keys()
        .filter(|path| {
            let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
            name == "bin"
                || name == "folders.json"
                || name == "task.xml"
                || name.ends_with(".plist")
                || name.ends_with(".service")
        })
        .collect()
}

#[test]
fn autostart_with_a_list_of_addresses_is_wrong_use() {
    let home = home();
    let (code, text) = run(mds(
        &home,
        &[
            "start",
            "notes",
            "--autostart",
            "--allow-net",
            "example.org",
        ],
    ));
    assert_eq!(code, Some(2), "{text}");
    assert!(text.contains("--allow-net"), "{text}");
    assert!(text.contains("cannot be used with"), "{text}");
    assert!(page(&notes(&home)).is_empty());
}

#[cfg(debug_assertions)]
#[test]
fn autostart_where_the_system_may_not_change_registers_nothing() {
    let home = home();
    let (code, text) = run(mds(&home, &["start", "notes", "--autostart"]));
    assert_eq!(code, Some(2), "{text}");
    assert!(text.contains(NOT_HERE), "{text}");
    assert!(text.contains("`mds start notes`"), "{text}");
    assert_eq!(traces(&home), Vec::<PathBuf>::new());
    assert!(page(&notes(&home)).is_empty());
}

#[cfg(debug_assertions)]
#[test]
fn a_window_keeps_the_folder_so_autostart_says_stop_it_first() {
    let home = home();
    let window = started(&home);
    let before = home.page("plain");
    let (code, text) = run(mds(&home, &["start", "notes", "--autostart"]));
    assert_eq!(code, Some(2), "{text}");
    assert!(text.contains("Stop that window first"), "{text}");
    assert!(text.contains("Nothing is changed."), "{text}");
    assert_eq!(traces(&home), Vec::<PathBuf>::new());
    assert_eq!(home.page("plain"), before);
    stopped(&home, window);
}

const HINT: &str =
    "To start it by itself after you restart the computer: mds start notes --autostart";

#[test]
fn a_start_in_a_window_leaves_no_entry_and_no_copy_and_names_the_flag() {
    let home = home();
    let start = started(&home);
    start.wait(HINT);
    assert!(
        start.text().ends_with(&format!("{HINT}\n")),
        "{}",
        start.text()
    );
    stopped(&home, start);
    assert_eq!(traces(&home), Vec::<PathBuf>::new());
}

#[test]
fn a_quiet_start_and_a_start_with_a_list_name_no_flag() {
    for args in [
        &["start", "notes", "--quiet"][..],
        &["start", "notes", "--allow-net", "example.org"][..],
    ] {
        let home = home();
        let start = Run::start(mds(&home, args));
        until("the page is live", || page(&notes(&home)).contains('A'));
        stopped(&home, start);
        let (_, text) = run(mds(&home, &["status", "notes"]));
        assert!(!text.contains("--autostart"), "{args:?}: {text}");
    }
    let home = home();
    let start = Run::start(mds(
        &home,
        &["start", "notes", "--allow-net", "example.org"],
    ));
    start.wait("Ctrl-C stops it");
    assert!(!start.text().contains("--autostart"), "{}", start.text());
}

#[test]
fn autostart_on_a_folder_that_starts_by_itself_says_so() {
    let home = home();
    let copy = on(&home, &notes(&home), &Fake::default(), &program());
    let entry_program = entry_run(&home, &copy);
    until("notes is live", || page(&notes(&home)).contains('A'));

    let (code, text) = run(mds(&home, &["start", "notes", "--autostart"]));
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        text,
        "notes starts by itself after you restart the computer already. Nothing is changed.\n"
    );

    // A second start in a window names the owner and changes nothing.
    let (code, text) = run(mds(&home, &["start", "notes"]));
    assert_eq!(code, Some(2), "{text}");
    assert!(text.contains("the autostart"), "{text}");

    let (code, out, errors) = outputs(mds(&home, &["status", "notes"]));
    assert_eq!(code, Some(0), "{errors}");
    assert!(
        out.contains("is kept by the program that starts by itself (process "),
        "{out}"
    );
    assert!(
        out.contains("It starts by itself after you restart the computer."),
        "{out}"
    );
    drop(entry_program);
}

#[test]
fn status_says_which_folders_start_by_themselves_and_why_one_failed() {
    let home = home();
    let state = state(&home);
    let two = folder(&home, "two", "B");
    on(&home, &notes(&home), &Fake::default(), BYTES);
    for folder in [&notes(&home), &two] {
        state.live(folder).unwrap();
    }
    autostart::record_failure(&state, &two, "the folder can not be written\u{1b}").unwrap();

    let (code, out, errors) = outputs(mds(&home, &["status"]));
    assert_eq!(code, Some(0), "{errors}");
    let line = |name: &str| {
        let end = format!("{}{name}:", std::path::MAIN_SEPARATOR);
        out.lines()
            .find(|line| line.contains(&end))
            .unwrap_or_else(|| panic!("no line of {name}:\n{out}"))
            .to_owned()
    };
    assert!(line("notes").contains("It starts by itself"), "{out}");
    assert!(!line("notes").contains("failed"), "{out}");
    assert!(!line("two").contains("It starts by itself"), "{out}");
    assert!(
        line("two").contains("The last start by itself failed: the folder can not be written"),
        "{out}"
    );
    assert!(!out.contains('\u{1b}'), "{out:?}");

    let (_, out, _) = outputs(mds(&home, &["status", "two"]));
    assert!(out.contains("The last start by itself failed:"), "{out}");
}

#[test]
fn stop_turns_it_off_with_no_program_and_the_last_folder_takes_the_copy() {
    let home = home();
    let state = state(&home);
    let two = folder(&home, "two", "B");
    on(&home, &notes(&home), &Fake::default(), BYTES);
    on(&home, &two, &Fake::default(), BYTES);
    for folder in [&notes(&home), &two] {
        state.live(folder).unwrap();
    }

    let (code, text) = run(mds(&home, &["stop", "notes"]));
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        text,
        "No program keeps notes. It does not start by itself any more.\n"
    );
    assert_eq!(listed(&state), std::slice::from_ref(&two));
    assert_eq!(copies(&home), [copy_name(VERSION)]);

    // A folder that is gone can be turned off too.
    fs::remove_dir_all(&two).unwrap();
    let (code, text) = run(mds(&home, &["stop", "two"]));
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains("It does not start by itself any more."),
        "{text}"
    );
    assert!(listed(&state).is_empty());
    assert!(copies(&home).is_empty(), "{:?}", copies(&home));

    // Control: a folder that is gone and in no list is still no folder.
    let (code, text) = run(mds(&home, &["stop", "two"]));
    assert_eq!(code, Some(2), "{text}");
    assert!(text.contains("no folder at two"), "{text}");
}

/// Turn the start by itself on for `gone/notes`, whose parent a test then takes away, and
/// for `kept/notes`, which has the same last name and stays on.
fn two_folders_named_notes(home: &Home) -> (PathBuf, PathBuf) {
    let state = state(home);
    let gone = folder(home, "gone/notes", "B");
    let kept = folder(home, "kept/notes", "C");
    for folder in [&gone, &kept] {
        on(home, folder, &Fake::default(), BYTES);
        state.live(folder).unwrap();
    }
    (gone, kept)
}

/// `mds stop typed` turns one folder off and leaves `kept` on.
#[track_caller]
fn turns_off(home: &Home, typed: &str, kept: &Path) {
    let (code, text) = run(mds(home, &["stop", typed]));
    assert_eq!(code, Some(0), "{typed}: {text}");
    assert!(
        text.contains("It does not start by itself any more."),
        "{text}"
    );
    assert_eq!(listed(&state(home)), [kept.to_owned()], "{typed}");
}

#[test]
fn stop_turns_off_a_folder_whose_parent_is_renamed() {
    let home = home();
    let (gone, kept) = two_folders_named_notes(&home);
    let parent = gone.parent().unwrap();
    fs::rename(parent, parent.with_file_name("renamed")).unwrap();

    turns_off(&home, "gone/notes", &kept);

    // Control: a path that is in no list is still no folder.
    let (code, text) = run(mds(&home, &["stop", "gone/notes"]));
    assert_eq!(code, Some(2), "{text}");
    assert!(text.contains("no folder at gone/notes"), "{text}");
}

#[cfg(unix)]
#[test]
fn stop_resolves_the_folder_above_that_is_still_there() {
    let home = home();
    let (gone, kept) = two_folders_named_notes(&home);
    let link = home.temp.path().join("link");
    std::os::unix::fs::symlink(home.temp.path(), &link).unwrap();
    fs::remove_dir_all(gone.parent().unwrap()).unwrap();

    turns_off(&home, link.join("gone/notes").to_str().unwrap(), &kept);
}

/// The folder above leads to another place now, so the resolved path is in no list.
#[cfg(unix)]
#[test]
fn stop_takes_the_path_of_the_list_when_the_folder_above_leads_elsewhere() {
    let home = home();
    let (gone, kept) = two_folders_named_notes(&home);
    let parent = gone.parent().unwrap();
    let other = parent.with_file_name("other");
    fs::create_dir(&other).unwrap();
    fs::remove_dir_all(parent).unwrap();
    std::os::unix::fs::symlink(&other, parent).unwrap();

    turns_off(&home, gone.to_str().unwrap(), &kept);
}

#[test]
fn stop_takes_the_path_as_status_prints_it() {
    let home = home();
    let (gone, kept) = two_folders_named_notes(&home);
    let parent = gone.parent().unwrap();
    fs::rename(parent, parent.with_file_name("renamed")).unwrap();

    let (code, out, errors) = outputs(mds(&home, &["status"]));
    assert_eq!(code, Some(0), "{errors}");
    let printed = out
        .lines()
        .find_map(|line| {
            line.split_once(": the folder is gone")
                .map(|(path, _)| path)
        })
        .unwrap_or_else(|| panic!("no folder that is gone:\n{out}"));

    turns_off(&home, printed, &kept);
}

#[test]
fn stop_ends_the_folder_of_the_program_and_leaves_the_others() {
    let home = home();
    let state = state(&home);
    let two = folder(&home, "two", "B");
    let program = program();
    on(&home, &notes(&home), &Fake::default(), &program);
    let copy = on(&home, &two, &Fake::default(), &program);
    let entry_program = entry_run(&home, &copy);
    until("both are live", || {
        page(&notes(&home)).contains('A') && page(&two).contains('B')
    });

    let (code, text) = run(mds(&home, &["stop", "notes"]));
    assert_eq!(code, Some(0), "{text}");
    assert_eq!(
        text,
        "Stopped. No program keeps notes now. It does not start by itself any more.\n"
    );
    assert!(page(&notes(&home)).contains(STOPPED));
    assert!(!page(&two).contains(STOPPED));
    assert_eq!(listed(&state), std::slice::from_ref(&two));
    drop(entry_program);
}

#[test]
fn the_help_names_the_flag_and_not_the_hidden_command() {
    let home = home();
    let (code, out, _) = outputs(mds(&home, &["start", "--help"]));
    assert_eq!(code, Some(0));
    assert!(out.contains("--autostart"), "{out}");
    assert!(out.contains("after you restart the computer"), "{out}");
    let (_, all, _) = outputs(mds(&home, &["--help"]));
    assert!(!all.contains(entry_text::COMMAND), "{all}");
    for text in [out, all] {
        let text = text.to_lowercase();
        assert!(
            !text.contains("login") && !text.contains("service"),
            "{text}"
        );
    }
}

// ── With the real programs of the system ────────────────────────────────────

/// How long the system can take to start the program again: the Windows task looks each
/// minute.
const AGAIN: Duration = Duration::from_secs(180);

fn wait_for<T>(what: &str, mut found: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + AGAIN;
    loop {
        if let Some(value) = found() {
            return value;
        }
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The process of the folder now, when the program that starts by itself holds it.
fn autostart_process(folder: &Path) -> Option<u32> {
    let state = StateFolder::look(|name| std::env::var_os(name)).ok()??;
    let owner = state.recorded(folder).ok()??.owner_now().ok()??;
    (owner.starter == mds_runtime::state::Starter::Autostart).then_some(owner.pid)
}

/// Whether the process `pid` runs.
fn runs(pid: u32) -> bool {
    let command = if cfg!(windows) {
        let mut command = Command::new("tasklist");
        command.args(["/FI", &format!("PID eq {pid}"), "/NH"]);
        command
    } else {
        let mut command = Command::new("ps");
        command.args(["-o", "pid=", "-p", &pid.to_string()]);
        command
    };
    let (_, out, _) = outputs(command);
    out.split_whitespace().any(|word| word == pid.to_string())
}

fn kill(pid: u32) {
    let command = if cfg!(windows) {
        let mut command = Command::new("taskkill");
        command.args(["/F", "/PID", &pid.to_string()]);
        command
    } else {
        let mut command = Command::new("/bin/kill");
        command.args(["-KILL", &pid.to_string()]);
        command
    };
    let (code, out, errors) = outputs(command);
    assert_eq!(code, Some(0), "{out}{errors}");
}

/// Turns the start off again, also after a failure.
struct Off(PathBuf);

impl Drop for Off {
    fn drop(&mut self) {
        // A test that passed turned it off; a failure here must not hide the first one.
        let _ = common::mds_bin()
            .args([OsStr::new("stop"), self.0.as_os_str()])
            .status();
    }
}

#[test]
#[ignore = "registers a start by itself with the system: only on a runner of GitHub"]
fn the_system_starts_the_folder_again_after_a_kill_from_the_copy_alone() {
    assert_eq!(
        std::env::var("GITHUB_ACTIONS").as_deref(),
        Ok("true"),
        "only on a runner of GitHub: this test changes what the computer starts"
    );
    let temp = tempfile::tempdir().unwrap();
    let notes = temp.path().join("notes");
    let installed = temp.path().join("install");
    fs::create_dir_all(notes.join("_templates")).unwrap();
    fs::create_dir(&installed).unwrap();
    fs::write(notes.join("_templates/plain.mds"), "A\n").unwrap();
    let notes = fs::canonicalize(&notes).unwrap();
    let mds = installed.join(if cfg!(windows) { "mds.exe" } else { "mds" });
    fs::copy(common::mds_bin().get_program(), &mds).unwrap();
    let off = Off(notes.clone());

    let mut start = Command::new(&mds);
    start.arg("start").arg(&notes).arg("--autostart");
    let (code, out, errors) = outputs(start);
    assert_eq!(code, Some(0), "{out}{errors}");
    assert!(errors.contains("1 page is live"), "{errors}");
    assert!(page(&notes).contains('A'));
    let first = autostart_process(&notes).expect("the program of the entry holds the folder");

    // Only the copy is left.
    fs::remove_dir_all(&installed).unwrap();
    kill(first);
    let again = wait_for("the system did not start the program again", || {
        autostart_process(&notes).filter(|pid| *pid != first)
    });
    wait_for("the page is not live again", || {
        let text = page(&notes);
        (text.contains('A') && !text.contains(STOPPED)).then_some(())
    });
    #[cfg(target_os = "linux")]
    {
        let program = fs::read_link(format!("/proc/{again}/exe")).unwrap();
        assert!(program.ends_with(Path::new("mds/bin").join(copy_name(VERSION))));
    }
    #[cfg(target_os = "macos")]
    {
        let mut ps = Command::new("ps");
        ps.args(["-o", "comm=", "-p", &again.to_string()]);
        let (_, program, _) = outputs(ps);
        assert!(
            program
                .trim()
                .ends_with(&format!("mds/bin/{}", copy_name(VERSION))),
            "{program}"
        );
    }

    let mut stop = common::mds_bin();
    stop.arg("stop").arg(&notes);
    let (code, out, errors) = outputs(stop);
    assert_eq!(code, Some(0), "{out}{errors}");
    assert!(errors.contains("does not start by itself"), "{errors}");
    wait_for("a process is left", || (!runs(again)).then_some(()));
    assert!(autostart_process(&notes).is_none());

    let runner = SystemRunner::for_environment(|name| std::env::var_os(name));
    let system = System::of_this_computer(&runner, |name| std::env::var_os(name)).unwrap();
    match system.entry_file() {
        Some(entry) => assert!(!entry.exists(), "the entry is left: {entry:?}"),
        None => {
            let query = Call {
                program: system.tool.clone(),
                args: ["/Query", "/TN", &system.task_name()]
                    .map(Into::into)
                    .to_vec(),
            };
            assert!(!runner.run(&query).unwrap().ok, "the task is left");
        }
    }
    let base = mds_runtime::state::user_base(|name| std::env::var_os(name)).unwrap();
    let left: Vec<_> = fs::read_dir(base.join("mds/bin"))
        .map(|entries| entries.map(|entry| entry.unwrap().file_name()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "a copy is left: {left:?}");
    drop(off);
}
