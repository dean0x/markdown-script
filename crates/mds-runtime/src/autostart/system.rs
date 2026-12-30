//! The entry of the system, and the only programs that change it: `launchctl`,
//! `systemctl` and `schtasks`, by their full path, with a list of arguments and no shell.
//! Each call goes through [`Runner`], so a test sees each call and runs none.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::process::Stdio;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::entry_text::{self, Named, LABEL, UNIT};
use super::AutostartError;
use crate::text::{io_cause, safe_inline};
use crate::write::{self, CappedRead, WriteTarget};

/// The longest time of one call.
const CALL_TIME: Duration = Duration::from_secs(30);
const CALL_STEP: Duration = Duration::from_millis(20);
/// The most that is kept of each stream of a call, and of an entry file that is read.
const MAX_OUTPUT: u64 = 256 * 1024;
/// The most characters of the line of a call that a message shows.
const MAX_LINE: usize = 300;
/// What the XML of a task holds after `schtasks /Change /DISABLE`. Our own text never does.
const SWITCHED_OFF: &str = "<Enabled>false</Enabled>";
/// The start of the name of the task of each account.
const TASK_PREFIX: &str = "mds-autostart-";
/// The tries of a start that the system refuses although no old agent is left.
const START_TRIES: u32 = 10;
/// The most that a start waits, in tries and in time, for an agent that was taken out and
/// whose program still ends: it can take 20 seconds.
const LINGER_TRIES: u32 = 50;
const LINGER: Duration = Duration::from_secs(25);

/// The system whose entry is made. Each runs on each computer with a runner of a test.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Macos,
    Linux,
    Windows,
}

impl Os {
    /// The system of this build.
    #[must_use]
    pub fn this() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Macos
        } else {
            Self::Linux
        }
    }
}

/// One call of a program of the system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

/// How a call ended.
#[derive(Clone, Debug, Default)]
pub struct Ran {
    pub ok: bool,
    pub out: Vec<u8>,
    pub err: Vec<u8>,
}

/// What runs the programs of the system.
pub trait Runner {
    /// Why this run of mds may not change the entries of the user at all.
    ///
    /// # Errors
    ///
    /// The reason, as a sentence.
    fn allowed(&self) -> Result<(), String> {
        Ok(())
    }

    /// Run `call`.
    ///
    /// # Errors
    ///
    /// Why the program did not run to its end.
    fn run(&self, call: &Call) -> Result<Ran, String>;
}

/// The runner of the real system. It runs nothing when the home folder of this run is not
/// the home folder of the account: the system reads the entries of the account alone, and
/// its register is not a part of a home folder that a variable names.
pub struct SystemRunner {
    /// Why nothing may run; checked once, when the runner is made.
    refused: Option<String>,
}

impl SystemRunner {
    /// The runner for the environment `var`.
    pub fn for_environment(mut var: impl FnMut(&str) -> Option<OsString>) -> Self {
        Self {
            refused: super::account::home_refusal(&mut var),
        }
    }
}

impl Runner for SystemRunner {
    fn allowed(&self) -> Result<(), String> {
        if let Some(why) = &self.refused {
            return Err(why.clone());
        }
        // A second safety for the tests of a debug build, which can only refuse.
        #[cfg(debug_assertions)]
        if std::env::var_os("MDS_TEST_NO_SYSTEM_PROGRAMS").is_some() {
            return Err("this test run may not call a program of the system".to_owned());
        }
        Ok(())
    }

    fn run(&self, call: &Call) -> Result<Ran, String> {
        self.allowed()?;
        run_with_limit(call, CALL_TIME)
    }
}

/// Run `call` with no input, and stop it at `limit`.
fn run_with_limit(call: &Call, limit: Duration) -> Result<Ran, String> {
    let failed = |e: std::io::Error| safe_inline(io_cause(&e));
    let mut child = Command::new(&call.program)
        .args(&call.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    // Each stream is read on a thread of its own, so that a full pipe stops nothing. The
    // result comes through a channel: a program that a call leaves behind can hold a
    // pipe open, and the wait for it must end too.
    fn drain(stream: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
        let (sent, received) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut kept = Vec::new();
            if let Some(mut stream) = stream {
                // A read that fails leaves what was read.
                let _ = stream.by_ref().take(MAX_OUTPUT).read_to_end(&mut kept);
                let _ = std::io::copy(&mut stream, &mut std::io::sink());
            }
            let _ = sent.send(kept);
        });
        received
    }
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let end = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(failed)? {
            break status;
        }
        if Instant::now() >= end {
            // The program is our own child: it is ended and waited for.
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("it did not end in {} seconds", limit.as_secs()));
        }
        thread::sleep(CALL_STEP);
    };
    let read = |stream: mpsc::Receiver<Vec<u8>>| {
        let left = end.saturating_duration_since(Instant::now());
        stream.recv_timeout(left).unwrap_or_default()
    };
    Ok(Ran {
        ok: status.success(),
        out: read(out),
        err: read(err),
    })
}

