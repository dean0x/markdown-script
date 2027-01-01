//! What the tests of the live commands share: a home of its own for each test, `mds` runs
//! with a limit of time, and on unix a pseudo terminal.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use mds_runtime::folder::{list_pages, scan};
use mds_runtime::publisher::Guard;
use mds_runtime::state::{LiveFolder, StateFolder};
use mds_runtime::trust::{give, Grant, PersonAtTerminal};

use crate::common::{mds_bin, tap_reader, wait_for_tap, wait_for_tap_count, ChildGuard, PipeTap};
use crate::net_listener::{answer, Server};

/// The limit of one wait, and of one run.
pub const LIMIT: Duration = Duration::from_secs(40);

/// The value that the test server gives.
pub const VALUE: &str = "seven";

pub fn server() -> Server {
    Server::plain(|_| {
        let body = format!(r#"{{"id":"{VALUE}"}}"#);
        Some(answer(
            "200 OK",
            "Content-Type: application/json\r\n",
            &body,
        ))
    })
}

/// A template whose one entry reads the port `port` of this computer.
pub fn remote(port: u16) -> String {
    format!(
        "---\ndata:\n  g: {{url: 'http://127.0.0.1:{port}/g', cache: 1h}}\n---\nid {{{{g.id}}}}\n"
    )
}

struct Unguarded;

impl Guard for Unguarded {
    fn run(&self, _page: &str, round: &mut dyn FnMut()) -> bool {
        round();
        false
    }
}

/// A temporary folder with the live folder `notes` and a home, so no test reads or writes
/// the real state folder.
pub struct Home {
    pub temp: tempfile::TempDir,
}

impl Home {
    pub fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        for folder in [
            "notes",
            "home/Library/Application Support",
            "home/xdg",
            "home/local",
        ] {
            fs::create_dir_all(temp.path().join(folder)).unwrap();
        }
        Self { temp }
    }

    pub fn notes(&self) -> PathBuf {
        self.temp.path().join("notes")
    }

    fn variables(&self) -> [(&'static str, PathBuf); 3] {
        let home = self.temp.path().join("home");
        [
            ("HOME", home.clone()),
            ("XDG_STATE_HOME", home.join("xdg")),
            ("LOCALAPPDATA", home.join("local")),
        ]
    }

    pub fn var(&self, name: &str) -> Option<OsString> {
        let mut variables = self.variables().into_iter();
        variables
            .find(|(known, _)| *known == name)
            .map(|(_, path)| path.into())
    }

    /// `mds` with `args`, run in the temporary folder.
    pub fn mds(&self, args: &[&str]) -> Command {
        let mut command = mds_bin();
        command
            .args(args)
            .current_dir(self.temp.path())
            .env_remove("RUST_BACKTRACE")
            .env_remove("MDS_TEST_PANIC")
            .envs(self.variables());
        command
    }

    pub fn put(&self, file: &str, text: &str) {
        let path = self.notes().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn template(&self, page: &str, text: &str) {
        self.put(&format!("_templates/{page}.mds"), text);
    }

    pub fn page(&self, name: &str) -> String {
        fs::read_to_string(self.notes().join(format!("{name}.md"))).unwrap_or_default()
    }

    /// Each file and folder of the live folder and of the home, with its bytes.
    pub fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut found = BTreeMap::new();
        let mut folders = vec![self.temp.path().to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(&folder).unwrap() {
                let path = entry.unwrap().path();
                let meta = fs::symlink_metadata(&path).unwrap();
                if meta.is_dir() {
                    folders.push(path.clone());
                    found.insert(path, Vec::new());
                } else {
                    let bytes = fs::read(&path).unwrap_or_default();
                    found.insert(path, bytes);
                }
            }
        }
        found
    }

    /// The state of the live folder, which the call makes.
    pub fn live(&self) -> LiveFolder {
        let state = StateFolder::open(|name| self.var(name)).unwrap();
        state.live(&self.notes()).unwrap()
    }

    /// The addresses of the stored yes; empty also with no state folder.
    pub fn allowed(&self) -> Vec<String> {
        let state = StateFolder::look(|name| self.var(name)).unwrap();
        let live = state.and_then(|state| state.recorded(&self.notes()).unwrap());
        live.map_or_else(Vec::new, |live| {
            let origins = Grant::stored(&live).origins();
            origins.iter().map(ToString::to_string).collect()
        })
    }

    /// Store a yes for all that the templates send now, as a person would.
    pub fn allow_all(&self) {
        let live = self.live();
        let pages = scan(&self.notes(), &Default::default()).pages;
        let records: Vec<_> = list_pages(live.path(), &pages, &Unguarded)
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
}

// ── A run ───────────────────────────────────────────────────────────────────

/// A running `mds`. Its drop kills it with SIGKILL.
pub struct Run {
    pub child: ChildGuard,
    tap: PipeTap,
}

impl Run {
    /// `command` with no terminal: an empty input, and its output in one place.
    pub fn start(mut command: Command) -> Self {
        command.stdin(Stdio::null()).stdout(Stdio::null());
        command.stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let tap = tap_reader(child.stderr.take().unwrap());
        Self {
            child: ChildGuard(child),
            tap,
        }
    }

    pub fn text(&self) -> String {
        self.tap.text()
    }

    #[track_caller]
    pub fn wait(&self, part: &str) -> String {
        wait_for_tap(&self.tap, part, LIMIT)
    }

    /// Wait until the output holds `part` `times` times.
    #[track_caller]
    pub fn wait_times(&self, part: &str, times: usize) {
        wait_for_tap_count(&self.tap, part, times, LIMIT);
    }

    /// The exit code and all of the output; the run must end by itself.
    #[track_caller]
    pub fn finish(mut self) -> (Option<i32>, String) {
        let status = ended(&mut self.child, &self.tap);
        (status.code(), self.tap.finish_text(&mut self.child))
    }

    #[cfg(unix)]
    pub fn signal(&self, signal: libc::c_int) {
        let pid = self.child.id() as libc::pid_t;
        // SAFETY: a signal to the child that this test started and has not reaped.
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
    }
}

#[track_caller]
fn ended(child: &mut ChildGuard, tap: &PipeTap) -> std::process::ExitStatus {
    let end = Instant::now() + LIMIT;
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            return status;
        }
        assert!(Instant::now() < end, "the run did not end:\n{}", tap.text());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// One whole run with no terminal.
#[track_caller]
pub fn run(command: Command) -> (Option<i32>, String) {
    Run::start(command).finish()
}

/// Wait until `found` holds.
#[track_caller]
pub fn until(what: &str, found: impl Fn() -> bool) {
    let end = Instant::now() + LIMIT;
    while !found() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Which of the streams of a run are a pseudo terminal.
#[cfg(unix)]
#[derive(Clone, Copy)]
pub enum On {
    Both,
    /// Only the error output; the input is a pipe.
    ErrorOnly,
    /// Only the input; the error output is a pipe.
    InputOnly,
}

/// A run at a pseudo terminal. `typed` writes what a person types.
#[cfg(unix)]
pub struct Terminal {
    pub run: Run,
    typed: Box<dyn std::io::Write + Send>,
}

#[cfg(unix)]
fn pair() -> (fs::File, fs::File) {
    use std::os::fd::FromRawFd as _;
    let (mut master, mut slave) = (0, 0);
    // SAFETY: openpty writes two descriptors; no name, attributes or size are given.
    let made = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(made, 0, "no pseudo terminal");
    // SAFETY: both descriptors are new, and nothing else owns them. A child of another
    // test must not keep one open.
    unsafe {
        for fd in [master, slave] {
            assert_ne!(libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC), -1);
        }
        (fs::File::from_raw_fd(master), fs::File::from_raw_fd(slave))
    }
}

#[cfg(unix)]
impl Terminal {
    pub fn start(command: Command, on: On) -> Self {
        Self::start_holding(command, on).0
    }

    /// [`Terminal::start`], and the program side of the pseudo terminal, by which a test
    /// reads how the terminal is set. Drop it before the run is finished: the output of
    /// the run does not end while it is open.
    pub fn start_holding(mut command: Command, on: On) -> (Self, fs::File) {
        let (master, slave) = pair();
        let held = slave.try_clone().unwrap();
        let input = matches!(on, On::Both | On::InputOnly);
        let errors = matches!(on, On::Both | On::ErrorOnly);
        command.stdout(Stdio::null());
        command.stdin(if input {
            Stdio::from(slave.try_clone().unwrap())
        } else {
            Stdio::piped()
        });
        command.stderr(if errors {
            Stdio::from(slave)
        } else {
            Stdio::piped()
        });
        let mut child = command.spawn().unwrap();
        // The command holds the slave: without this drop the master never ends.
        drop(command);
        let tap = if errors {
            tap_reader(master.try_clone().unwrap())
        } else {
            tap_reader(child.stderr.take().unwrap())
        };
        let typed: Box<dyn std::io::Write + Send> = match child.stdin.take() {
            Some(pipe) => Box::new(pipe),
            None => Box::new(master),
        };
        let terminal = Self {
            run: Run {
                child: ChildGuard(child),
                tap,
            },
            typed,
        };
        (terminal, held)
    }

    /// Type `text` when the run has asked its question.
    #[track_caller]
    pub fn answer(&mut self, text: &str) {
        self.run.wait("[y/N]");
        self.type_now(text);
    }

    /// The keys of the terminal, for a thread that types while the run goes on.
    pub fn keyboard(&mut self) -> Box<dyn std::io::Write + Send> {
        std::mem::replace(&mut self.typed, Box::new(std::io::sink()))
    }

    pub fn type_now(&mut self, text: &str) {
        self.typed.write_all(text.as_bytes()).unwrap();
        self.typed.flush().unwrap();
    }
}

// ── What a command printed, and a false program ────────────────────────────

/// The exit code and the two outputs of one whole run with no terminal.
#[track_caller]
pub fn outputs(command: Command) -> (Option<i32>, String, String) {
    outputs_given(command, b"")
}

/// [`outputs`] of a run that has `input` on its standard input.
#[track_caller]
pub fn outputs_given(mut command: Command, input: &[u8]) -> (Option<i32>, String, String) {
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut typed = child.stdin.take().unwrap();
    // A run that refuses its arguments does not read its input. The input of a test is
    // shorter than a pipe holds, so the write does not wait.
    let _ = std::io::Write::write_all(&mut typed, input);
    drop(typed);
    let out = tap_reader(child.stdout.take().unwrap());
    let errors = tap_reader(child.stderr.take().unwrap());
    let mut child = ChildGuard(child);
    let status = ended(&mut child, &errors);
    let out = String::from_utf8(out.finish(&mut child)).expect("text on standard output");
    (status.code(), out, errors.finish_text(&mut child))
}

/// The one address file below the home.
pub fn address_file(home: &Home) -> PathBuf {
    let files = home.files();
    let mut found = files.keys().filter(|path| path.ends_with("address.json"));
    let file = found.next().expect("no address file").clone();
    assert!(found.next().is_none());
    file
}

/// Point the clients of the program that runs at the server at `port`, as a false program
/// would answer them. The result is the real address file and its text.
pub fn answers_from(home: &Home, port: u16) -> (PathBuf, String) {
    let file = address_file(home);
    let real = fs::read_to_string(&file).unwrap();
    let mut address: serde_json::Value = serde_json::from_str(&real).unwrap();
    address["port"] = port.into();
    fs::write(&file, address.to_string()).unwrap();
    (file, real)
}

/// A server that gives each request the JSON `body`.
pub fn replies(body: String) -> Server {
    Server::plain(move |_| {
        Some(answer(
            "200 OK",
            "Content-Type: application/json\r\n",
            &body,
        ))
    })
}

/// A page whose entry `k` sends the secret `KEY` to `a.test`, and whose entry `u` sends a
/// value of that answer to `b.test`. No address of the two resolves.
pub const KEYED: &str = "---\ndata:\n  k:\n    url: 'https://a.test/k'\n    headers: \
                         {authorization: {secret: KEY, prefix: 'Bearer '}}\n  u: {url: \
                         'https://b.test/u/{{k.id}}'}\n---\n{{u.id}}\n";

/// `mds start notes`, run until its pages are reported.
#[track_caller]
pub fn started(home: &Home) -> Run {
    let start = Run::start(home.mds(&["start", "notes"]));
    start.wait("Ctrl-C stops it");
    start
}

/// Stop the folder from another process, and wait until the run ended.
#[track_caller]
pub fn stopped(home: &Home, start: Run) {
    let (code, text) = run(home.mds(&["stop", "notes"]));
    assert_eq!(code, Some(0), "{text}");
    let (code, text) = start.finish();
    assert_eq!(code, Some(0), "{text}");
}
