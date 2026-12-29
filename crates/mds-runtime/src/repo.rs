//! A Git program, run against one deadline: its environment, its pipes, and its end.
//! And what Git says about the pages of a live folder.
//!
//! A folder with no `.git` in it or above it needs no Git. Else a page is admitted only
//! when Git says that it ignores the page and tracks no file of that name, also with
//! other capitals. Each failure of Git admits no page. An answer holds while the index,
//! the exclude file and the ignore files on the way to the page are unchanged.
//!
//! The exclude file is written only in the repository of the folder: a `.git` entry can
//! name the data of another one.
//!
//! No error names a path or shows what Git wrote.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::process::ChildStdin;
use std::process::ChildStdout;
use std::process::Command;
use std::process::ExitStatus;
use std::process::Stdio;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use mds::MdsError;

use crate::exclude;
use crate::notice::last_line_template;
use crate::publish::MAX_LOOK_BYTES;
use crate::state::LiveFolder;
use crate::text::{io_cause, safe_inline};
use crate::write::{read_capped, CappedRead, PrivateIo, WriteTarget};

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
type Setup = Arc<dyn Fn(&mut Command) + Send + Sync>;

/// Whose Git commands these are.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    /// Reads of revision trees, in the repository that the environment names.
    Revisions,
    /// Questions about a live folder, only about the repository that holds it.
    LiveFolder,
}

