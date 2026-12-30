//! `mds secret`: the secrets of a user. A value comes from the terminal with its echo off,
//! or from standard input. It is never an argument, and no line of this command holds it or
//! repeats a word that may be one.

use std::ffi::OsString;
use std::io::{IsTerminal as _, Read as _};
use std::time::Duration;

use mds::{Origin, SecretValue, MAX_HEADER_VALUE_BYTES};
use mds_runtime::secrets::{https_origin, is_name, SecretError, SecretStore};
use mds_runtime::state::StateFolder;

use crate::output::{ewriteln, safe_inline, write_stdout};

#[derive(clap::Subcommand)]
pub(crate) enum SecretCommand {
    /// Set a secret for one https origin. The value is asked for, or read from standard input
    #[command(
        after_help = "A value is never an argument. At a terminal it is asked for and not shown.\n\nExamples:\n  mds secret set KEY --for https://api.example                  Ask for the value\n  password-tool get key | mds secret set KEY --for https://api.example   Read it from a program"
    )]
    Set {
        /// Letters, digits and `_`, as a template names it
        name: String,
        /// The one https origin that gets the value
        #[arg(long = "for", value_name = "ORIGIN")]
        origin: String,
    },
    /// Show the name and the origin of each secret, never a value
    List,
    /// Remove a secret
    Remove {
        /// The name of the secret
        name: String,
    },
}

/// Whether an error about the arguments `args` of `program` can repeat a value of a
/// secret: `secret` is one of them, and the first word that is no flag, or the word after
/// `help`, is no other command. A value can stand before the word `secret`.
pub(crate) fn can_repeat_a_value(
    args: impl IntoIterator<Item = OsString>,
    program: &clap::Command,
) -> bool {
    let args: Vec<OsString> = args.into_iter().collect();
    let mut words = args
        .iter()
        .filter(|word| !word.as_encoded_bytes().starts_with(b"-"));
    let first = match words.next() {
        Some(help) if help == "help" => words.next(),
        other => other,
    };
    let of_another_command = first.is_some_and(|first| {
        program
            .get_subcommands()
            .filter(|command| command.get_name() != "secret")
            .any(|command| {
                first == command.get_name() || command.get_all_aliases().any(|alias| first == alias)
            })
    });
    !of_another_command && args.iter().any(|word| word == "secret")
}

/// Say that the arguments are wrong. It repeats none of them, since one may be a value.
/// The result is the exit code.
pub(crate) fn tell_wrong_use() -> i32 {
    ewriteln!(
        "error: `mds secret` does not take these arguments. A value is never an argument: \
         `mds secret set NAME --for https://api.example` asks for it and shows nothing.\n\
         If you typed a value on the command line, it can stay in the history of your shell. \
         The safe way is to get a new value from its service, and to set that one.\n\n\
         Usage: mds secret set NAME --for ORIGIN\n       \
         mds secret list\n       \
         mds secret remove NAME"
    );
    2
}

/// Say that `--for` does not name an origin, without its text. The result is the exit code.
fn tell_wrong_origin() -> i32 {
    ewriteln!(
        "error: `--for` takes an https origin only, such as `https://api.example`: no path, \
         no query, no user and no password.\n\
         If you typed a value on the command line, it can stay in the history of your shell. \
         The safe way is to get a new value from its service, and to set that one."
    );
    2
}

/// Run `mds secret`. The result is the exit code.
pub(crate) fn run_secret(command: SecretCommand, quiet: bool) -> i32 {
    let done = match command {
        SecretCommand::Set { name, origin } => {
            if !is_name(&name) {
                return tell_wrong_use();
            }
            let Some(origin) = https_origin(&origin) else {
                return tell_wrong_origin();
            };
            set_secret_value(&name, &origin, quiet)
        }
        SecretCommand::List => list_secrets(),
        SecretCommand::Remove { name } => {
            if !is_name(&name) {
                return tell_wrong_use();
            }
            remove_named_secret(&name, quiet)
        }
    };
    match done {
        Ok(()) => 0,
        Err(why) => {
            ewriteln!("error: {}", safe_inline(why));
            1
        }
    }
}