/// The entry of one system, and how it is reached.
pub struct System<'a> {
    pub os: Os,
    pub runner: &'a dyn Runner,
    /// The full path of `launchctl`, `systemctl` or `schtasks`.
    pub tool: PathBuf,
    /// The folder of the entry file. On Windows the system keeps the entry itself.
    pub entries: PathBuf,
    /// macOS: the user whose domain holds the agent.
    pub uid: u32,
    /// Windows: the account of the task, as `DOMAIN\name`.
    pub account: String,
    /// The pause between two tries of a start.
    pub pause: Duration,
}

/// What stands where the entry of mds belongs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Nothing,
    /// The entry that mds wrote for this state folder. `current`: it has the text that
    /// would be written now.
    Ours {
        current: bool,
    },
    /// Something else with the name of the entry: it is left as it is.
    Foreign,
}

impl<'a> System<'a> {
    /// The entry of this computer for the environment `var`.
    ///
    /// # Errors
    ///
    /// [`AutostartError::Unavailable`] when the place of the entry is not known.
    pub fn of_this_computer(
        runner: &'a dyn Runner,
        mut var: impl FnMut(&str) -> Option<OsString>,
    ) -> Result<Self, AutostartError> {
        let os = Os::this();
        let mut base = |name: &'static str| {
            crate::base::absolute_base(name, var(name))
                .map_err(|why| AutostartError::Unavailable(format!("{name} {why}")))
        };
        let (tool, entries) = match os {
            Os::Macos => (
                PathBuf::from("/bin/launchctl"),
                base("HOME")?.join("Library/LaunchAgents"),
            ),
            Os::Linux => {
                let config = match base("XDG_CONFIG_HOME") {
                    Ok(config) => config,
                    Err(_) => base("HOME")?.join(".config"),
                };
                let tool = ["/usr/bin/systemctl", "/bin/systemctl"]
                    .into_iter()
                    .map(PathBuf::from)
                    .find(|tool| tool.is_file())
                    .ok_or(AutostartError::NoManager)?;
                (tool, config.join("systemd/user"))
            }
            Os::Windows => (super::account::task_tool()?, PathBuf::new()),
        };
        Ok(Self {
            os,
            runner,
            tool,
            entries,
            uid: super::account::uid(),
            account: super::account::user_name()?,
            pause: Duration::from_millis(500),
        })
    }

    /// The file of the entry; `None` on Windows.
    #[must_use]
    pub fn entry_file(&self) -> Option<PathBuf> {
        match self.os {
            Os::Macos => Some(self.entries.join(format!("{LABEL}.plist"))),
            Os::Linux => Some(self.entries.join(UNIT)),
            Os::Windows => None,
        }
    }

    /// The name of the Windows task: one for each user of the computer.
    #[must_use]
    pub fn task_name(&self) -> String {
        let user = self.account.rsplit('\\').next().unwrap_or_default();
        format!("{TASK_PREFIX}{user}")
    }

    fn call_tool<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<Ran, AutostartError> {
        let call = Call {
            program: self.tool.clone(),
            args: args.iter().map(|arg| arg.as_ref().to_owned()).collect(),
        };
        self.runner.run(&call).map_err(|why| {
            AutostartError::System(format!("{} did not run: {why}", self.tool_name()))
        })
    }

    /// A call that must end well.
    fn must<S: AsRef<OsStr>>(&self, args: &[S]) -> Result<(), AutostartError> {
        let ran = self.call_tool(args)?;
        if ran.ok {
            return Ok(());
        }
        // The verb alone: the other arguments are names and paths of mds.
        let verb = args.iter().map(|arg| arg.as_ref().to_string_lossy());
        let verb = verb.into_iter().find(|arg| arg != "--user");
        Err(AutostartError::System(format!(
            "`{} {}` failed: {}",
            self.tool_name(),
            verb.unwrap_or_default(),
            first_said(&ran)
        )))
    }

    fn tool_name(&self) -> &'static str {
        match self.os {
            Os::Macos => "launchctl",
            Os::Linux => "systemctl",
            Os::Windows => "schtasks",
        }
    }

    /// Whether this computer can start a program by itself for this user. It changes
    /// nothing.
    ///
    /// # Errors
    ///
    /// [`AutostartError::Unavailable`] and [`AutostartError::NoManager`].
    pub fn possible(&self) -> Result<(), AutostartError> {
        self.runner.allowed().map_err(AutostartError::Unavailable)?;
        if self.os == Os::Linux && !self.call_tool(&["--user", "show-environment"])?.ok {
            return Err(AutostartError::NoManager);
        }
        Ok(())
    }

    /// The text of the entry for `named`.
    ///
    /// # Errors
    ///
    /// [`AutostartError::Value`].
    pub fn entry_of(&self, named: &Named<'_>) -> Result<String, AutostartError> {
        match self.os {
            Os::Macos => entry_text::launchd_plist(named),
            Os::Linux => entry_text::systemd_unit(named),
            Os::Windows => entry_text::task_xml(named, &self.account),
        }
    }

    /// What stands at the place of the entry. `named` is what the entry would name now,
    /// `older` gives the same for another version, and `record` is the private copy of
    /// the Windows task.
    ///
    /// # Errors
    ///
    /// [`AutostartError::System`].
    pub fn standing_entry(
        &self,
        named: &Named<'_>,
        older: impl Fn(&str) -> PathBuf,
        record: &WriteTarget,
    ) -> Result<Found, AutostartError> {
        let now = self.entry_of(named)?;
        let Some(file) = self.entry_file() else {
            return self.standing_task(named.state, &now, record);
        };
        let target = WriteTarget::new(file.clone(), file);
        let text = match write::read_capped(&target, MAX_OUTPUT) {
            Ok(None) => return Ok(Found::Nothing),
            Ok(Some(CappedRead::Bytes { bytes, .. })) => bytes,
            Ok(Some(CappedRead::TooLarge)) | Err(_) => return Ok(Found::Foreign),
        };
        if text == now.as_bytes() {
            return Ok(Found::Ours { current: true });
        }
        // The text of the same state folder that another version wrote.
        let written = std::str::from_utf8(&text).ok().and_then(|text| {
            let version = entry_text::version_of(text)?;
            let program = older(version);
            let older = Named {
                program: program.to_str()?,
                version,
                ..*named
            };
            Some(self.entry_of(&older).ok()? == text)
        });
        Ok(match written {
            Some(true) => Found::Ours { current: false },
            _ => Found::Foreign,
        })
    }

    /// The task as the system has it; `None`: there is no task. `schtasks` ends with one code
    /// for no task and for a refusal, and says why in the language of the computer. So after
    /// a look that fails, the list of all tasks tells the two apart.
    fn query_task(&self) -> Result<Option<Ran>, AutostartError> {
        let name = self.task_name();
        let ran = self.call_tool(&["/Query", "/TN", &name, "/XML"])?;
        if ran.ok {
            return Ok(Some(ran));
        }
        match self.call_tool(&["/Query", "/FO", "CSV", "/NH"]) {
            Ok(list) if list.ok && shows_no_task(&list.out, &name) => Ok(None),
            _ => Err(AutostartError::System(format!(
                "`mds` could not check if the task is there: {}",
                first_said(&ran)
            ))),
        }
    }

    fn standing_task(
        &self,
        state: &str,
        now: &str,
        record: &WriteTarget,
    ) -> Result<Found, AutostartError> {
        let Some(ran) = self.query_task()? else {
            return Ok(Found::Nothing);
        };
        if !holds_text(&ran.out, &entry_text::task_mark(state)) {
            return Ok(Found::Foreign);
        }
        let written = write::read_capped(record, MAX_OUTPUT);
        // A task that a person switched off is not current: it is made again.
        let current = !holds_text(&ran.out, SWITCHED_OFF)
            && matches!(
                written,
                Ok(Some(CappedRead::Bytes { bytes, .. })) if bytes == utf16(now)
            );
        Ok(Found::Ours { current })
    }

    /// Whether the entry of this state folder stands: it is ours, of any version, and it is
    /// switched on as far as a read tells. It only reads; on Windows it asks for the task.
    /// macOS keeps what `launchctl disable` switched off to itself, so that is not seen.
    ///
    /// # Errors
    ///
    /// [`AutostartError`].
    pub(super) fn stands(
        &self,
        named: &Named<'_>,
        older: impl Fn(&str) -> PathBuf,
        record: &WriteTarget,
    ) -> Result<bool, AutostartError> {
        if self.os == Os::Windows {
            let mark = entry_text::task_mark(named.state);
            return Ok(self.query_task()?.is_some_and(|ran| {
                holds_text(&ran.out, &mark) && !holds_text(&ran.out, SWITCHED_OFF)
            }));
        }
        let ours = matches!(
            self.standing_entry(named, older, record)?,
            Found::Ours { .. }
        );
        // `systemctl --user disable` removes only this link beside the unit.
        let linked = || {
            let link = self.entries.join("default.target.wants").join(UNIT);
            link.symlink_metadata().is_ok()
        };
        Ok(ours && (self.os != Os::Linux || linked()))
    }

    /// Where the text of the entry is: on Windows the private copy of the task, `record`.
    fn entry_target(&self, record: &WriteTarget) -> WriteTarget {
        self.entry_file().map_or_else(
            || record.clone(),
            |file| WriteTarget::new(file.clone(), file),
        )
    }

    /// The bytes of the entry as it is written now; `None` when they can not be read.
    pub(super) fn entry_bytes(&self, record: &WriteTarget) -> Option<Vec<u8>> {
        match write::read_capped(&self.entry_target(record), MAX_OUTPUT) {
            Ok(Some(CappedRead::Bytes { bytes, .. })) => Some(bytes),
            _ => None,
        }
    }

    /// Write `bytes` as the entry.
    pub(super) fn put_entry_bytes(
        &self,
        bytes: &[u8],
        record: &WriteTarget,
    ) -> Result<(), AutostartError> {
        write::write_private(&self.entry_target(record), bytes).map_err(|_| {
            AutostartError::System("the file of the entry can not be written".to_owned())
        })
    }

    /// Write the entry with `text`. `record` is the private copy of the Windows task.
    ///
    /// # Errors
    ///
    /// [`AutostartError::System`].
    pub fn put_entry(&self, text: &str, record: &WriteTarget) -> Result<(), AutostartError> {
        let bytes = match self.os {
            Os::Macos | Os::Linux => text.as_bytes().to_vec(),
            Os::Windows => utf16(text),
        };
        self.put_entry_bytes(&bytes, record)
    }

    /// Make the system run the entry that is written. `changed`: its text is new, so a
    /// program that runs is replaced. `record` is the private copy of the Windows task.
    ///
    /// # Errors
    ///
    /// [`AutostartError::System`].
    pub fn load(&self, changed: bool, record: &Path) -> Result<(), AutostartError> {
        match self.os {
            Os::Macos => self.start_agent(changed),
            Os::Linux => {
                if changed {
                    self.must(&["--user", "daemon-reload"])?;
                }
                self.must(&["--user", "enable", UNIT])?;
                let how = if changed { "restart" } else { "start" };
                self.must(&["--user", how, UNIT])
            }
            Os::Windows => {
                let name = self.task_name();
                if changed {
                    // A task that does not run, or is not there, has nothing to end.
                    let _ = self.call_tool(&["/End", "/TN", &name])?;
                    let create: [&OsStr; 6] = [
                        "/Create".as_ref(),
                        "/TN".as_ref(),
                        name.as_ref(),
                        "/XML".as_ref(),
                        record.as_os_str(),
                        "/F".as_ref(),
                    ];
                    self.must(&create)?;
                }
                self.must(&["/Run", "/TN", &name])
            }
        }
    }

    fn start_agent(&self, changed: bool) -> Result<(), AutostartError> {
        let domain = format!("gui/{}", self.uid);
        let agent = format!("{domain}/{LABEL}");
        // A person can have switched the agent off, also one that still runs; this command
        // switches it on.
        self.must(&["enable", &agent])?;
        if !changed && self.call_tool(&["print", &agent])?.ok {
            return Ok(());
        }
        // An agent that is not loaded has nothing to take out.
        let _ = self.call_tool(&["bootout", &agent])?;
        let file = self.entry_file().unwrap_or_default();
        let load: [&OsStr; 3] = ["bootstrap".as_ref(), domain.as_ref(), file.as_os_str()];
        let mut tried = self.must(&load);
        // The system refuses the load while the program that was taken out still ends.
        // `print` finds that agent until then.
        let end = Instant::now() + LINGER;
        let (mut lingering, mut after) = (0, 1);
        while tried.is_err() {
            if self.call_tool(&["print", &agent]).is_ok_and(|ran| ran.ok) {
                lingering += 1;
                if lingering > LINGER_TRIES || Instant::now() >= end {
                    break;
                }
            } else {
                after += 1;
                if after > START_TRIES {
                    break;
                }
            }
            thread::sleep(self.pause);
            tried = self.must(&load);
        }
        tried
    }

    /// Stop the program of the entry, and take the entry away. Call it only for an entry
    /// that is [`Found::Ours`].
    ///
    /// # Errors
    ///
    /// [`AutostartError::System`]. While the system refuses to stop the program, the entry
    /// stays (on Windows the private copy of the task), so that a later command tries
    /// again.
    pub fn take_out(&self, record: &WriteTarget) -> Result<(), AutostartError> {
        self.stop_program().map_err(entry_stays)?;
        let removed =
            write::remove_proven(&self.entry_target(record), |_| Ok(true)).map_err(|_| {
                AutostartError::System("the file of the entry can not be removed".to_owned())
            });
        if self.os == Os::Linux {
            self.must(&["--user", "daemon-reload"])?;
        }
        removed.map(drop)
    }

    /// Stop the program of the entry, and take it out of the register of the system.
    fn stop_program(&self) -> Result<(), AutostartError> {
        match self.os {
            Os::Macos => {
                let agent = format!("gui/{}/{LABEL}", self.uid);
                self.must(&["bootout", &agent]).or_else(|refused| {
                    // A failure for an agent that is not loaded is no failure. With no
                    // answer, it counts as loaded.
                    match self.call_tool(&["print", &agent]) {
                        Ok(ran) if !ran.ok => Ok(()),
                        _ => Err(refused),
                    }
                })
            }
            Os::Linux => self.must(&["--user", "disable", "--now", UNIT]),
            Os::Windows => {
                let name = self.task_name();
                let _ = self.call_tool(&["/End", "/TN", &name])?;
                self.must(&["/Delete", "/TN", &name, "/F"])
            }
        }
    }
}