/// Git commands against one deadline.
pub struct GitProcess {
    program: OsString,
    since: Instant,
    bound: Duration,
    purpose: Use,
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
            purpose: Use::Revisions,
            setup: None,
        }
    }

    /// Change each command with `setup` before the settings of this module.
    pub fn set_up(&mut self, setup: impl Fn(&mut Command) + Send + Sync + 'static) {
        self.setup = Some(Arc::new(setup));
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
        dir: Option<&Path>,
        args: &[&str],
        stdin: Stdio,
        status_error: &'static str,
        read: impl FnOnce(ChildStdout, Option<ChildStdin>) -> Result<T, MdsError> + Send + 'static,
    ) -> Result<T, MdsError> {
        self.run_accepting(&[0], dir, args, stdin, status_error, read)
    }

    /// [`GitProcess::run_git`], where each of the exit codes `codes` is a success.
    fn run_accepting<T: Send + 'static>(
        &self,
        codes: &[i32],
        dir: Option<&Path>,
        args: &[&str],
        stdin: Stdio,
        status_error: &'static str,
        read: impl FnOnce(ChildStdout, Option<ChildStdin>) -> Result<T, MdsError> + Send + 'static,
    ) -> Result<T, MdsError> {
        self.time_left()?;
        let mut cmd = Command::new(&self.program);
        // The variables of this program that point Git elsewhere go first, so that the
        // host can still set them.
        if self.purpose == Use::LiveFolder {
            for (key, _) in std::env::vars_os() {
                if points_elsewhere(&key) {
                    cmd.env_remove(key);
                }
            }
        }
        if let Some(setup) = &self.setup {
            setup(&mut cmd);
        }
        // An older Git has no switch. A question about names rarely needs an object.
        if self.purpose == Use::Revisions {
            cmd.arg("--no-lazy-fetch");
        }
        cmd.args(["-c", "core.fsmonitor=false"]);
        if let Some(dir) = dir {
            cmd.arg("-C").arg(dir);
        }
        cmd.args(args)
            .envs([
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_OPTIONAL_LOCKS", "0"),
                ("GIT_NO_REPLACE_OBJECTS", "1"),
                ("GIT_NO_LAZY_FETCH", "1"),
                // The empty list permits no protocol: each command only reads what is here.
                ("GIT_ALLOW_PROTOCOL", ""),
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
        self.collect_codes(codes, child, status_error, read)
    }

    /// Give the pipes of `child` to `read` and wait for its end, all within the time.
    ///
    /// # Errors
    ///
    /// As [`GitProcess::run_git`]; the child is then killed and reaped.
    pub fn collect_child<T: Send + 'static>(
        &self,
        child: Child,
        status_error: &'static str,
        read: impl FnOnce(ChildStdout, Option<ChildStdin>) -> Result<T, MdsError> + Send + 'static,
    ) -> Result<T, MdsError> {
        self.collect_codes(&[0], child, status_error, read)
    }

    fn collect_codes<T: Send + 'static>(
        &self,
        codes: &[i32],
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
            let code = self.wait_for_git(&mut child)?.code();
            if !code.is_some_and(|code| codes.contains(&code)) {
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

// ── The repository of a live folder ─────────────────────────────────────────

/// The most bytes that a question about one place reads.
const MAX_PLACE_BYTES: u64 = 64 * 1024;
/// The largest config file of a repository that is read.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// The most bytes of names that Git gives back.
const MAX_NAMES_BYTES: u64 = 64 * 1024 * 1024;
/// The most times that a question is asked while the Git files change.
const MAX_QUESTIONS: u32 = 3;

const NO_PLACE: &str = "Git can not tell where the repository of the folder is";
const NO_IGNORE_ANSWER: &str = "Git can not tell which names it ignores";
const NO_TRACKED_ANSWER: &str = "Git can not tell which files it tracks";
const NOT_IGNORED: &str = "Git does not ignore the page: a rule with `!` in a .gitignore \
                           file or in an exclude file can cause this";
const TRACKED: &str = "Git tracks a file with this name";
const NESTED: &str = "a Git repository is inside the folder, on the way to the page";
const NOT_A_PATTERN: &str = "the folder path can not be written as a Git pattern";
const CHANGED: &str = "the Git files changed each time Git was asked";
const LINKED: &str = "a folder on the way to the page is a link";
const OUTSIDE_TREE: &str = "the folder is not in the work tree that Git names";
const NOT_OF_TREE: &str = "the repository is outside the work tree and does not name it";
const NO_CONFIG: &str = "Git can not read the config file of the repository";

/// Whether the variable `key` can point Git at another repository, or change how it
/// reads names.
fn points_elsewhere(key: &OsStr) -> bool {
    let key = key.as_encoded_bytes().to_ascii_uppercase();
    matches!(
        key.as_slice(),
        b"GIT_DIR"
            | b"GIT_WORK_TREE"
            | b"GIT_INDEX_FILE"
            | b"GIT_COMMON_DIR"
            | b"GIT_OBJECT_DIRECTORY"
            | b"GIT_ALTERNATE_OBJECT_DIRECTORIES"
            | b"GIT_NAMESPACE"
            | b"GIT_CEILING_DIRECTORIES"
            | b"GIT_LITERAL_PATHSPECS"
            | b"GIT_GLOB_PATHSPECS"
            | b"GIT_NOGLOB_PATHSPECS"
            | b"GIT_ICASE_PATHSPECS"
            | b"GIT_CONFIG"
    ) || key.starts_with(b"GIT_CONFIG_")
}

/// How the writer of a live folder runs Git.
#[derive(Clone)]
pub struct GitProgram {
    program: OsString,
    setup: Option<Setup>,
}

impl Default for GitProgram {
    /// The `git` of the path.
    fn default() -> Self {
        Self::new("git")
    }
}

impl GitProgram {
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Self {
            program: program.as_ref().to_owned(),
            setup: None,
        }
    }

    /// Change each command with `setup`.
    #[must_use]
    pub fn set_up(mut self, setup: impl Fn(&mut Command) + Send + Sync + 'static) -> Self {
        self.setup = Some(Arc::new(setup));
        self
    }

    /// The commands of one question.
    fn process(&self) -> GitProcess {
        let mut process = GitProcess::new(&self.program, GIT_PHASE_BOUND);
        process.purpose = Use::LiveFolder;
        process.setup.clone_from(&self.setup);
        process
    }
}

/// Whether something is at the name `.git` in `folder`. A look that fails says yes.
fn has_git_entry(folder: &Path) -> bool {
    !matches!(
        fs::symlink_metadata(folder.join(".git")),
        Err(e) if e.kind() == io::ErrorKind::NotFound
    )
}

/// Whether `folder`, or a folder above it, has an entry `.git`.
#[must_use]
pub fn in_repository(folder: &Path) -> bool {
    folder.ancestors().any(has_git_entry)
}

/// Why Git can not be asked about the page `page` of `folder`: a folder on the way is
/// a link, or it has an entry `.git`. Git stops at a path below a link, and with it the
/// whole question.
pub(crate) fn barred(folder: &Path, page: &str) -> Option<&'static str> {
    page.match_indices('/').find_map(|(end, _)| {
        let way = folder.join(&page[..end]);
        if fs::symlink_metadata(&way).is_ok_and(|meta| meta.is_symlink()) {
            Some(LINKED)
        } else if has_git_entry(&way) {
            Some(NESTED)
        } else {
            None
        }
    })
}