fn environment(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

/// The store, with its state folder made when it is missing.
fn made_store() -> Result<SecretStore, String> {
    let state = StateFolder::open(environment).map_err(|error| error.to_string())?;
    Ok(SecretStore::of(&state))
}

/// The store when there is a state folder: nothing is made.
fn found_store() -> Result<Option<SecretStore>, String> {
    let state = StateFolder::look(environment).map_err(|error| error.to_string())?;
    Ok(state.map(|state| SecretStore::of(&state)))
}

fn said(error: SecretError) -> String {
    error.to_string()
}

fn set_secret_value(name: &str, origin: &Origin, quiet: bool) -> Result<(), String> {
    let store = made_store()?;
    let listed = store.list().map_err(said)?;
    let there = listed.into_iter().find(|one| one.name == name);
    let typed = std::io::stdin().is_terminal();
    // A secret that is there is replaced only after a yes, before the value is typed.
    let replaces = match there {
        None => None,
        Some(one) if typed && std::io::stderr().is_terminal() => {
            crate::output::ewrite!(
                "The secret `{}` is set for {}. Replace it? [y/N] ",
                safe_inline(name),
                safe_inline(&one.origin)
            );
            if !crate::live::typed_yes() {
                return Err("nothing is changed".to_owned());
            }
            Some(one.origin)
        }
        Some(one) => {
            return Err(format!(
                "the secret `{name}` is set, for {}. Nothing is changed. To set another value, \
                 run `mds secret remove {name}` first.",
                one.origin
            ))
        }
    };
    let bytes = if typed {
        let prompt = format!(
            "Type or paste the value of the secret `{name}` for {origin}, and press Enter. \
             Nothing is shown: "
        );
        terminal::hidden_line(&prompt, MAX_HEADER_VALUE_BYTES + 1)?
    } else {
        piped_value()?
    };
    if bytes.len() > MAX_HEADER_VALUE_BYTES {
        return Err(said(SecretError::TooLong));
    }
    let value = String::from_utf8(bytes)
        .ok()
        .and_then(|text| SecretValue::new(text).ok())
        .ok_or_else(|| said(SecretError::Value))?;
    store
        .set_secret(name, origin, value, replaces.as_ref())
        .map_err(said)?;
    if !quiet {
        ewriteln!(
            "Set the secret `{}` for {}.",
            safe_inline(name),
            safe_inline(origin)
        );
    }
    Ok(())
}

/// All of standard input, with one line end removed. A longer input is not read to its
/// end: its length alone refuses it.
fn piped_value() -> Result<Vec<u8>, String> {
    let limit = MAX_HEADER_VALUE_BYTES as u64 + 3;
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(limit)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("the value can not be read: {}", error.kind()))?;
    Ok(without_line_end(bytes))
}

fn without_line_end(mut bytes: Vec<u8>) -> Vec<u8> {
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    bytes
}

fn list_secrets() -> Result<(), String> {
    let listed = match found_store()? {
        Some(store) => store.list().map_err(said)?,
        None => Vec::new(),
    };
    let mut lines = String::new();
    for one in &listed {
        lines.push_str(&safe_inline(format!("{}  {}", one.name, one.origin)));
        lines.push('\n');
    }
    if listed.is_empty() {
        lines.push_str(
            "No secret is set. `mds secret set NAME --for https://api.example` sets one.\n",
        );
    }
    write_stdout(lines.as_bytes())
        .into_batch_result()
        .map_err(|error| error.to_string())
}

fn remove_named_secret(name: &str, quiet: bool) -> Result<(), String> {
    let store = found_store()?.ok_or_else(|| said(SecretError::Unknown))?;
    store.remove_secret(name).map_err(said)?;
    if !quiet {
        ewriteln!("Removed the secret `{}`.", safe_inline(name));
    }
    Ok(())
}

