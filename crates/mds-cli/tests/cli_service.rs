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
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use live_support::{outputs, run, started, stopped, until, Home, Run};
use mds_runtime::autostart::entry_text::{self, Named};
use mds_runtime::autostart::{
    self, After, AutostartError, Call, Found, Listed, Os, Ran, Runner, System, SystemRunner,
};
use mds_runtime::state::{Starter, StateFolder};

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
    /// The look at the one task is refused, also while the task is there.
    unseen: bool,
    /// What the list of all tasks prints; `None`: another task, and the one of this fake.
    list: Option<Vec<u8>>,
    refused: bool,
    /// Words that are refused for so many calls, and then pass.
    first: Mutex<Vec<(&'static str, u32)>>,
    /// A file whose text is kept at each call, in `seen`.
    watched: Option<PathBuf>,
    seen: Mutex<Vec<String>>,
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

    /// Refuse the next `times` calls of `word` too.
    fn for_a_while(self, word: &'static str, times: u32) -> Self {
        self.first.lock().unwrap().push((word, times));
        self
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
        self.allowed()?;
        let args: Vec<String> = call
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        self.calls.lock().unwrap().push(args.join(" "));
        if let Some(file) = &self.watched {
            let text = fs::read_to_string(file).unwrap_or_default();
            self.seen.lock().unwrap().push(text);
        }
        let named = |word: &str| args.iter().take(2).any(|arg| arg == word);
        let counted = self
            .first
            .lock()
            .unwrap()
            .iter_mut()
            .find(|(word, left)| *left > 0 && named(word))
            .map(|(_, left)| *left -= 1)
            .is_some();
        let fails = counted || self.failing.iter().any(|word| named(word));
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
            Some("/Query") if args[1] == "/FO" => {
                if ran.ok {
                    let ours = task.as_ref().map_or("", |_| LISTED_TASK);
                    let listed = format!("{LISTED_OTHER}{ours}").into_bytes();
                    ran.out = self.list.clone().unwrap_or(listed);
                }
            }
            Some("/Query") if self.unseen => {
                ran.ok = false;
                ran.err = b"ERROR: Access is denied.\r\n".to_vec();
            }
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

/// The link that `systemctl --user enable` makes beside the unit and `disable` removes.
fn wanted(system: &System<'_>) -> PathBuf {
    system
        .entries
        .join("default.target.wants")
        .join(entry_text::UNIT)
}

/// Make that link, as the real `systemctl` does and the fake does not.
fn enable_link(system: &System<'_>) {
    let link = wanted(system);
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("../mds-autostart.service", link).unwrap();
}

/// Turn the start by itself on, with the entry where a command of a test looks for it. The
/// result is the copy of the program.
fn on_here(home: &Home, folder: &Path, program: &[u8]) -> PathBuf {
    let fake = Fake::default();
    let system = here(&fake, home);
    let turned = autostart::turn_on(&system, &state(home), folder, program, VERSION).unwrap();
    if system.os == Os::Linux {
        enable_link(&system);
    }
    turned.program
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
                LIST.to_owned(),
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
            Os::Macos => vec![format!("enable {AGENT}"), format!("print {AGENT}")],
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

// ── A start that the system refuses ─────────────────────────────────────────

/// Hold `folder` as the program of the entry does, until a request to stop comes or the
/// result is dropped.
fn kept_by_the_program(state: &StateFolder, folder: &Path) -> mpsc::Sender<()> {
    let live = state.live(folder).unwrap();
    let lock = live.claim(Starter::Autostart).unwrap();
    let (held, freed) = mpsc::channel();
    std::thread::spawn(move || {
        let owner = lock.owner();
        while !live.stop_asked(&owner)
            && freed.recv_timeout(Duration::from_millis(10)) == Err(RecvTimeoutError::Timeout)
        {
        }
        drop(lock);
    });
    held
}

/// Whether a program that starts by itself holds `folder` now.
fn held(state: &StateFolder, folder: &Path) -> bool {
    let live = state.recorded(folder).unwrap().unwrap();
    live.owner_now()
        .unwrap()
        .is_some_and(|owner| owner.starter == Starter::Autostart)
}

/// The folders that an earlier version of mds turned on.
fn earlier_version(home: &Home, os: Os, fake: &Fake) -> [PathBuf; 2] {
    let two = folder(home, "two", "B");
    let folders = [notes(home), two];
    for one in &folders {
        autostart::turn_on(&system(os, fake, home), &state(home), one, b"old", "0.0.1").unwrap();
    }
    fake.taken();
    folders
}

/// A fake that refuses the start of a new entry one time: on macOS each try of it, with no
/// old agent that still ends.
fn refusing_one_start(os: Os, fake: &Fake) -> Fake {
    match os {
        Os::Macos => fake.refusing(&["print"]).for_a_while("bootstrap", 10),
        Os::Linux => fake.refusing(&[]).for_a_while("restart", 1),
        Os::Windows => fake.refusing(&[]).for_a_while("/Create", 1),
    }
}

/// The words that refuse each start of an entry.
fn each_start(os: Os) -> &'static [&'static str] {
    match os {
        Os::Macos => &["bootstrap", "print"],
        Os::Linux => &["restart"],
        Os::Windows => &["/Create"],
    }
}

/// The calls that load an entry whose text is new.
fn load_of_new(home: &Home, system: &System<'_>) -> Vec<String> {
    let entry = entry_at(home, system);
    match system.os {
        Os::Macos => vec![
            format!("enable {AGENT}"),
            format!("bootout {AGENT}"),
            format!("bootstrap gui/501 {}", entry.display()),
        ],
        Os::Linux => [
            "--user daemon-reload",
            "--user enable mds-autostart.service",
            "--user restart mds-autostart.service",
        ]
        .map(str::to_owned)
        .to_vec(),
        Os::Windows => {
            // The call has the path as the run made it, with no link resolved.
            let base = mds_runtime::state::user_base(|name| home.var(name)).unwrap();
            let task = base.join("mds").join("autostart").join("task.xml");
            vec![
                "/End /TN mds-autostart-sam".to_owned(),
                format!("/Create /TN mds-autostart-sam /XML {} /F", task.display()),
                "/Run /TN mds-autostart-sam".to_owned(),
            ]
        }
    }
}

/// Each path of the list, with a mark that is higher than the one of `before`.
#[track_caller]
fn each_marked_again(before: &[Listed], state: &StateFolder) {
    let after = autostart::listed(state).unwrap();
    assert_eq!(before.len(), after.len(), "{after:?}");
    for (before, after) in before.iter().zip(&after) {
        assert_eq!(before.path, after.path);
        assert!(after.added > before.added, "{before:?} {after:?}");
    }
}

#[test]
fn a_refused_start_after_an_update_puts_the_earlier_entry_back() {
    for os in systems() {
        let home = home();
        let state = state(&home);
        let fake = Fake::default();
        let good = system(os, &fake, &home);
        let [notes, two] = earlier_version(&home, os, &fake);
        let entry = entry_at(&home, &good);
        let earlier = fs::read(&entry).unwrap();
        let before = autostart::listed(&state).unwrap();
        let _held = [&notes, &two].map(|one| kept_by_the_program(&state, one));

        let refusing = refusing_one_start(os, &fake);
        let system = system(os, &refusing, &home);
        let error = autostart::turn_on(&system, &state, &notes, BYTES, VERSION).unwrap_err();

        assert!(
            matches!(
                &error,
                AutostartError::Refused {
                    after: After::Restored,
                    ..
                }
            ),
            "{os:?}: {error:?}"
        );
        assert!(error.to_string().contains("failed: refused"), "{error}");
        assert_eq!(fs::read(&entry).unwrap(), earlier, "{os:?}");
        each_marked_again(&before, &state);
        assert!(copies(&home).contains(&copy_name("0.0.1")), "{os:?}");
        assert!(
            refusing.taken().ends_with(&load_of_new(&home, &system)),
            "{os:?}: the earlier entry is loaded again"
        );
    }
}

#[test]
fn a_start_that_is_refused_each_time_names_the_folders_that_stopped() {
    for os in systems() {
        let home = home();
        let state = state(&home);
        let fake = Fake::default();
        let [notes, two] = earlier_version(&home, os, &fake);
        // A folder of the list that the program did not keep is not named.
        let three = folder(&home, "three", "C");
        autostart::turn_on(&system(os, &fake, &home), &state, &three, b"old", "0.0.1").unwrap();
        state.live(&three).unwrap();
        let entry = entry_at(&home, &system(os, &fake, &home));
        let earlier = fs::read(&entry).unwrap();
        let before = autostart::listed(&state).unwrap();
        let _held = [&notes, &two].map(|one| kept_by_the_program(&state, one));

        let refusing = fake.refusing(each_start(os));
        let error = autostart::turn_on(
            &system(os, &refusing, &home),
            &state,
            &notes,
            BYTES,
            VERSION,
        )
        .unwrap_err();

        let AutostartError::Refused { after, .. } = error else {
            panic!("{os:?}: {error:?}");
        };
        assert_eq!(after, After::Stopped(vec![notes, two]), "{os:?}");
        assert_eq!(fs::read(&entry).unwrap(), earlier, "{os:?}");
        each_marked_again(&before, &state);
        assert!(copies(&home).contains(&copy_name("0.0.1")), "{os:?}");
    }
}

#[test]
fn a_refused_update_of_the_only_folder_keeps_it_in_the_list() {
    for os in systems() {
        let home = home();
        let state = state(&home);
        let fake = Fake::default();
        let old = system(os, &fake, &home);
        autostart::turn_on(&old, &state, &notes(&home), b"old", "0.0.1").unwrap();
        let _held = kept_by_the_program(&state, &notes(&home));

        let refusing = fake.refusing(each_start(os));
        let system = system(os, &refusing, &home);
        autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION).unwrap_err();

        assert_eq!(listed(&state), [notes(&home)], "{os:?}");
        assert!(entry_at(&home, &system).exists(), "{os:?}");
        assert!(copies(&home).contains(&copy_name("0.0.1")), "{os:?}");
    }
}

/// With no earlier text, the copy of the task must not say that the task is current.
#[test]
fn a_task_with_no_earlier_copy_is_made_again_at_the_next_start() {
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    let good = system(Os::Windows, &fake, &home);
    autostart::turn_on(&good, &state, &notes(&home), b"old", "0.0.1").unwrap();
    let record = entry_at(&home, &good);
    fs::remove_file(&record).unwrap();
    let _held = kept_by_the_program(&state, &notes(&home));

    let refusing = fake.refusing(&["/Create"]);
    let system_that_refuses = system(Os::Windows, &refusing, &home);
    let error = autostart::turn_on(&system_that_refuses, &state, &notes(&home), BYTES, VERSION)
        .unwrap_err();
    assert!(
        matches!(&error, AutostartError::Refused { after: After::Stopped(stopped), .. }
            if stopped == &[notes(&home)]),
        "{error:?}"
    );
    assert_eq!(fs::read(&record).unwrap(), b"");

    fake.taken();
    autostart::turn_on(&good, &state, &notes(&home), BYTES, VERSION).unwrap();
    assert!(
        fake.taken().iter().any(|call| call.starts_with("/Create")),
        "the task is made again"
    );
}

#[test]
fn a_refused_second_folder_changes_nothing_for_the_first() {
    for os in systems() {
        let home = home();
        let state = state(&home);
        let fake = Fake::default();
        let good = system(os, &fake, &home);
        autostart::turn_on(&good, &state, &notes(&home), BYTES, VERSION).unwrap();
        let entry = entry_at(&home, &good);
        let written = fs::read(&entry).unwrap();
        let before = autostart::listed(&state).unwrap();
        let _held = kept_by_the_program(&state, &notes(&home));
        let two = folder(&home, "two", "B");

        let refusing = fake.refusing(match os {
            Os::Macos => &["bootstrap", "print"],
            Os::Linux => &["start"],
            Os::Windows => &["/Run"],
        });
        let error = autostart::turn_on(&system(os, &refusing, &home), &state, &two, BYTES, VERSION)
            .unwrap_err();

        assert!(
            matches!(&error, AutostartError::Refused { after: After::Stopped(stopped), .. }
                if stopped.is_empty()),
            "{os:?}: {error:?}"
        );
        assert_eq!(autostart::listed(&state).unwrap(), before, "{os:?}");
        assert_eq!(fs::read(&entry).unwrap(), written, "{os:?}");
        assert_eq!(copies(&home), [copy_name(VERSION)], "{os:?}");
        assert!(held(&state, &notes(&home)), "{os:?}: it was asked to stop");
    }
}

/// launchd refuses a load while the old agent still ends, which can take 20 seconds.
#[test]
fn the_start_goes_on_while_the_old_agent_still_ends_and_no_longer() {
    let loads = |fake: Fake| {
        let home = home();
        let turned = autostart::turn_on(
            &system(Os::Macos, &fake, &home),
            &state(&home),
            &notes(&home),
            BYTES,
            VERSION,
        );
        let calls = fake.taken();
        let loads = calls.iter().filter(|call| call.starts_with("bootstrap "));
        (turned.is_ok(), loads.count())
    };
    // `print` finds the old agent: each pause is half a second, so 30 are 15 seconds.
    let ends_late = Fake::default().for_a_while("bootstrap", 30);
    assert_eq!(loads(ends_late), (true, 31));
    let never_ends = Fake {
        failing: vec!["bootstrap"],
        ..Fake::default()
    };
    assert_eq!(loads(never_ends), (false, 51), "25 seconds of pauses");
    let gone = Fake {
        failing: vec!["bootstrap", "print"],
        ..Fake::default()
    };
    assert_eq!(loads(gone), (false, 10));
}

/// The old program still runs: it starts the folders again that were stopped for the new
/// one.
#[test]
fn a_refused_update_leaves_the_running_program_and_its_page_live_again() {
    let home = home();
    let state = state(&home);
    let program = program();
    let fake = Fake::default();
    let good = system(Os::Macos, &fake, &home);
    let old = autostart::turn_on(&good, &state, &notes(&home), &program, "0.0.1").unwrap();
    let entry_program = entry_run(&home, &old.program);
    until("notes is live", || page(&notes(&home)).contains('A'));

    let two = folder(&home, "two", "B");
    let refusing = Fake {
        watched: Some(notes(&home).join("plain.md")),
        ..refusing_one_start(Os::Macos, &fake)
    };
    let system = system(Os::Macos, &refusing, &home);
    let error = autostart::turn_on(&system, &state, &two, &program, VERSION).unwrap_err();

    assert!(
        matches!(
            &error,
            AutostartError::Refused {
                after: After::Restored,
                ..
            }
        ),
        "{error:?}"
    );
    let seen = refusing.seen.lock().unwrap().first().cloned().unwrap();
    assert!(seen.contains(STOPPED), "the folder was stopped: {seen}");
    until("notes is live again", || {
        let text = page(&notes(&home));
        text.contains('A') && !text.contains(STOPPED)
    });
    drop(entry_program);
}

#[test]
fn a_task_that_is_gone_while_its_program_runs_is_not_made_beside_it() {
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    let system = system(Os::Windows, &fake, &home);
    autostart::turn_on(&system, &state, &notes(&home), b"old", "0.0.1").unwrap();
    let before = autostart::listed(&state).unwrap();
    let record = fs::read(entry_at(&home, &system)).unwrap();
    *fake.task.lock().unwrap() = None;
    let two = folder(&home, "two", "B");
    let running = kept_by_the_program(&state, &notes(&home));
    fake.taken();

    let error = autostart::turn_on(&system, &state, &two, BYTES, VERSION).unwrap_err();
    assert!(matches!(error, AutostartError::TaskGone), "{error:?}");
    assert!(error.to_string().contains("Sign out of Windows"), "{error}");
    assert_eq!(fake.taken(), [QUERY, LIST]);
    assert_eq!(autostart::listed(&state).unwrap(), before);
    assert_eq!(fs::read(entry_at(&home, &system)).unwrap(), record);
    assert_eq!(copies(&home), [copy_name("0.0.1")]);

    // Control: with no program that runs, the task is made.
    drop(running);
    until("notes is free", || !held(&state, &notes(&home)));
    autostart::turn_on(&system, &state, &two, BYTES, VERSION).unwrap();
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

// ── A folder that starts by itself already, and its entry ───────────────────

/// The calls that switch an entry with the same text on again.
fn load_of_current(os: Os) -> Vec<String> {
    match os {
        Os::Macos => vec![format!("enable {AGENT}"), format!("print {AGENT}")],
        Os::Linux => [
            "--user show-environment",
            "--user enable mds-autostart.service",
            "--user start mds-autostart.service",
        ]
        .map(str::to_owned)
        .to_vec(),
        Os::Windows => vec![QUERY.to_owned(), "/Run /TN mds-autostart-sam".to_owned()],
    }
}

/// The calls that look whether the entry can be switched on, and no more.
fn look_of_current(os: Os) -> Vec<String> {
    match os {
        Os::Macos => Vec::new(),
        Os::Linux => vec!["--user show-environment".to_owned()],
        Os::Windows => vec![QUERY.to_owned()],
    }
}

const QUERY: &str = "/Query /TN mds-autostart-sam /XML";
const LIST: &str = "/Query /FO CSV /NH";
/// Lines of the list of all tasks.
const LISTED_OTHER: &str = "\"\\Microsoft\\Windows\\Other\",\"N/A\",\"Ready\"\r\n";
const LISTED_TASK: &str = "\"\\mds-autostart-sam\",\"N/A\",\"Ready\"\r\n";

/// Take the entry of `os` away as a person or a tool does: the file, or the task.
fn take_away(fake: &Fake, system: &System<'_>) {
    match system.entry_file() {
        Some(file) => fs::remove_file(file).unwrap(),
        None => *fake.task.lock().unwrap() = None,
    }
}

#[test]
fn a_current_entry_is_switched_on_again_and_the_list_stays() {
    for os in systems() {
        let home = home();
        let state = state(&home);
        let fake = Fake::default();
        let system = system(os, &fake, &home);
        autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION).unwrap();
        let written = fs::read(entry_at(&home, &system)).unwrap();
        let before = autostart::listed(&state).unwrap();
        fake.taken();

        let on = autostart::switch_on_again(&system, &state, VERSION).unwrap();
        assert!(on, "{os:?}");
        assert_eq!(fake.taken(), load_of_current(os), "{os:?}");
        assert_eq!(autostart::listed(&state).unwrap(), before, "{os:?}");
        assert_eq!(
            fs::read(entry_at(&home, &system)).unwrap(),
            written,
            "{os:?}"
        );
    }
}

#[test]
fn an_entry_that_is_gone_or_of_an_earlier_version_is_not_switched_on() {
    for os in systems() {
        let home = home();
        let state = state(&home);
        let fake = Fake::default();
        let system = system(os, &fake, &home);
        autostart::turn_on(&system, &state, &notes(&home), b"old", "0.0.1").unwrap();
        fake.taken();
        let off = |gone: bool| {
            let on = autostart::switch_on_again(&system, &state, VERSION).unwrap();
            assert!(!on, "{os:?}");
            let mut calls = look_of_current(os);
            // With no task, the list of all tasks says so.
            if gone && os == Os::Windows {
                calls.push(LIST.to_owned());
            }
            assert_eq!(fake.taken(), calls, "{os:?}");
        };
        off(false);
        take_away(&fake, &system);
        off(true);
    }
}

#[test]
fn a_system_that_can_not_be_asked_about_the_entry_is_an_error() {
    for os in systems() {
        let home = home();
        let state = state(&home);
        let fake = Fake::default();
        autostart::turn_on(
            &system(os, &fake, &home),
            &state,
            &notes(&home),
            BYTES,
            VERSION,
        )
        .unwrap();
        let ask = |fake: &Fake| {
            let error =
                autostart::switch_on_again(&system(os, fake, &home), &state, VERSION).unwrap_err();
            (error.to_string(), fake.taken())
        };

        let may_not = Fake {
            refused: true,
            ..fake.refusing(&[])
        };
        let (error, calls) = ask(&may_not);
        assert!(error.ends_with("a test says no"), "{os:?}: {error}");
        assert!(calls.is_empty(), "{os:?}: {calls:?}");

        // The call that switches it on is refused.
        let (word, calls_until_it) = match os {
            Os::Macos => ("enable", 1),
            Os::Linux => ("start", 3),
            Os::Windows => ("/Run", 2),
        };
        let (error, calls) = ask(&fake.refusing(&[word]));
        assert!(error.contains("failed: refused"), "{os:?}: {error}");
        assert_eq!(calls, load_of_current(os)[..calls_until_it], "{os:?}");
    }
}

#[test]
fn a_task_that_a_person_switched_off_is_made_again() {
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    let system = system(Os::Windows, &fake, &home);
    autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION).unwrap();
    switch_task_off(&fake);
    fake.taken();

    assert!(!autostart::switch_on_again(&system, &state, VERSION).unwrap());
    assert_eq!(fake.taken(), [QUERY]);
    autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION).unwrap();
    assert!(
        fake.taken().iter().any(|call| call.starts_with("/Create")),
        "the task is made again"
    );
    assert!(autostart::switch_on_again(&system, &state, VERSION).unwrap());
}