/// A file as it was at one look: `None` for a file that is not there.
#[derive(Clone, PartialEq, Eq)]
pub struct FileStamp(Option<(u64, Option<SystemTime>, [u64; 4])>);

impl FileStamp {
    #[must_use]
    pub fn of(path: &Path) -> Self {
        fs::metadata(path).map_or(Self(None), |meta| Self::of_meta(&meta))
    }

    /// The stamp of a file whose metadata is `meta`.
    #[must_use]
    pub(crate) fn of_meta(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt as _;
            [
                meta.dev(),
                meta.ino(),
                meta.ctime().unsigned_abs(),
                meta.ctime_nsec().unsigned_abs(),
            ]
        };
        #[cfg(not(unix))]
        let identity = [0; 4];
        Self(Some((meta.len(), meta.modified().ok(), identity)))
    }

    /// The size of the file; `None` for a file that is not there.
    #[must_use]
    pub fn bytes(&self) -> Option<u64> {
        self.0.map(|(bytes, ..)| bytes)
    }
}

/// The files that decide an answer, each as it was when Git was asked.
type Watched = Vec<(PathBuf, FileStamp)>;

/// What Git says about one page.
pub struct Admission {
    /// `Ok`: Git ignores the page and tracks no file of its name. Else the reason.
    pub answer: Result<(), String>,
    watched: Watched,
}

impl Admission {
    /// [`Admission::holds`], where `now` keeps each look at a file, so that pages with
    /// the same files share it.
    pub(crate) fn holds_in(&self, now: &mut HashMap<PathBuf, FileStamp>) -> bool {
        self.watched.iter().all(|(path, stamp)| {
            let looked = now
                .entry(path.clone())
                .or_insert_with(|| FileStamp::of(path));
            looked == stamp
        })
    }

    /// Whether the files that decided the answer are unchanged.
    #[must_use]
    pub fn holds(&self) -> bool {
        self.watched
            .iter()
            .all(|(path, stamp)| FileStamp::of(path) == *stamp)
    }
}

/// The answers of one question.
pub struct Answers {
    pub pages: HashMap<String, Admission>,
    /// The index of the repository, when Git told where it is.
    pub index: Option<PathBuf>,
    /// The reason that admitted no page at all.
    pub failed: Option<String>,
}

/// What to ask.
pub struct Question<'a> {
    /// The live folder.
    pub folder: &'a Path,
    /// The ID of the folder in the exclude file.
    pub id: &'a str,
    /// The pages to ask about.
    pub pages: &'a BTreeSet<String>,
    /// The pages that the block of the exclude file names.
    pub block: &'a BTreeSet<String>,
    /// Runs after Git was asked, and before the Git files are looked at again: for a
    /// test.
    pub during: &'a dyn Fn(),
}

/// Where the repository of a live folder is.
struct Place {
    top: PathBuf,
    /// The folder from the top: empty, or with `/` at its end.
    prefix: String,
    /// The real path of the folder that holds the exclude file.
    common: PathBuf,
    index: PathBuf,
}