const NO_HIDING: &str = "the echo of this terminal can not be turned off, so nothing is read";
const MORE_LINES: &str = "the value has more than one line, nothing is changed";
/// The longest that the rest of a paste is read, also while more of it comes.
const MAX_DRAIN: Duration = Duration::from_secs(5);
/// How long no input must come until a paste is over.
const QUIET: Duration = Duration::from_millis(200);

#[cfg(unix)]
mod terminal {
    use std::io;
    use std::os::fd::{AsFd as _, BorrowedFd};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Instant;

    use rustix::termios::{
        tcgetattr, tcsetattr, LocalModes, OptionalActions, SpecialCodeIndex, Termios,
    };

    use super::{MAX_DRAIN, MORE_LINES, NO_HIDING, QUIET};
    use crate::output::{ewrite, ewriteln, safe_inline};

    /// The exit code of a run that Ctrl-C, terminate or hang-up ended at the prompt.
    const STOPPED_EXIT: i32 = 130;
    /// The most bytes that one line of the terminal is read for.
    const MAX_TYPED: usize = 1 << 20;
    /// The signals that would leave the terminal as it is: Ctrl-Z stops the program, and
    /// Ctrl-\ ends it with no more work of its own. Both are ignored at the prompt.
    const IGNORED: [libc::c_int; 2] = [libc::SIGTSTP, libc::SIGQUIT];

