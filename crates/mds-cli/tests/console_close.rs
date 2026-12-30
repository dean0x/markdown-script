//! Windows: a close of the console window, proved with a real close event. A pseudo console
//! runs a program, and `ClosePseudoConsole` makes Windows send `CTRL_CLOSE_EVENT` to it.
#![cfg(windows)]

use std::env;
use std::ffi::{c_void, OsStr, OsString};
use std::fs::{self, File};
use std::io::Read as _;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::FromRawHandle as _;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{sync_channel, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{ClosePseudoConsole, CreatePseudoConsole, COORD, HPCON};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT,
    EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
    STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

/// The handler of `mds start`, so that a small program of this file can also use it.
#[path = "../src/live/console_close.rs"]
mod console_close;

/// The limit of each wait and of each program.
const LIMIT: Duration = Duration::from_secs(40);
/// Set for the small program of the control: `with` or `without` the handler.
const CONTROL: &str = "MDS_CLOSE_CONTROL";
/// The test that is the small program.
const PROGRAM: &str = "the_small_program_of_the_control";
/// How long the stop of the small program takes.
const SLOW_STOP: Duration = Duration::from_secs(1);

// ── A program in a pseudo console ───────────────────────────────────────────

/// A program that runs in a pseudo console. Its drop ends the program and the console.
struct Console {
    console: Option<HPCON>,
    process: HANDLE,
    /// The input of the console stays open as long as the console.
    _input: File,
    /// All that the console wrote, when its output ended.
    output: Receiver<Vec<u8>>,
}

/// The two ends of a new pipe: the one to read, and the one to write.
fn pipe() -> (HANDLE, HANDLE) {
    let (mut read, mut write) = (null_mut(), null_mut());
    // SAFETY: both pointers take one handle; no attributes and the default size.
    let made = unsafe { CreatePipe(&mut read, &mut write, null(), 0) };
    assert_ne!(made, 0, "no pipe: {}", std::io::Error::last_os_error());
    (read, write)
}

fn close_handle(handle: HANDLE) {
    // SAFETY: a handle that this file made and owns, closed one time.
    unsafe { CloseHandle(handle) };
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// The environment of this program, with `set` in the place of its names.
fn environment(set: &[(&str, OsString)]) -> Vec<u16> {
    let ours = |name: &OsStr| {
        let dropped = ["RUST_BACKTRACE", "MDS_TEST_PANIC", CONTROL];
        dropped.iter().any(|left| name.eq_ignore_ascii_case(left))
            || set.iter().any(|(set, _)| name.eq_ignore_ascii_case(set))
    };
    let kept = env::vars_os().filter(|(name, _)| !ours(name));
    let set = set
        .iter()
        .map(|(name, value)| (OsString::from(name), value.clone()));
    let mut block = Vec::new();
    for (mut line, value) in kept.chain(set) {
        line.push("=");
        line.push(value);
        block.extend(wide(&line));
    }
    block.push(0);
    block
}

impl Console {
    /// Start `program` with `arguments` in `folder`, attached to a new pseudo console.
    fn start(program: &Path, arguments: &str, folder: &Path, set: &[(&str, OsString)]) -> Self {
        let (input_read, input_write) = pipe();
        let (output_read, output_write) = pipe();
        let mut console: HPCON = 0;
        let size = COORD { X: 200, Y: 50 };
        // SAFETY: the two handles are the ends of the pipes above; the result goes into
        // `console`.
        let made = unsafe { CreatePseudoConsole(size, input_read, output_write, 0, &mut console) };
        assert_eq!(made, 0, "no pseudo console: {made:#x}");

        // SAFETY: each handle is new, and from here on its `File` alone owns it.
        let (input, mut output) = unsafe {
            (
                File::from_raw_handle(input_write),
                File::from_raw_handle(output_read),
            )
        };
        // The console waits for a reader of its output, so it has one from the start.
        let (ended, all) = sync_channel(1);
        thread::spawn(move || {
            let mut bytes = Vec::new();
            // A pipe whose writer is gone ends the read with an error.
            let _ = output.read_to_end(&mut bytes);
            let _ = ended.send(bytes);
        });

        let process = attached(program, arguments, folder, set, console);
        // The console has its own copies.
        close_handle(input_read);
        close_handle(output_write);
        Self {
            console: Some(console),
            process,
            _input: input,
            output: all,
        }
    }

    /// Close the console as a person closes its window, wait until the program ended, and
    /// give all that the console wrote.
    fn close(&mut self) -> String {
        let console = self.console.take().expect("the console is closed already");
        // The call can wait until the output is read and the program ended.
        let closing = thread::spawn(move || {
            // SAFETY: the console that `start` made, closed one time.
            unsafe { ClosePseudoConsole(console) };
        });
        assert!(self.ended(), "the program did not end after the close");
        let end = Instant::now() + LIMIT;
        while !closing.is_finished() {
            assert!(Instant::now() < end, "the close of the console did not end");
            thread::sleep(Duration::from_millis(10));
        }
        let output = self.output.recv_timeout(LIMIT).unwrap_or_default();
        String::from_utf8_lossy(&output).escape_debug().to_string()
    }

    /// Wait for the end of the program, at most [`LIMIT`].
    fn ended(&self) -> bool {
        let limit = u32::try_from(LIMIT.as_millis()).unwrap();
        // SAFETY: the handle of the process stays open until the drop.
        unsafe { WaitForSingleObject(self.process, limit) == WAIT_OBJECT_0 }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        // SAFETY: the handle of the program that this test started. A program that ended
        // already refuses the call.
        unsafe { TerminateProcess(self.process, 1) };
        close_handle(self.process);
        if let Some(console) = self.console.take() {
            // SAFETY: the console that `start` made, closed one time.
            unsafe { ClosePseudoConsole(console) };
        }
    }
}

/// Start the program attached to `console`, and give the handle of its process.
fn attached(
    program: &Path,
    arguments: &str,
    folder: &Path,
    set: &[(&str, OsString)],
    console: HPCON,
) -> HANDLE {
    let mut size = 0;
    // SAFETY: with no list the call only gives the size that a list of one needs.
    unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size) };
    // In words of the computer, so that the list is aligned.
    let mut list = vec![0_usize; size.div_ceil(size_of::<usize>())];
    let list = list.as_mut_ptr().cast::<c_void>();
    // SAFETY: `list` has the `size` bytes that the call above asked for.
    let made = unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) };
    assert_ne!(made, 0, "no list: {}", std::io::Error::last_os_error());
    // SAFETY: the value of this attribute is the console itself, which outlives the start.
    let set_console = unsafe {
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
            console as *const c_void,
            size_of::<HPCON>(),
            null_mut(),
            null(),
        )
    };
    assert_ne!(
        set_console,
        0,
        "no console: {}",
        std::io::Error::last_os_error()
    );

    // SAFETY: a structure of numbers and pointers, for which zero is a value.
    let mut startup: STARTUPINFOEXW = unsafe { zeroed() };
    startup.StartupInfo.cb = u32::try_from(size_of::<STARTUPINFOEXW>()).unwrap();
    // No handle of this test, so that the program takes those of its console.
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
    startup.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
    startup.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
    startup.lpAttributeList = list;

    let mut line = OsString::from("\"");
    line.push(program);
    line.push("\" ");
    line.push(arguments);
    let mut line = wide(&line);
    let block = environment(set);
    let folder = wide(folder.as_os_str());
    // SAFETY: a structure of numbers and handles, which the call fills.
    let mut process: PROCESS_INFORMATION = unsafe { zeroed() };
    // SAFETY: each text ends with a zero, the block of the environment with two, and all
    // live until the call returns. No handle of this test is inherited.
    let started = unsafe {
        CreateProcessW(
            null(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            block.as_ptr().cast(),
            folder.as_ptr(),
            &startup.StartupInfo,
            &mut process,
        )
    };
    let error = std::io::Error::last_os_error();
    // SAFETY: the list that was made above, deleted one time.
    unsafe { DeleteProcThreadAttributeList(list) };
    assert_ne!(started, 0, "{} did not start: {error}", program.display());
    close_handle(process.hThread);
    process.hProcess
}

