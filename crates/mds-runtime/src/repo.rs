//! A Git program, run against one deadline: its environment, its pipes, and its end.
//!
//! No error names a path or shows what Git wrote.

use std::ffi::{OsStr, OsString};
use std::io;
use std::process::Child;
use std::process::ChildStdin;
use std::process::ChildStdout;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Stdio;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use mds::MdsError;

/// The longest time of one run of Git commands.
pub const GIT_PHASE_BOUND: Duration = Duration::from_secs(30);
const CHILD_POLL: Duration = Duration::from_millis(5);
/// How long the reader of a pipe can go on after Git ended.
pub const READER_GRACE: Duration = Duration::from_secs(2);

pub const GIT_REQUIRED: &str = "git executable not found";
pub const TIME_LIMIT: &str = "git phase exceeded its time limit";
pub const PROCESS_ERROR: &str = "cannot run git";
pub const PIPE_ERROR: &str = "cannot read or write git process data";

/// What a host changes in each command before it runs.
type Setup = Box<dyn Fn(&mut Command) + Send + Sync>;

/// Git commands against one deadline.
pub struct GitProcess {
    program: OsString,
    since: Instant,
    bound: Duration,
    setup: Option<Setup>,
}

impl GitProcess {
    /// The commands of `program`, all of them done within `bound` from now, and never
    /// more than [`GIT_PHASE_BOUND`].
    #[must_use]
    pub fn new(program: impl AsRef<OsStr>, bound: Duration) -> Self {
        Self {
            program: program.as_ref().to_owned(),
            since: Instant::now(),
            bound: bound.min(GIT_PHASE_BOUND),
            setup: None,
        }
    }

    /// Change each command with `setup` before the settings of this module.
    pub fn set_up(&mut self, setup: impl Fn(&mut Command) + Send + Sync + 'static) {
        self.setup = Some(Box::new(setup));
    }

    /// When the time of these commands began.
    #[must_use]
    pub fn since(&self) -> Instant {
        self.since
    }

    /// Run `git <args>`, in `dir` if there is one, and give its pipes to `read`.
    ///
    /// # Errors
    ///
    /// `status_error` when Git does not end with success, or the reason why the command
    /// or `read` did not complete.
    pub fn run_git<T: Send + 'static>(
        &self,
        dir: Option<&std::path::Path>,
        args: &[&str],
        stdin: Stdio,
        status_error: &'static str,
        read: impl FnOnce(ChildStdout, Option<ChildStdin>) -> Result<T, MdsError> + Send + 'static,
    ) -> Result<T, MdsError> {
        self.time_left()?;
        let mut cmd = Command::new(&self.program);
        if let Some(setup) = &self.setup {
            setup(&mut cmd);
        }
        cmd.args(["--no-lazy-fetch", "-c", "core.fsmonitor=false"]);
        if let Some(dir) = dir {
            cmd.arg("-C").arg(dir);
        }
        cmd.args(args)
            .envs([
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_OPTIONAL_LOCKS", "0"),
                ("GIT_NO_REPLACE_OBJECTS", "1"),
                ("GIT_NO_LAZY_FETCH", "1"),
                ("GIT_TRACE", "0"),
                ("GIT_TRACE2", "0"),
                ("GIT_TRACE2_EVENT", "0"),
                ("GIT_TRACE2_PERF", "0"),
            ])
            // Keep the selected handles on Git for Windows.
            .env_remove("GIT_REDIRECT_STDIN")
            .env_remove("GIT_REDIRECT_STDOUT")
            .env_remove("GIT_REDIRECT_STDERR")
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // Git can open a trace file even for a read command.
        for (key, _) in std::env::vars_os() {
            if key
                .as_encoded_bytes()
                .get(..10)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"GIT_TRACE_"))
            {
                cmd.env_remove(key);
            }
        }
        let child = cmd.spawn().map_err(|error| {
            git_error(if error.kind() == io::ErrorKind::NotFound {
                GIT_REQUIRED
            } else {
                PROCESS_ERROR
            })
        })?;
        self.collect_child(child, status_error, read)
    }

    /// Give the pipes of `child` to `read` and wait for its end, all within the time.
    ///
    /// # Errors
    ///
    /// As [`GitProcess::run_git`]; the child is then killed and reaped.
    pub fn collect_child<T: Send + 'static>(
        &self,
        mut child: Child,
        status_error: &'static str,
        read: impl FnOnce(ChildStdout, Option<ChildStdin>) -> Result<T, MdsError> + Send + 'static,
    ) -> Result<T, MdsError> {
        let mut worker = None;
        let result = (|| {
            let child_out = child.stdout.take().ok_or_else(|| git_error(PIPE_ERROR))?;
            let child_in = child.stdin.take();
            let (tx, rx) = mpsc::sync_channel(1);
            worker = Some(
                thread::Builder::new()
                    .spawn(move || {
                        // The receiver can go away at the deadline.
                        let _ = tx.send(read(child_out, child_in));
                    })
                    .map_err(|_| git_error(PROCESS_ERROR))?,
            );
            let result = rx.recv_timeout(self.time_left()?).map_err(|error| {
                git_error(match error {
                    RecvTimeoutError::Timeout => TIME_LIMIT,
                    RecvTimeoutError::Disconnected => PIPE_ERROR,
                })
            })??;
            if !self.wait_for_git(&mut child)?.success() {
                return Err(git_error(status_error));
            }
            Ok(result)
        })();
        let reaped = if result.is_err() {
            // Git may have exited already. Wait in either case to reap the child.
            let _ = child.kill();
            child
                .wait()
                .map(|_| ())
                .map_err(|_| git_error(PROCESS_ERROR))
        } else {
            Ok(())
        };
        if let Some(worker) = worker {
            finish_reader(worker)?;
        }
        reaped?;
        result
    }

    /// The time that is left.
    ///
    /// # Errors
    ///
    /// [`TIME_LIMIT`] when none is.
    pub fn time_left(&self) -> Result<Duration, MdsError> {
        self.bound
            .checked_sub(self.since.elapsed())
            .filter(|left| !left.is_zero())
            .ok_or_else(|| git_error(TIME_LIMIT))
    }

    fn wait_for_git(&self, child: &mut Child) -> Result<ExitStatus, MdsError> {
        // EOF does not mean that the child has exited.
        let attempts = self.time_left()?.as_nanos().div_ceil(CHILD_POLL.as_nanos());
        for _ in 0..=attempts {
            let remaining = self.time_left()?;
            if let Some(status) = child.try_wait().map_err(|_| git_error(PROCESS_ERROR))? {
                return Ok(status);
            }
            thread::sleep(remaining.min(CHILD_POLL));
        }
        Err(git_error(TIME_LIMIT))
    }
}

/// A helper can still own the pipe after the direct child exits.
fn finish_reader(worker: thread::JoinHandle<()>) -> Result<(), MdsError> {
    let start = Instant::now();
    let polls = READER_GRACE.as_nanos().div_ceil(CHILD_POLL.as_nanos());
    for _ in 0..=polls {
        if worker.is_finished() {
            return worker.join().map_err(|_| git_error(PIPE_ERROR));
        }
        let remaining = READER_GRACE.saturating_sub(start.elapsed());
        if remaining.is_zero() {
            break;
        }
        thread::sleep(remaining.min(CHILD_POLL));
    }
    Err(git_error(TIME_LIMIT))
}

/// An error of Git, with one of the fixed texts.
pub fn git_error(message: &'static str) -> MdsError {
    MdsError::Io {
        message: message.into(),
    }
}