    /// A terminal whose echo is off. Its drop turns it on again, also after a panic.
    pub(super) struct Hidden<'fd> {
        fd: BorrowedFd<'fd>,
        was: Termios,
        /// The terminal as it is while the echo is off.
        quiet: Termios,
        signals: [libc::sighandler_t; 2],
    }

    impl<'fd> Hidden<'fd> {
        /// Turn the echo of `fd`, which is as `was` says, off, and drop what was typed and
        /// not read. A line of the terminal is read byte by byte from then on: the line
        /// editor of the system cuts a long value.
        pub(super) fn hide(fd: BorrowedFd<'fd>, was: Termios) -> io::Result<Self> {
            let mut quiet = was.clone();
            quiet.local_modes &= !(LocalModes::ECHO | LocalModes::ECHONL | LocalModes::ICANON);
            quiet.special_codes[SpecialCodeIndex::VMIN] = 1;
            quiet.special_codes[SpecialCodeIndex::VTIME] = 0;
            // SAFETY: `SIG_IGN` is no function, so no code of this program runs at the
            // signal. The calls can not fail for these signals.
            let signals = IGNORED.map(|signal| unsafe { libc::signal(signal, libc::SIG_IGN) });
            let hidden = Self {
                fd,
                was,
                quiet,
                signals,
            };
            tcsetattr(fd, OptionalActions::Flush, &hidden.quiet)?;
            if tcgetattr(fd)?.local_modes.contains(LocalModes::ECHO) {
                return Err(io::ErrorKind::Unsupported.into());
            }
            Ok(hidden)
        }

        /// One line, to Enter or the end of the input, of at most `limit` bytes; the rest
        /// of a longer one is read and dropped.
        pub(super) fn typed_line(&self, limit: usize) -> io::Result<Vec<u8>> {
            let code = |index| self.was.special_codes[index];
            let mut line = Vec::new();
            let mut byte = [0_u8; 1];
            for _ in 0..MAX_TYPED {
                match rustix::io::read(self.fd, &mut byte) {
                    // The terminal is gone: what was typed so far is no value.
                    Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                    Ok(_) => {}
                    Err(rustix::io::Errno::INTR) => continue,
                    Err(error) => return Err(error.into()),
                }
                let [typed] = byte;
                match typed {
                    b'\n' | b'\r' => break,
                    end if end == code(SpecialCodeIndex::VEOF) => break,
                    erase if erase == code(SpecialCodeIndex::VERASE) || erase == 0x08 => {
                        line.pop();
                    }
                    kill if kill == code(SpecialCodeIndex::VKILL) => line.clear(),
                    other if line.len() < limit => line.push(other),
                    _ => {}
                }
            }
            Ok(line)
        }

        /// After the line, with the echo still off: read and drop input until none comes
        /// for [`QUIET`]. `true`: more than line ends came, or the input did not end in
        /// the limits.
        pub(super) fn drop_rest(&self) -> io::Result<bool> {
            let mut waiting = self.quiet.clone();
            // A read gives nothing when no byte comes for this time, in tenths of a second.
            waiting.special_codes[SpecialCodeIndex::VMIN] = 0;
            waiting.special_codes[SpecialCodeIndex::VTIME] =
                u8::try_from(QUIET.as_millis() / 100).unwrap_or(u8::MAX);
            tcsetattr(self.fd, OptionalActions::Now, &waiting)?;
            let end = Instant::now() + MAX_DRAIN;
            let (mut more, mut dropped) = (false, 0);
            let mut chunk = [0_u8; 512];
            while dropped < MAX_TYPED && Instant::now() < end {
                match rustix::io::read(self.fd, &mut chunk) {
                    Ok(0) => return Ok(more),
                    Ok(read) => {
                        more |= chunk.iter().take(read).any(|&b| b != b'\n' && b != b'\r');
                        dropped += read;
                    }
                    Err(rustix::io::Errno::INTR) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            Ok(true)
        }
    }

    impl Drop for Hidden<'_> {
        fn drop(&mut self) {
            echo_back(self.fd, &self.was);
            for (signal, was) in IGNORED.into_iter().zip(self.signals) {
                // SAFETY: `was` is what `signal` gave for this signal in this process.
                unsafe { libc::signal(signal, was) };
            }
        }
    }

    /// Put the terminal back, and drop what was typed and not read.
    fn echo_back(fd: BorrowedFd<'_>, was: &Termios) {
        // Nothing can be done when the terminal is gone.
        let _ = tcsetattr(fd, OptionalActions::Flush, was);
    }

    /// Ask `prompt` and read one line of the terminal with its echo off.
    pub(super) fn hidden_line(prompt: &str, limit: usize) -> Result<Vec<u8>, String> {
        let refused = |_| NO_HIDING.to_owned();
        let stdin = io::stdin();
        let was = tcgetattr(&stdin).map_err(|error| refused(io::Error::from(error)))?;
        // The handler of a stop waits while the echo goes off, and no echo goes off after
        // it: it ends the program with its hold.
        let gate = Arc::new(Mutex::new(()));
        let (at_stop, held_at_stop) = (was.clone(), Arc::clone(&gate));
        crate::signals::take_stop_signals(move || {
            let _held = held_at_stop.lock().unwrap_or_else(PoisonError::into_inner);
            echo_back(io::stdin().as_fd(), &at_stop);
            ewriteln!();
            crate::output::exit(STOPPED_EXIT)
        })
        .map_err(|_| NO_HIDING.to_owned())?;
        let hidden = {
            let _held = gate.lock().unwrap_or_else(PoisonError::into_inner);
            Hidden::hide(stdin.as_fd(), was).map_err(refused)?
        };
        ewrite!("{}", safe_inline(prompt));
        // The rest of a paste must not reach the screen or the shell.
        let typed = hidden
            .typed_line(limit)
            .and_then(|line| Ok((line, hidden.drop_rest()?)));
        drop(hidden);
        ewriteln!();
        match typed {
            Ok((line, false)) => Ok(line),
            Ok((_, true)) => Err(MORE_LINES.to_owned()),
            Err(error) => Err(format!("the value can not be read: {}", error.kind())),
        }
    }
}

#[cfg(windows)]
mod terminal {
    use std::io::{self, BufRead as _, Read as _};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::System::Console::{
        FlushConsoleInputBuffer, GetConsoleMode, GetNumberOfConsoleInputEvents, GetStdHandle,
        ReadConsoleInputW, SetConsoleMode, CONSOLE_MODE, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT,
        ENABLE_PROCESSED_INPUT, INPUT_RECORD, KEY_EVENT, STD_INPUT_HANDLE,
    };