/// Wait until `found` holds, at most [`LIMIT`].
#[track_caller]
fn until(what: &str, found: impl Fn() -> bool) {
    let end = Instant::now() + LIMIT;
    while !found() {
        assert!(Instant::now() < end, "{what}");
        thread::sleep(Duration::from_millis(10));
    }
}

// ── `mds start` ─────────────────────────────────────────────────────────────

#[test]
fn a_close_of_the_console_window_writes_the_stop_text_of_each_page() {
    let temp = tempfile::tempdir().unwrap();
    let notes = temp.path().join("notes");
    fs::create_dir_all(notes.join("_templates")).unwrap();
    let pages: Vec<String> = (0..20).map(|page| format!("p{page}")).collect();
    for page in &pages {
        let template = notes.join("_templates").join(format!("{page}.mds"));
        fs::write(template, "alpha\n").unwrap();
    }
    // A home of its own, so the real state folder is not touched.
    let home = temp.path().join("home");
    fs::create_dir_all(home.join("local")).unwrap();
    let set = [
        ("HOME", home.clone().into_os_string()),
        ("LOCALAPPDATA", home.join("local").into_os_string()),
        ("NO_COLOR", OsString::from("1")),
    ];
    let mds = PathBuf::from(env!("CARGO_BIN_EXE_mds"));
    let mut console = Console::start(&mds, "start notes", temp.path(), &set);

    let text =
        |page: &String| fs::read_to_string(notes.join(format!("{page}.md"))).unwrap_or_default();
    until("the pages are not live", || {
        pages.iter().all(|page| text(page).contains("alpha"))
    });
    for page in &pages {
        assert!(!text(page).contains("NOT LIVE since"), "{}", text(page));
    }

    let output = console.close();
    for page in &pages {
        let text = text(page);
        assert!(
            text.contains("NOT LIVE since") && text.contains("alpha"),
            "{page} has no stop text:\n{text}\nThe console wrote:\n{output}"
        );
    }
}