/// `error`, the reason why the entry was not taken away.
pub(super) fn entry_stays(error: AutostartError) -> AutostartError {
    AutostartError::System(format!(
        "{error}. The entry stays, and the next `mds stop` tries again"
    ))
}

/// The first line of what a call said, as one safe line.
fn first_said(ran: &Ran) -> String {
    let said = [&ran.err, &ran.out]
        .into_iter()
        .map(|bytes| String::from_utf8_lossy(bytes))
        .find_map(|text| {
            text.lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(|line| line.chars().take(MAX_LINE).collect::<String>())
        });
    said.map_or_else(|| "it gave no reason".to_owned(), safe_inline)
}

/// The bytes of a text file of Windows: UTF-16 with a byte order mark.
fn utf16(text: &str) -> Vec<u8> {
    [0xfeff_u16]
        .into_iter()
        .chain(text.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// Whether the list of all tasks, which arrived whole, shows that there is no task `name`.
fn shows_no_task(list: &[u8], name: &str) -> bool {
    // An empty list is one that did not arrive: Windows has tasks of its own.
    if list.is_empty() || list.len() as u64 >= MAX_OUTPUT {
        return false;
    }
    // The names of tasks do not differ by case.
    let list = list.to_ascii_lowercase();
    if name.is_ascii() {
        // With the end of its field: a longer name is another task.
        !holds_text(&list, &format!("{}\"", name.to_ascii_lowercase()))
    } else {
        // Such a name can have another form in the list, so each task of mds counts.
        !holds_text(&list, TASK_PREFIX)
    }
}

/// Whether the output of `schtasks` holds the plain ASCII text `text`, in 8 or 16 bits
/// for each character.
fn holds_text(output: &[u8], text: &str) -> bool {
    let narrow: Vec<u8> = output.iter().copied().filter(|byte| *byte != 0).collect();
    narrow
        .windows(text.len().max(1))
        .any(|window| window == text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mark_is_found_in_both_forms_of_the_output() {
        let mark = "mds-autostart abc";
        assert!(holds_text(
            b"<Description>mds-autostart abc</Description>",
            mark
        ));
        assert!(holds_text(&utf16("<D>mds-autostart abc</D>"), mark));
        assert!(!holds_text(
            b"<Description>mds-autostart abd</Description>",
            mark
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_call_that_does_not_end_is_stopped_at_its_limit() {
        let call = Call {
            program: PathBuf::from("/bin/sleep"),
            args: vec!["30".into()],
        };
        let began = Instant::now();
        let ran = run_with_limit(&call, Duration::from_millis(200));
        assert!(ran.is_err(), "{ran:?}");
        assert!(began.elapsed() < Duration::from_secs(10));
    }
}