/// Bring the block of the exclude file up to date, and ask Git about all pages in one go.
/// The folder is in a repository.
#[must_use]
pub fn ask(git: &GitProgram, question: &Question<'_>) -> Answers {
    let process = git.process();
    let mut index = None;
    let mut answered = || -> Result<HashMap<String, Admission>, String> {
        let place = locate(&process, question.folder)?;
        index = Some(place.index.clone());
        ask_at(&process, &place, question)
    };
    let mut failed = None;
    let pages = answered().unwrap_or_else(|why| {
        failed = Some(why.clone());
        let refused = |page: &String| {
            let admission = Admission {
                answer: Err(why.clone()),
                watched: Vec::new(),
            };
            (page.clone(), admission)
        };
        question.pages.iter().map(refused).collect()
    });
    Answers {
        pages,
        index,
        failed,
    }
}

/// Whether a name of the block stays for the file `path`: it is a live page, or it can
/// not be read. Git must not report a page, and with it its values, only because a look
/// at it failed.
fn keeps_its_name(path: &Path) -> bool {
    match read_capped(&WriteTarget::as_typed(path.to_owned()), MAX_LOOK_BYTES) {
        Ok(Some(CappedRead::Bytes { bytes, .. })) => last_line_template(&bytes).is_some(),
        Ok(None) | Err(PrivateIo::Link | PrivateIo::NotAFile) => false,
        Ok(Some(CappedRead::TooLarge)) | Err(_) => true,
    }
}

/// Bring the block of `folder` up to date when no program keeps it: a name stays only for
/// a live page. A folder in no repository asks Git nothing, and an exclude file with no
/// block is not written.
///
/// # Errors
///
/// The reason, with no path.
pub fn free_names(git: &GitProgram, folder: &LiveFolder) -> Result<(), String> {
    if !in_repository(folder.path()) {
        return Ok(());
    }
    let place = locate(&git.process(), folder.path())?;
    let is_live = |name: &str| keeps_its_name(&place.top.join(name));
    exclude::free_names(&place.common, &folder.id(), &place.prefix, &is_live)
}

fn ask_at(
    process: &GitProcess,
    place: &Place,
    question: &Question<'_>,
) -> Result<HashMap<String, Admission>, String> {
    let is_live = |name: &str| keeps_its_name(&place.top.join(name));
    exclude::write_block(
        &place.common,
        question.id,
        &place.prefix,
        question.block,
        &is_live,
        &mut || {},
    )?;
    let names: Vec<(&String, String)> = question
        .pages
        .iter()
        .map(|page| (page, format!("{}{page}.md", place.prefix)))
        .collect();
    for _ in 0..MAX_QUESTIONS {
        let before: Vec<Watched> = question
            .pages
            .iter()
            .map(|page| place.watched(page))
            .collect();
        let barred: Vec<Option<&str>> = names
            .iter()
            .map(|(page, _)| barred(question.folder, page))
            .collect();
        let asked = names.iter().zip(&barred);
        let asked = asked.filter_map(|((_, name), why)| why.is_none().then_some(name));
        let ignored = ignored(process, place, asked)?;
        let tracked = tracked(process, place)?;
        (question.during)();
        let unchanged = before.iter().all(|watched| {
            watched
                .iter()
                .all(|(path, stamp)| FileStamp::of(path) == *stamp)
        });
        if !unchanged {
            continue;
        }
        return Ok(names
            .iter()
            .zip(before)
            .zip(barred)
            .map(|(((page, name), watched), barred)| {
                let answer = if let Some(why) = barred {
                    Err(why.to_owned())
                } else if !ignored.contains(name) {
                    Err(NOT_IGNORED.to_owned())
                } else if tracked.contains(&name.to_lowercase()) {
                    Err(TRACKED.to_owned())
                } else {
                    Ok(())
                };
                ((*page).clone(), Admission { answer, watched })
            })
            .collect());
    }
    Err(CHANGED.to_owned())
}

impl Place {
    /// The index, the exclude file and each `.gitignore` from the top to the folder of
    /// the page, as they are now.
    fn watched(&self, page: &str) -> Watched {
        let name = format!("{}{page}", self.prefix);
        let folders = name.match_indices('/').map(|(end, _)| &name[..end]);
        let ignores = std::iter::once("")
            .chain(folders)
            .map(|folder| self.top.join(folder).join(".gitignore"));
        [self.index.clone(), self.common.join(exclude::FILE)]
            .into_iter()
            .chain(ignores)
            .map(|path| {
                let stamp = FileStamp::of(&path);
                (path, stamp)
            })
            .collect()
    }
}

