//! How a value from outside goes into one line of text: a path, an identifier and the
//! cause of an I/O error, escaped or with its path dropped. The command line shows its
//! status lines through these functions, and the writer words its errors through them.
//! Also how a name goes into a command that a person copies.

use std::borrow::Cow;

/// Sanitize a filesystem path for terminal display (CWE-150 / CWE-117 guard).
///
/// Converts the path to a display string and escapes it with
/// [`mds::escape_path_for_message`] — WIRE mode ([`mds::sanitize_control_chars_wire`])
/// plus `\t`, i.e. every forbidden path character (#265) — so hostile filenames cannot
/// inject ANSI terminal commands (e.g. `ESC[2J`) *or* forge additional status lines,
/// and no status line shows a raw character that a path may not carry.
///
/// # Why WIRE and not HUMAN
///
/// Status lines are single-line by construction: `Clean: {path}`, `Fixed: {path}`,
/// `Compiled to {path}` are emitted unframed and unindented, one per file. POSIX
/// permits a newline inside a filename, and the user never types the name — `mds lint .`
/// discovers it by directory walk. HUMAN mode preserves newlines (so that multi-line
/// diagnostic *messages* keep rendering), which would let a file whose name embeds
/// `<LF>Clean: real.mds<LF>OK: all-fine.mds` emit two attacker-authored lines
/// byte-identical in form to genuine output. A filename is never legitimately
/// multi-line, so escaping the newline to its six-character literal costs nothing and
/// closes the forgery.
///
/// This matches the treatment `files[].file` already gets on the JSON wire surface
/// (`LintResult::to_canonical_json`) and that miette frame headers get via
/// [`mds::named_source_for_render`] — the human status path was the inconsistent one.
///
/// All status-line path interpolations (`Clean:`, `Fixed:`, `Compiled to:`, etc.) in
/// `lint`, `fmt`, and `build` must route through this helper (avoids PF-004 /
/// security-5: unsanitized filename vector in status output).
///
/// Also the CLI's single choke-point for stripping a Windows verbatim prefix
/// (`\\?\C:\…`) before display (#409): a canonicalized `--out-dir` join, or any
/// other canonical path, is passed through [`mds::display_native_path`] first.
/// Off Windows that call is a no-op, so every call site gets the conventional
/// form unconditionally, on every host.
pub fn safe_path(p: &std::path::Path) -> String {
    safe_file_display(&mds::display_native_path(p).display().to_string())
}

/// [`safe_path`] for a filename that is already a `&str` (e.g. a `LintDiagnostic::file`
/// basename that never became a `Path`).
///
/// Exists so those sites cannot drift into open-coding a different escape mode — the
/// exact PF-004 shape that left `Clean: {filename}` on HUMAN mode while every other
/// status line was on WIRE.
pub fn safe_file_display(name: &str) -> String {
    mds::escape_path_for_message(name).into_owned()
}

/// WIRE-escape any untrusted value that is interpolated into a **single-line** status,
/// warning, or error line.
///
/// This is the general form of [`safe_path`] / [`safe_file_display`]: the same WIRE
/// escape (those two also escape `\t`, which a path may not carry), for values that are
/// neither a `Path` nor a filename — the cause of an I/O or file-watcher error, with its
/// paths dropped first ([`io_cause`], and the watcher's own for `notify`), an `mds.json` rule name or config
/// value, a `--format` argument, a fix-rejection reason.
///
/// # Why WIRE, on human surfaces too
///
/// Per the governing per-field rule (spec §7.5): **on the diagnostic surfaces — the
/// `"version": 1` JSON wire, CLI status and warning lines, `[file:line:col]` frame
/// headers — untrusted identifiers, filenames and causes are WIRE-escaped, human output
/// included; only *prose* — a diagnostic message or help body — stays HUMAN.** (Source-map
/// paths and `CompileResult.dependencies` are the named carve-out: not diagnostics, not
/// escaped.) The discriminator is whether the
/// value is legitimately multi-line. A rule name, a path, a `--format` value and an
/// `io::Error` never are; a diagnostic body genuinely is. Leaving `\n` raw in the first
/// group buys nothing and lets the value forge a standalone status line that is
/// byte-identical in form to genuine output (CWE-117).
///
/// The surrounding warning prose stays HUMAN — pass the assembled string to
/// the warning line of the command line, and WIRE-escape each interpolated value with this helper.
///
/// Idempotent (a property of [`mds::sanitize_control_chars_wire`]), so wrapping a value
/// that was already escaped at construction — e.g.
/// `mds::fix::FixOutcome::Rejected.reason` — is a no-op rather than a double escape.
/// That matters: it lets every call site apply the rule unconditionally instead of
/// tracking which values arrived pre-escaped (PF-004).
///
/// Enforced mechanically by `crates/mds-cli/tests/print_discipline.rs`.
pub fn safe_inline(value: impl std::fmt::Display) -> String {
    mds::sanitize_control_chars_wire(&value.to_string()).into_owned()
}