/// The task as `schtasks /Change /DISABLE` leaves it.
fn switch_task_off(fake: &Fake) {
    let mut task = fake.task.lock().unwrap();
    let text = task.take().unwrap();
    let settings = "<AllowStartOnDemand>true</AllowStartOnDemand>";
    assert!(text.contains(settings), "{text}");
    *task = Some(text.replace(settings, "<Enabled>false</Enabled>"));
}

#[test]
fn the_entry_stands_when_it_is_ours_and_switched_on_and_a_look_changes_nothing() {
    for os in systems() {
        let home = home();
        let state = state(&home);
        let fake = Fake::default();
        let system = system(os, &fake, &home);
        let stands = |expected: bool, what: &str| {
            let before = home.files();
            let stands = autostart::entry_stands(&system, &state, VERSION).unwrap();
            assert_eq!(stands, expected, "{os:?}: {what}");
            assert!(home.files() == before, "{os:?}: {what}: a look wrote");
            // macOS and Linux read files and call no program.
            let calls = fake.taken();
            let asked: &[&str] = if os != Os::Windows || calls.is_empty() {
                &[]
            } else if fake.task.lock().unwrap().is_some() {
                &[QUERY]
            } else {
                &[QUERY, LIST]
            };
            assert_eq!(calls, asked, "{os:?}: {what}");
        };
        stands(false, "never turned on");

        // The entry of another version stands too.
        autostart::turn_on(&system, &state, &notes(&home), b"old", "0.0.1").unwrap();
        if os == Os::Linux {
            enable_link(&system);
        }
        fake.taken();
        stands(true, "of an earlier version");

        match os {
            Os::Macos => {}
            Os::Linux => {
                fs::remove_file(wanted(&system)).unwrap();
                stands(false, "disabled");
                enable_link(&system);
                stands(true, "enabled");
            }
            Os::Windows => {
                let text = fake.task.lock().unwrap().clone();
                switch_task_off(&fake);
                stands(false, "disabled");
                *fake.task.lock().unwrap() = text;
                stands(true, "enabled");
            }
        }

        match system.entry_file() {
            Some(file) => fs::write(file, "made by a person\n").unwrap(),
            None => *fake.task.lock().unwrap() = Some("<Task/>".to_owned()),
        }
        stands(false, "another's");
        take_away(&fake, &system);
        stands(false, "gone");
    }
}