/// The text of an error of a run of Git.
fn reason(error: MdsError) -> String {
    match error {
        MdsError::Io { message } => message,
        other => other.to_string(),
    }
}

/// Read at most `cap` bytes of what a command says.
fn all_of(out: ChildStdout, cap: u64) -> Result<Vec<u8>, MdsError> {
    let mut bytes = Vec::new();
    out.take(cap + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| git_error(PIPE_ERROR))?;
    if bytes.len() as u64 > cap {
        return Err(git_error(PIPE_ERROR));
    }
    Ok(bytes)
}

fn locate(process: &GitProcess, folder: &Path) -> Result<Place, String> {
    let written = folder
        .to_str()
        .ok_or_else(|| format!("{NOT_A_PATTERN}: it is not UTF-8"))?;
    if written.contains(['\n', '\r']) {
        return Err(format!("{NOT_A_PATTERN}: it has a line break"));
    }
    let args = [
        "rev-parse",
        "--show-toplevel",
        "--show-prefix",
        "--git-dir",
        "--git-common-dir",
        "--git-path",
        "index",
    ];
    let said = process
        .run_git(Some(folder), &args, Stdio::null(), NO_PLACE, |out, _| {
            all_of(out, MAX_PLACE_BYTES)
        })
        .map_err(reason)?;
    let said = String::from_utf8(said).map_err(|_| NO_PLACE.to_owned())?;
    let lines: Vec<&str> = said.split('\n').collect();
    let [top, prefix, own, common, index, ""] = lines[..] else {
        return Err(NO_PLACE.to_owned());
    };
    if !Path::new(top).is_absolute() {
        return Err(NO_PLACE.to_owned());
    }
    // Git names these from the folder that it was run in.
    let common = common_folder(
        process,
        folder,
        Path::new(top),
        &folder.join(own),
        &folder.join(common),
    )?;
    Ok(Place {
        top: PathBuf::from(top),
        prefix: prefix.to_owned(),
        common,
        index: folder.join(index),
    })
}

/// The real path of the folder `common`, only when it is of the repository of `folder`:
/// it is in the work tree `top`, or it names that work tree, as for a linked worktree
/// with the Git folder `own` and for a submodule.
fn common_folder(
    process: &GitProcess,
    folder: &Path,
    top: &Path,
    own: &Path,
    common: &Path,
) -> Result<PathBuf, String> {
    let real = |path: &Path| {
        fs::canonicalize(path).map_err(|e| exclude::refused(&safe_inline(io_cause(&e))))
    };
    let top = real(top)?;
    // A `.git` file can lead Git to a work tree elsewhere.
    if !real(folder)?.starts_with(&top) {
        return Err(exclude::refused(OUTSIDE_TREE));
    }
    let (own, common) = (real(own)?, real(common)?);
    if common.starts_with(&top)
        || is_linked_worktree(&top, &own, &common)
        || is_submodule(process, folder, &top, &common)?
    {
        Ok(common)
    } else {
        Err(exclude::refused(NOT_OF_TREE))
    }
}

/// Whether `own` is the folder of a linked worktree in `common`, and its `gitdir` file
/// names the `.git` file of the work tree `top`. All three are real paths.
fn is_linked_worktree(top: &Path, own: &Path, common: &Path) -> bool {
    let dot_git = top.join(".git");
    own.parent() == Some(&common.join("worktrees"))
        && fs::symlink_metadata(&dot_git).is_ok_and(|meta| meta.is_file())
        && text_of(&own.join("gitdir"), MAX_PLACE_BYTES).is_some_and(|text| {
            let named = own.join(text.trim_end_matches(['\n', '\r']));
            fs::canonicalize(named).is_ok_and(|named| named == dot_git)
        })
}