/// `text` as one word of a command that a person copies into sh, zsh, PowerShell or
/// cmd.exe. `None`: no quoting works in all of them, so give no ready command.
#[must_use]
pub fn command_word(text: &str) -> Option<String> {
    word_of(text, cfg!(windows))
}

/// [`command_word`] for a path.
#[must_use]
pub fn command_path(path: &std::path::Path) -> Option<String> {
    command_word(mds::display_native_path(path).to_str()?)
}

/// `windows`: `\` is the separator of this system.
fn word_of(text: &str, windows: bool) -> Option<String> {
    // A name that a message shows in another way is not the real name.
    if safe_file_display(text) != text {
        return None;
    }
    // A leading `-` would make the word an option.
    let text = if text.starts_with('-') {
        Cow::Owned(format!("./{text}"))
    } else {
        Cow::Borrowed(text)
    };
    let plain = |c: char| c.is_alphanumeric() || "-._/=".contains(c);
    // zsh reads a leading `=` as the name of a program.
    if !text.is_empty() && !text.starts_with('=') && text.chars().all(plain) {
        return Some(text.into_owned());
    }
    // One of the shells still reads these in double quotes. PowerShell takes the three
    // curly quotes for `"`.
    let read_in_quotes = |c: char| {
        matches!(
            c,
            '"' | '$' | '`' | '%' | '!' | '\u{201C}' | '\u{201D}' | '\u{201E}'
        ) || c.is_control()
            || (c == '\\' && !windows)
    };
    if text.chars().any(read_in_quotes) {
        return None;
    }
    if !windows {
        return Some(format!("\"{text}\""));
    }
    // A POSIX shell on Windows makes one `\` of the two that start a network path.
    if text.starts_with(r"\\") {
        return None;
    }
    // Windows reads `\"` as a quote, so no quoted text ends with `\`. A drive or a root
    // needs its separator, and `/` is one too.
    let cut = text.trim_end_matches('\\');
    let root = cut.len() < text.len() && (cut.is_empty() || cut.ends_with(':'));
    let slash = if root { "/" } else { "" };
    Some(format!("\"{cut}{slash}\""))
}