    use super::{without_line_end, MAX_DRAIN, MORE_LINES, NO_HIDING, QUIET};
    use crate::output::{ewrite, ewriteln, safe_inline};

    /// The exit code of a run that Ctrl-C or the close of its window ended at the prompt.
    const STOPPED_EXIT: i32 = 130;
    /// The most bytes that one line of the console is read for.
    const MAX_TYPED: u64 = 1 << 20;

    /// The console input as it was. Its drop puts it back, also after a panic.
    struct Hidden {
        was: CONSOLE_MODE,
    }

    fn console_mode() -> Option<CONSOLE_MODE> {
        let mut mode = 0;
        // SAFETY: the handle of the standard input is taken at each call, and `mode` is
        // valid for the write.
        let done = unsafe { GetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), &mut mode) };
        (done != 0).then_some(mode)
    }

    /// Set the mode of the console input, and drop what was typed and not read.
    fn set_console_mode(mode: CONSOLE_MODE) -> bool {
        // SAFETY: the calls take the handle of the standard input and a plain number.
        unsafe {
            let input = GetStdHandle(STD_INPUT_HANDLE);
            let done = SetConsoleMode(input, mode) != 0;
            FlushConsoleInputBuffer(input);
            done
        }
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            set_console_mode(self.was);
        }
    }

    /// After the line, with the echo still off: read and drop input until no key comes
    /// for [`QUIET`]. Only the press of a key with a character counts: an Enter leaves its
    /// release behind. `true`: a character that is no line end came, or the input did not
    /// end in the limits.
    fn drop_rest() -> bool {
        // SAFETY: the handle of the standard input is a plain value.
        let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        let end = Instant::now() + MAX_DRAIN;
        let (mut last, mut more, mut dropped) = (Instant::now(), false, 0_u64);
        while dropped < MAX_TYPED && Instant::now() < end {
            let mut waiting = 0;
            // SAFETY: `waiting` is valid for the write.
            if unsafe { GetNumberOfConsoleInputEvents(input, &mut waiting) } == 0 {
                return true;
            }
            if waiting == 0 {
                if last.elapsed() >= QUIET {
                    return more;
                }
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            // SAFETY: a record of zeros is a valid record.
            let mut records: [INPUT_RECORD; 64] = unsafe { std::mem::zeroed() };
            let mut read = 0;
            // SAFETY: `records` holds the 64 records that the call can write, and `read`
            // is valid for the write.
            if unsafe { ReadConsoleInputW(input, records.as_mut_ptr(), 64, &mut read) } == 0 {
                return true;
            }
            for record in records.iter().take(read as usize) {
                if u32::from(record.EventType) != KEY_EVENT {
                    continue;
                }
                // SAFETY: the type of the record says that it holds a key, and each bit
                // pattern of its character is a number.
                let (pressed, typed) = unsafe {
                    let key = record.Event.KeyEvent;
                    (key.bKeyDown != 0, key.uChar.UnicodeChar)
                };
                if pressed && typed != 0 {
                    more |= typed != u16::from(b'\r') && typed != u16::from(b'\n');
                    last = Instant::now();
                }
            }
            dropped += u64::from(read);
        }
        true
    }

    /// Ask `prompt` and read one line of the console with its echo off.
    pub(super) fn hidden_line(prompt: &str, limit: usize) -> Result<Vec<u8>, String> {
        let was = console_mode().ok_or_else(|| NO_HIDING.to_owned())?;
        // The handler of a stop waits while the echo goes off, and no echo goes off after
        // it: it ends the program with its hold.
        let gate = Arc::new(Mutex::new(()));
        let held_at_stop = Arc::clone(&gate);
        crate::signals::take_stop_signals(move || {
            let _held = held_at_stop.lock().unwrap_or_else(PoisonError::into_inner);
            set_console_mode(was);
            ewriteln!();
            crate::output::exit(STOPPED_EXIT)
        })
        .map_err(|_| NO_HIDING.to_owned())?;
        let hidden = {
            let _held = gate.lock().unwrap_or_else(PoisonError::into_inner);
            let hidden = Hidden { was };
            let quiet = (was & !ENABLE_ECHO_INPUT) | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT;
            if !set_console_mode(quiet)
                || console_mode().is_none_or(|now| now & ENABLE_ECHO_INPUT != 0)
            {
                return Err(NO_HIDING.to_owned());
            }
            hidden
        };
        ewrite!("{}", safe_inline(prompt));
        let mut line = Vec::new();
        let read = io::stdin()
            .lock()
            .take(MAX_TYPED)
            .read_until(b'\n', &mut line);
        // The rest of a paste must not reach the screen or the shell.
        let more = read.is_ok() && drop_rest();
        drop(hidden);
        ewriteln!();
        read.map_err(|error| format!("the value can not be read: {}", error.kind()))?;
        if more {
            return Err(MORE_LINES.to_owned());
        }
        let mut line = without_line_end(line);
        line.truncate(limit);
        Ok(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(args: &[&str]) -> bool {
        let program = clap::Command::new("mds")
            .subcommand(clap::Command::new("build").alias("compile"))
            .subcommand(clap::Command::new("secret"));
        can_repeat_a_value(args.iter().map(OsString::from), &program)
    }

    #[test]
    fn only_another_command_keeps_the_words_of_an_error() {
        for args in [
            &["secret", "set"][..],
            &["-q", "secret", "nonsense"],
            &["typed", "secret"],
            &["help", "typed", "secret"],
            &["help", "secret"],
        ] {
            assert!(asked(args), "{args:?}");
        }
        for args in [
            &["build", "secret"][..],
            &["compile", "secret"],
            &["help", "build", "secret"],
            &["typed", "--quiet"],
        ] {
            assert!(!asked(args), "{args:?}");
        }
    }

    #[test]
    fn one_line_end_is_removed() {
        for (given, left) in [
            ("v", "v"),
            ("v\n", "v"),
            ("v\r\n", "v"),
            ("v\n\n", "v\n"),
            ("v\r", "v\r"),
        ] {
            assert_eq!(without_line_end(given.into()), left.as_bytes(), "{given:?}");
        }
    }

    /// A panic at the prompt turns the echo on again, and so does a read that fails.
    #[cfg(unix)]
    #[test]
    fn the_echo_is_on_again_after_a_panic_and_after_a_failed_read() {
        use rustix::termios::{tcgetattr, LocalModes};
        use std::os::fd::{AsFd as _, FromRawFd as _, OwnedFd};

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
        // SAFETY: both descriptors are new, and nothing else owns them.
        let (_master, slave) =
            unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        let echo = || {
            let now = tcgetattr(&slave).unwrap().local_modes;
            now.contains(LocalModes::ECHO | LocalModes::ICANON)
        };
        assert!(echo(), "a new terminal echoes");

        let panicked = std::thread::scope(|scope| {
            let prompt = scope.spawn(|| {
                let was = tcgetattr(&slave).unwrap();
                let _hidden = terminal::Hidden::hide(slave.as_fd(), was).unwrap();
                assert!(!echo(), "the echo is off at the prompt");
                panic!("a panic at the prompt");
            });
            prompt.join().is_err()
        });
        assert!(panicked && echo());

        // A descriptor that can not be read, on the same terminal.
        let name = rustix::termios::ttyname(&slave, Vec::new()).unwrap();
        let write_only = rustix::fs::open(
            name,
            rustix::fs::OFlags::WRONLY | rustix::fs::OFlags::NOCTTY,
            rustix::fs::Mode::empty(),
        )
        .unwrap();
        let was = tcgetattr(&slave).unwrap();
        let hidden = terminal::Hidden::hide(write_only.as_fd(), was).unwrap();
        assert!(hidden.typed_line(8).is_err(), "the read does not fail");
        drop(hidden);
        assert!(echo());
    }
}