/// Whether the config file of `common` names `top` as its work tree, as that of a
/// submodule does. Both are real paths.
fn is_submodule(
    process: &GitProcess,
    folder: &Path,
    top: &Path,
    common: &Path,
) -> Result<bool, String> {
    let Some(config) = text_of(&common.join("config"), MAX_CONFIG_BYTES) else {
        return Ok(false);
    };
    // Git reads the text from its input: this one file, with no includes.
    let args = [
        "config",
        "--file",
        "-",
        "--no-includes",
        "--null",
        "--get",
        "core.worktree",
    ];
    // Exit code 1: the file does not name a work tree.
    let said = process
        .run_accepting(
            &[0, 1],
            Some(folder),
            &args,
            Stdio::piped(),
            NO_CONFIG,
            move |out, child_in| exchange(out, child_in, config.as_bytes(), MAX_PLACE_BYTES),
        )
        .map_err(|error| exclude::refused(&reason(error)))?;
    Ok(said
        .split(|byte| *byte == 0)
        .next()
        .and_then(|tree| std::str::from_utf8(tree).ok())
        .filter(|tree| !tree.is_empty())
        .is_some_and(|tree| fs::canonicalize(common.join(tree)).is_ok_and(|tree| tree == top)))
}

/// The text of the regular file `path`, which is not a link and has at most `cap` bytes.
fn text_of(path: &Path, cap: u64) -> Option<String> {
    match read_capped(&WriteTarget::as_typed(path.to_owned()), cap) {
        Ok(Some(CappedRead::Bytes { bytes, .. })) => String::from_utf8(bytes).ok(),
        _ => None,
    }
}

/// Send `input` to Git and read at most `cap` bytes of its answer.
fn exchange(
    out: ChildStdout,
    child_in: Option<ChildStdin>,
    input: &[u8],
    cap: u64,
) -> Result<Vec<u8>, MdsError> {
    let mut child_in = child_in.ok_or_else(|| git_error(PIPE_ERROR))?;
    // Git can answer while it reads, so both pipes are served at one time.
    thread::scope(|scope| {
        let sent = scope.spawn(move || child_in.write_all(input));
        let said = all_of(out, cap);
        let sent = sent.join().map_err(|_| git_error(PIPE_ERROR))?;
        sent.map_err(|_| git_error(PIPE_ERROR))?;
        said
    })
}

/// The names of `names` that Git ignores, whatever the index holds.
fn ignored<'a>(
    process: &GitProcess,
    place: &Place,
    names: impl Iterator<Item = &'a String>,
) -> Result<HashSet<String>, String> {
    let mut input = Vec::new();
    for name in names {
        input.extend_from_slice(name.as_bytes());
        input.push(0);
    }
    let args = ["check-ignore", "-z", "--stdin", "--no-index"];
    // Exit code 1: no name is ignored.
    let said = process
        .run_accepting(
            &[0, 1],
            Some(&place.top),
            &args,
            Stdio::piped(),
            NO_IGNORE_ANSWER,
            move |out, child_in| exchange(out, child_in, &input, MAX_NAMES_BYTES),
        )
        .map_err(reason)?;
    Ok(names_of(&said))
}

/// The files that Git tracks in the folder, in lower case, from the top. The folder is
/// matched without capitals.
fn tracked(process: &GitProcess, place: &Place) -> Result<HashSet<String>, String> {
    let folder = format!(":(top,icase,literal){}", place.prefix);
    let mut args = vec!["ls-files", "-z", "--full-name"];
    if !place.prefix.is_empty() {
        args.extend(["--", &folder]);
    }
    let said = process
        .run_git(
            Some(&place.top),
            &args,
            Stdio::null(),
            NO_TRACKED_ANSWER,
            |out, _| all_of(out, MAX_NAMES_BYTES),
        )
        .map_err(reason)?;
    Ok(names_of(&said)
        .into_iter()
        .map(|name| name.to_lowercase())
        .collect())
}

/// The names of a list with a NUL after each. A name that is not UTF-8 names no page.
fn names_of(said: &[u8]) -> HashSet<String> {
    said.split(|byte| *byte == 0)
        .filter_map(|name| std::str::from_utf8(name).ok())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}