// ── The control ─────────────────────────────────────────────────────────────

/// Not a test of its own: the small program of the control, which runs only when
/// [`CONTROL`] is set. It takes a stop as `mds start` does, and its stop takes
/// [`SLOW_STOP`] before it writes its file.
#[test]
fn the_small_program_of_the_control() {
    let Ok(handler) = env::var(CONTROL) else {
        return;
    };
    let (sent, signals) = sync_channel(1);
    let signal = sent.clone();
    ctrlc::set_handler(move || {
        let _ = signal.try_send(());
    })
    .unwrap();
    // After `ctrlc`, as in `mds start`.
    let _run = (handler == "with").then(|| console_close::take(sent).unwrap());
    fs::write("ready", "").unwrap();
    signals.recv_timeout(LIMIT).expect("no stop came");
    thread::sleep(SLOW_STOP);
    fs::write("stopped", "").unwrap();
}

/// Whether the small program wrote the end of its stop after the close of its console.
fn finishes_its_stop(handler: &str) -> bool {
    let temp = tempfile::tempdir().unwrap();
    let set = [(CONTROL, OsString::from(handler))];
    let arguments = format!("--exact {PROGRAM} --nocapture");
    let program = env::current_exe().unwrap();
    let mut console = Console::start(&program, &arguments, temp.path(), &set);
    until(
        "the control did not run: the small program is not ready",
        || temp.path().join("ready").exists(),
    );
    console.close();
    temp.path().join("stopped").exists()
}

#[test]
fn only_the_handler_of_the_close_gives_the_stop_its_time() {
    assert!(
        !finishes_its_stop("without"),
        "the control did not run: a close did not end a program with no handler of ours"
    );
    assert!(
        finishes_its_stop("with"),
        "the handler did not wait for the stop"
    );
}
