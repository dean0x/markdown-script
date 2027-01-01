//! Windows: a program that runs in a pseudo console, as in a window of its own. The test
//! reads what the console shows, types in it, and closes it as a person closes a window.

use std::env;
use std::ffi::{c_void, OsStr, OsString};
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::FromRawHandle as _;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{ClosePseudoConsole, CreatePseudoConsole, COORD, HPCON};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

/// The limit of each wait and of each program.
pub const LIMIT: Duration = Duration::from_secs(40);

/// A program that runs in a pseudo console. Its drop ends the program and the console.
pub struct Console {
    console: Option<HPCON>,
    process: HANDLE,
    /// The input of the console stays open as long as the console.
    input: File,
    /// All that the console wrote until now.
    output: Arc<Mutex<Vec<u8>>>,
    /// Ends with the output of the console.
    reader: JoinHandle<()>,
}

/// `text` without the escape sequences of a terminal.
fn without_sequences(text: &str) -> String {
    let mut plain = String::new();
    let mut chars = text.chars();
    while let Some(next) = chars.next() {
        if next != '\u{1b}' {
            plain.push(next);
            continue;
        }
        match chars.next() {
            // `ESC [`, up to its last character.
            Some('[') => {
                chars.find(|c| ('@'..='~').contains(c));
            }
            // `ESC ]`, the title of the window, up to BEL or `ESC \`.
            Some(']') => {
                let end = chars.find(|c| matches!(c, '\u{7}' | '\u{1b}'));
                if end == Some('\u{1b}') {
                    chars.next();
                }
            }
            _ => {}
        }
    }
    plain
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
        let dropped = ["RUST_BACKTRACE", "MDS_TEST_PANIC"];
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
    pub fn start(program: &Path, arguments: &str, folder: &Path, set: &[(&str, OsString)]) -> Self {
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
        let all = Arc::new(Mutex::new(Vec::new()));
        let written = Arc::clone(&all);
        let reader = thread::spawn(move || {
            let mut chunk = [0_u8; 4096];
            // A pipe whose writer is gone ends the read with an error.
            while let Ok(read @ 1..) = output.read(&mut chunk) {
                let mut all = written.lock().unwrap_or_else(PoisonError::into_inner);
                all.extend_from_slice(&chunk[..read]);
            }
        });

        let process = attached(program, arguments, folder, set, console);
        // The console has its own copies.
        close_handle(input_read);
        close_handle(output_write);
        Self {
            console: Some(console),
            process,
            input,
            output: all,
            reader,
        }
    }

    /// Close the console as a person closes its window, wait until the program ended, and
    /// give all that the console wrote.
    pub fn close(&mut self) -> String {
        let console = self.console.take().expect("the console is closed already");
        // The call can wait until the output is read and the program ended.
        let closing = thread::spawn(move || {
            // SAFETY: the console that `start` made, closed one time.
            unsafe { ClosePseudoConsole(console) };
        });
        assert!(self.ended(), "the program did not end after the close");
        until("the close of the console did not end", || {
            closing.is_finished() && self.reader.is_finished()
        });
        self.text()
    }

    /// Wait until the console shows `text`.
    #[track_caller]
    pub fn shows(&self, text: &str) {
        let end = Instant::now() + LIMIT;
        while !self.text().contains(text) {
            assert!(Instant::now() < end, "the console does not show {text:?}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Type `keys` as a person does: `\r` is the Enter key.
    pub fn type_keys(&mut self, keys: &str) {
        self.input.write_all(keys.as_bytes()).unwrap();
        self.input.flush().unwrap();
    }

    /// Wait for the end of the program, and give its exit code.
    #[track_caller]
    pub fn exit_code(&self) -> u32 {
        assert!(self.ended(), "the program did not end");
        let mut code = 0;
        // SAFETY: the handle stays open until the drop, and `code` is valid for the write.
        let done = unsafe { GetExitCodeProcess(self.process, &mut code) };
        assert_ne!(done, 0, "no exit code: {}", std::io::Error::last_os_error());
        code
    }

    /// What the console wrote until now, without its control sequences: one can come in the
    /// middle of a word.
    fn text(&self) -> String {
        let output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
        without_sequences(&String::from_utf8_lossy(&output))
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
pub fn until(what: &str, found: impl Fn() -> bool) {
    let end = Instant::now() + LIMIT;
    while !found() {
        assert!(Instant::now() < end, "{what}");
        thread::sleep(Duration::from_millis(10));
    }
}