#[test]
fn a_task_that_can_not_be_asked_for_is_not_known() {
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    let good = system(Os::Windows, &fake, &home);
    autostart::turn_on(&good, &state, &notes(&home), BYTES, VERSION).unwrap();
    let may_not = Fake {
        refused: true,
        ..fake.refusing(&[])
    };
    // The fake refuses as the real runner does: the call does not run.
    let error = autostart::entry_stands(&system(Os::Windows, &may_not, &home), &state, VERSION)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "schtasks did not run: a test says no");
}

/// The ways in which the system says nothing sure about the task: `fake` has it or not.
fn no_answer(fake: &Fake) -> [(&'static str, Fake); 5] {
    let unseen = |list: Option<Vec<u8>>| Fake {
        unseen: true,
        list,
        ..fake.refusing(&[])
    };
    // A list of this length is one that was cut: the name can follow.
    let mut cut = LISTED_OTHER.as_bytes().to_vec();
    cut.resize(256 * 1024, b' ');
    let wide = LISTED_TASK.encode_utf16().flat_map(u16::to_le_bytes);
    let refused = Fake {
        unseen: true,
        ..fake.refusing(&["/FO"])
    };
    [
        ("the list is refused", refused),
        (
            "the list has the name",
            unseen(Some(LISTED_TASK.to_uppercase().into_bytes())),
        ),
        ("the list has the name, wide", unseen(Some(wide.collect()))),
        ("the list is cut", unseen(Some(cut))),
        ("the list is empty", unseen(Some(Vec::new()))),
    ]
}

/// `schtasks` ends with one code for no task and for a refusal. With no sure answer, each
/// command says so, nothing is taken away, and the next stop takes all away.
#[test]
fn a_task_that_schtasks_does_not_show_is_not_taken_as_gone() {
    let home = home();
    let state = state(&home);
    let fake = Fake::default();
    let good = system(Os::Windows, &fake, &home);
    autostart::turn_on(&good, &state, &notes(&home), BYTES, VERSION).unwrap();
    let two = folder(&home, "two", "B");
    let unsure = "`mds` could not check if the task is there: ERROR: Access is denied.";

    for (what, may_not) in no_answer(&fake) {
        let may_not_system = system(Os::Windows, &may_not, &home);
        let before = home.files();
        for error in [
            autostart::entry_stands(&may_not_system, &state, VERSION).map(drop),
            autostart::switch_on_again(&may_not_system, &state, VERSION).map(drop),
            autostart::turn_on(&may_not_system, &state, &two, BYTES, VERSION).map(drop),
        ] {
            assert_eq!(error.unwrap_err().to_string(), unsure, "{what}");
            assert!(home.files() == before, "{what}: something changed");
        }
        assert_eq!(may_not.taken(), [QUERY, LIST].repeat(3), "{what}");
    }

    autostart::unlist(&state, &notes(&home)).unwrap();
    for (what, may_not) in no_answer(&fake) {
        let error = autostart::tear_down(&system(Os::Windows, &may_not, &home), &state, VERSION)
            .unwrap_err()
            .to_string();
        let stays = format!("{unsure}. The entry stays, and the next `mds stop` tries again");
        assert_eq!(error, stays, "{what}");
        assert_eq!(may_not.taken(), [QUERY, LIST], "{what}");
        assert!(entry_at(&home, &good).exists(), "{what}");
        assert_eq!(copies(&home), [copy_name(VERSION)], "{what}");
        assert_eq!(listed(&state), Vec::<PathBuf>::new(), "{what}");
    }

    let torn = autostart::tear_down(&good, &state, VERSION).unwrap();
    assert!(matches!(torn.entry, Found::Ours { .. }), "{torn:?}");
    assert!(!entry_at(&home, &good).exists());
    assert!(copies(&home).is_empty());
    assert!(fake.task.lock().unwrap().is_none());
}

/// With a good list that does not have the name, there is no task: the private copy of it
/// goes. A longer name is another task. A name that is not ASCII can have another form in
/// the list, so then each task of mds counts.
#[test]
fn a_good_list_without_the_name_says_that_there_is_no_task() {
    let other_form = "\"\\mds-autostart-Zo?\",\"N/A\",\"Ready\"\r\n";
    let longer = LISTED_TASK.replace("sam", "sam2");
    let cases = [
        ("PC\\sam", LISTED_OTHER.to_owned(), true),
        ("PC\\sam", longer, true),
        ("PC\\Zoë", LISTED_OTHER.to_owned(), true),
        ("PC\\Zoë", other_form.to_owned(), false),
    ];
    for (case, (account, list, gone)) in cases.into_iter().enumerate() {
        let home = home();
        let state = state(&home);
        let fake = Fake {
            list: Some(list.clone().into_bytes()),
            ..Fake::default()
        };
        let system = System {
            account: account.to_owned(),
            ..system(Os::Windows, &fake, &home)
        };
        if gone {
            autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION).unwrap();
            take_away(&fake, &system);
            autostart::unlist(&state, &notes(&home)).unwrap();
            fake.taken();
            let torn = autostart::tear_down(&system, &state, VERSION).unwrap();
            assert_eq!(torn.entry, Found::Nothing, "case {case}: {list}");
            assert_eq!(fake.taken().len(), 2, "case {case}: {list}");
            assert!(!entry_at(&home, &system).exists(), "case {case}: {list}");
            assert!(copies(&home).is_empty(), "case {case}: {list}");
        } else {
            let error = autostart::turn_on(&system, &state, &notes(&home), BYTES, VERSION);
            let error = error.unwrap_err().to_string();
            assert!(error.contains("could not check"), "case {case}: {error}");
        }
    }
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

/// What `mds status` says of a folder of the list when the entry is as `stands` says.
/// On Windows the real runner of a test run may not ask for the task.
fn entry_says(stands: bool, repair: &str) -> String {
    if cfg!(windows) {
        // The runner refuses the call: the folder of the test is not that of the account.
        "`mds` can not check the entry that starts it after a restart: schtasks did not run: \
         LOCALAPPDATA is not the folder of your account"
            .to_owned()
    } else if stands {
        "It starts by itself after you restart the computer.".to_owned()
    } else {
        format!(
            "It does not start by itself now: the entry of the system is missing or off. To \
             repair this, run `{repair}`."
        )
    }
}

#[cfg(debug_assertions)]
#[test]
fn autostart_on_a_folder_that_the_program_keeps_asks_about_its_entry_first() {
    let home = home();
    let copy = on_here(&home, &notes(&home), &program());
    let entry_program = entry_run(&home, &copy);
    until("notes is live", || page(&notes(&home)).contains('A'));

    // The real runner of a test run may not ask the system.
    let (code, text) = run(mds(&home, &["start", "notes", "--autostart"]));
    assert_eq!(code, Some(2), "{text}");
    assert!(
        text.starts_with(&format!(
            "The program keeps notes, but `mds` can not check the entry that starts it after a \
             restart: {NOT_HERE}"
        )),
        "{text}"
    );
    assert!(!text.contains("in a window"), "{text}");
    assert!(page(&notes(&home)).contains('A'), "the folder goes on");

    // A second start in a window names the owner and changes nothing.
    let (code, text) = run(mds(&home, &["start", "notes"]));
    assert_eq!(code, Some(2), "{text}");
    assert!(text.contains("the autostart"), "{text}");

    let status = || {
        let (code, out, errors) = outputs(mds(&home, &["status", "notes"]));
        assert_eq!(code, Some(0), "{errors}");
        out
    };
    let repair = "mds start notes --autostart";
    let out = status();
    assert!(
        out.contains("is kept by the program that starts by itself (process "),
        "{out}"
    );
    assert!(out.contains(&entry_says(true, repair)), "{out}");

    // The entry is taken away by hand.
    let fake = Fake::default();
    let system = here(&fake, &home);
    fs::remove_file(entry_at(&home, &system)).unwrap();
    let out = status();
    assert!(out.contains(&entry_says(false, repair)), "{out}");
    drop(entry_program);
}

#[test]
fn status_says_which_folders_start_by_themselves_and_why_one_failed() {
    let home = home();
    let state = state(&home);
    let two = folder(&home, "two", "B");
    on_here(&home, &notes(&home), BYTES);
    for folder in [&notes(&home), &two] {
        state.live(folder).unwrap();
    }
    autostart::record_failure(&state, &two, "the folder can not be written\u{1b}").unwrap();

    let lines = || {
        let (code, out, errors) = outputs(mds(&home, &["status"]));
        assert_eq!(code, Some(0), "{errors}");
        assert!(!out.contains('\u{1b}'), "{out:?}");
        ["notes", "two"].map(|name| {
            let end = format!("{}{name}:", std::path::MAIN_SEPARATOR);
            out.lines()
                .find(|line| line.contains(&end))
                .unwrap_or_else(|| panic!("no line of {name}:\n{out}"))
                .to_owned()
        })
    };
    // The folder of a line is the path of the list.
    let word = mds_runtime::text::command_path(&notes(&home)).unwrap();
    let repair = format!("mds start {word} --autostart");
    let [on_line, off_line] = lines();
    assert!(on_line.contains(&entry_says(true, &repair)), "{on_line}");
    assert!(!on_line.contains("failed"), "{on_line}");
    assert!(!off_line.contains("by itself after"), "{off_line}");
    assert!(
        off_line.contains("The last start by itself failed: the folder can not be written"),
        "{off_line}"
    );

    let (_, out, _) = outputs(mds(&home, &["status", "two"]));
    assert!(out.contains("The last start by itself failed:"), "{out}");

    let fake = Fake::default();
    fs::remove_file(entry_at(&home, &here(&fake, &home))).unwrap();
    let [on_line, _] = lines();
    assert!(on_line.contains(&entry_says(false, &repair)), "{on_line}");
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
        // The output is taken: it must not get into the lines of the test run.
        let _ = common::mds_bin()
            .args([OsStr::new("stop"), self.0.as_os_str()])
            .output();
    }
}