/// The cause an [`std::io::Error`] gives, with any path it carries dropped (#390): what
/// every message `mds` builds around an I/O error interpolates — through [`safe_inline`],
/// like any other value a line interpolates.
///
/// An error the operating system raised displays as the system's description and code
/// (`Permission denied (os error 13)`), and one made from a kind alone, or from a message
/// of std's own, as that kind or message: none of them names a path, so each is shown as
/// it displays. An error that carries a payload — text or an error a library attached —
/// is shown by its kind alone (`permission denied`): the payload may quote a path, as
/// tempfile's does (`… at path "<the temporary file>"`), and its cause chain need not lead
/// back to the error it wraps (tempfile's skips it).
pub fn io_cause(e: &std::io::Error) -> String {
    match e.get_ref() {
        None => e.to_string(),
        Some(_) => e.kind().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    // ── A word of a printed command ──────────────────────────────────────────────

    #[test]
    fn a_word_of_a_printed_command_is_right_in_each_shell_or_is_not_there() {
        // The text, the word on Unix and the word on Windows.
        let table: &[(&str, Option<&str>, Option<&str>)] = &[
            ("notes", Some("notes"), Some("notes")),
            (
                "./notes/ops/deploy.md",
                Some("./notes/ops/deploy.md"),
                Some("./notes/ops/deploy.md"),
            ),
            ("env=test", Some("env=test"), Some("env=test")),
            (".", Some("."), Some(".")),
            ("my notes", Some("\"my notes\""), Some("\"my notes\"")),
            ("a&b", Some("\"a&b\""), Some("\"a&b\"")),
            ("it's", Some("\"it's\""), Some("\"it's\"")),
            ("a(1)", Some("\"a(1)\""), Some("\"a(1)\"")),
            ("a;b|c>d^e", Some("\"a;b|c>d^e\""), Some("\"a;b|c>d^e\"")),
            ("~/notes", Some("\"~/notes\""), Some("\"~/notes\"")),
            ("", Some("\"\""), Some("\"\"")),
            ("é", Some("é"), Some("é")),
            ("été 2", Some("\"été 2\""), Some("\"été 2\"")),
            ("-notes", Some("./-notes"), Some("./-notes")),
            (
                "--my notes",
                Some("\"./--my notes\""),
                Some("\"./--my notes\""),
            ),
            ("=ls", Some("\"=ls\""), Some("\"=ls\"")),
            ("$HOME", None, None),
            ("a`b", None, None),
            ("50%", None, None),
            ("now!", None, None),
            ("say \"hi\"", None, None),
            ("a\u{201C}b", None, None),
            ("a\u{201D}b", None, None),
            ("a\u{201E}b", None, None),
            ("a\nb", None, None),
            ("a\tb", None, None),
            // A message shows these in another way, so it is not the name.
            ("a\u{202E}b", None, None),
            ("a\u{1b}b", None, None),
            // `\` is the separator of Windows only. A quoted text does not end with it,
            // and a text that starts with two of them loses one in a POSIX shell.
            ("a\\b", None, Some("\"a\\b\"")),
            ("C:\\my notes\\", None, Some("\"C:\\my notes\"")),
            ("notes\\\\", None, Some("\"notes\"")),
            ("C:\\", None, Some("\"C:/\"")),
            ("\\", None, Some("\"/\"")),
            ("\\\\server\\share", None, None),
        ];
        for (text, unix, windows) in table {
            assert_eq!(word_of(text, false).as_deref(), *unix, "Unix: {text:?}");
            assert_eq!(
                word_of(text, true).as_deref(),
                *windows,
                "Windows: {text:?}"
            );
        }
    }

    // ── safe_path: CWE-150 status-line guard (security-5/6) ──────────────────────

    /// T-11a [security-5 / PF-013]: safe_path escapes a raw ESC byte in a filename
    /// to the 6-char \\uXXXX literal so it cannot inject ANSI into a status line.
    #[test]
    fn safe_path_sanitizes_esc_byte() {
        let raw = format!("dir/fo{}o.mds", '\x1b');
        let p = std::path::Path::new(&raw);
        let result = safe_path(p);
        assert!(
            !result.contains('\x1b'),
            "raw ESC must be absent from safe_path output"
        );
        assert!(
            result.contains("\\u001B"),
            "ESC must be escaped to \\u001B; got: {result:?}"
        );
    }

    /// T-11b [security-5 / PF-013]: safe_path passes a clean path through unchanged
    /// (no unnecessary allocation or mutation).
    #[test]
    fn safe_path_passes_clean_path_unchanged() {
        let p = std::path::Path::new("dir/normal.mds");
        assert_eq!(safe_path(p), "dir/normal.mds");
    }

    /// #265: a path is escaped for the whole forbidden-path class, TAB included —
    /// WIRE mode alone leaves a TAB raw, and a status line showing a path must carry
    /// none of the 80 codepoints.
    #[test]
    fn safe_path_escapes_every_forbidden_char_tab_included() {
        for ch in ['\t', '\n', '\x1b', '\u{202E}'] {
            let raw = format!("out{ch}dir/in.md");
            let got = safe_path(std::path::Path::new(&raw));
            assert!(!got.contains(ch), "U+{:04X}: {got:?}", u32::from(ch));
            assert_eq!(
                got,
                format!("out\\u{:04X}dir/in.md", u32::from(ch)),
                "U+{:04X}",
                u32::from(ch)
            );
        }
    }

    /// The name of a directory no cause text could carry by chance. The test looks for
    /// this name, not for the whole path: tempfile quotes a path in its `Debug` spelling,
    /// which doubles each `\`, so on Windows a path as it displays never appears in its
    /// text.
    const SENTINEL_DIR: &str = "sentinel-cause-dir";

    /// An absolute path below [`SENTINEL_DIR`], a directory that does not exist — so an
    /// error about it is a real one, raised for that path.
    fn sentinel(dir: &tempfile::TempDir) -> PathBuf {
        dir.path().join(SENTINEL_DIR).join("leaf")
    }

    /// A library error that carries a path in its own text is shown by its kind alone:
    /// tempfile's `at path "…"`, and any other payload. An error of the operating system's
    /// keeps its text, which names no path. Controls: each error's own text carries the
    /// sentinel, so its absence below means the helper dropped it.
    #[test]
    fn io_cause_drops_the_path_an_error_carries() {
        let dir = tempfile::tempdir().unwrap();
        let sentinel = sentinel(&dir);
        let needle = SENTINEL_DIR;

        // tempfile wraps the error creating its file in one that names the file.
        let tempfile = tempfile::Builder::new()
            .tempfile_in(sentinel.parent().unwrap())
            .expect_err("no temporary file below a directory that does not exist");
        assert!(
            tempfile.to_string().contains(needle),
            "control: tempfile's text names the path: {tempfile}"
        );
        let cause = io_cause(&tempfile);
        assert!(!cause.contains(needle), "{cause}");
        assert!(!cause.contains("at path"), "{cause}");
        assert_eq!(cause, tempfile.kind().to_string(), "its kind's text");

        let custom = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("denied: {}", sentinel.display()),
        );
        assert!(custom.to_string().contains(needle), "control: {custom}");
        assert_eq!(io_cause(&custom), "permission denied");

        // The operating system's own error keeps its words and code.
        let os = std::fs::File::open(&sentinel).expect_err("the sentinel does not exist");
        assert!(os.raw_os_error().is_some(), "control: an OS error: {os:?}");
        assert_eq!(io_cause(&os), os.to_string());
        assert!(io_cause(&os).contains("(os error "), "{}", io_cause(&os));

        // An error made from a kind alone is that kind's text.
        let kind = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(io_cause(&kind), std::io::ErrorKind::NotFound.to_string());
    }
}