/// The text of what a program of the system said, in 8 or 16 bits for each character.
fn said(bytes: &[u8]) -> String {
    let narrow: Vec<u8> = bytes.iter().copied().filter(|byte| *byte != 0).collect();
    String::from_utf8_lossy(&narrow).into_owned()
}

/// What the real program of the system prints for `args`; the call must end well.
#[track_caller]
fn told(system: &System<'_>, runner: &SystemRunner, args: &[&str]) -> String {
    let call = Call {
        program: system.tool.clone(),
        args: args.iter().map(Into::into).collect(),
    };
    let ran = runner.run(&call).unwrap();
    assert!(ran.ok, "{}{}", said(&ran.out), said(&ran.err));
    said(&ran.out)
}

/// Whether launchd says that a person switched the agent off.
fn shown_disabled(system: &System<'_>, runner: &SystemRunner) -> bool {
    let domain = format!("gui/{}", system.uid);
    let label = format!("\"{}\"", entry_text::LABEL);
    told(system, runner, &["print-disabled", &domain])
        .lines()
        .filter(|line| line.contains(&label))
        .map(str::trim_end)
        .any(|line| line.ends_with("=> disabled") || line.ends_with("=> true"))
}

/// Ask the real system whether the entry starts the program at the next sign-in.
#[track_caller]
fn starts_at_sign_in(system: &System<'_>, runner: &SystemRunner) {
    match system.os {
        Os::Linux => {
            let enabled = told(system, runner, &["--user", "is-enabled", entry_text::UNIT]);
            assert_eq!(enabled.trim(), "enabled");
        }
        Os::Macos => {
            let file = system.entry_file().unwrap();
            assert!(
                file.is_file(),
                "no agent in the folder of the account: {file:?}"
            );
            let agent = format!("gui/{}/{}", system.uid, entry_text::LABEL);
            told(system, runner, &["print", &agent]);
            assert!(!shown_disabled(system, runner), "the agent is switched off");
        }
        Os::Windows => {
            let name = system.task_name();
            let xml = told(system, runner, &["/Query", "/TN", &name, "/XML"]);
            assert!(xml.contains("<LogonTrigger"), "{xml}");
            assert!(!xml.contains("<Enabled>false</Enabled>"), "{xml}");
        }
    }
}

/// Switch the entry off as a person does.
fn switch_off(system: &System<'_>, runner: &SystemRunner) {
    let name = system.task_name();
    let agent = format!("gui/{}/{}", system.uid, entry_text::LABEL);
    let args: &[&str] = match system.os {
        Os::Linux => &["--user", "disable", entry_text::UNIT],
        Os::Macos => &["disable", &agent],
        Os::Windows => &["/Change", "/TN", &name, "/DISABLE"],
    };
    told(system, runner, args);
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

    let installed_run = |verb: &str, options: &[&str]| {
        let mut command = Command::new(&mds);
        command.arg(verb).arg(&notes).args(options);
        let (code, out, errors) = outputs(command);
        assert_eq!(code, Some(0), "{out}{errors}");
        (out, errors)
    };
    let (_, errors) = installed_run("start", &["--autostart"]);
    assert!(errors.contains("1 page is live"), "{errors}");
    assert!(page(&notes).contains('A'));

    // The registration for the next sign-in, which no restart of a runner can show.
    let runner = SystemRunner::for_environment(|name| std::env::var_os(name));
    let system = System::of_this_computer(&runner, |name| std::env::var_os(name)).unwrap();
    starts_at_sign_in(&system, &runner);

    // A person switches the entry off, and the same command switches it on again.
    switch_off(&system, &runner);
    if system.os == Os::Macos {
        assert!(
            shown_disabled(&system, &runner),
            "the check would see nothing"
        );
    } else {
        // `mds` sees it too; on macOS launchd keeps it to itself.
        let (out, _) = installed_run("status", &[]);
        assert!(out.contains("It does not start by itself now"), "{out}");
    }
    let (_, errors) = installed_run("start", &["--autostart"]);
    let again_on = if system.os == Os::Windows {
        // The task is made again.
        "1 page is live"
    } else {
        "The program keeps it already."
    };
    assert!(errors.contains(again_on), "{errors}");
    starts_at_sign_in(&system, &runner);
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
