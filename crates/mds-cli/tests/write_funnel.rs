//! Write-funnel guard (#227, #160): every artifact `mds` writes from production code must
//! go through the single atomic choke point, the writer in `mds_runtime::write` —
//! `atomic_write_file`, or, for a compiled output or a sidecar, which never replaces an MDS
//! module (#425), `write_compiled`, or `write_compiled_and_look`, for a directory build's
//! outputs below an out-dir, or, for a rewrite of a file just read, `replace_if_unchanged`
//! — or, in a directory run, `replace_owing_sync`, which leaves its directory's sync to
//! the run — or, for a new file that must never replace one, `create_new`, or, for
//! `mds watch`'s output after a change of kind, `write_over_own`, which share its tail —
//! and every file it removes through `remove_proven`, below the same anchor. The one
//! carve-out is the readiness marker a debug build's `mds watch` creates for the test
//! suite (`MDS_TEST_READY`), whose raw writes are licensed in its own module alone
//! ([`LICENCE_SCOPES`]).
//!
//! The writer is in `crates/mds-runtime`, where `tests/write_funnel.rs` holds its sources
//! to the same rule, with its licences, and pins the tail of the primitive.
//!
//! # Why this exists
//!
//! `atomic_write_file` is temp-file + sync + rename below the write's anchor: a crash or a
//! mid-write error never leaves a truncated artifact, nothing is written through a
//! symlink below the anchor or at the target, and a replaced file keeps its mode;
//! `remove_proven` removes a file only below its anchor, through no symlink, once it is
//! proven. A raw `std::fs::write` — or a raw `create_dir_all`, `create_dir`, `mkdirat`,
//! `openat`, `rename`, `renameat`, `renameat_with`, `linkat`, `unlinkat`, path-based
//! `fs::set_permissions`, `remove_file`, `fs::copy`, `hard_link`, `remove_dir` or
//! `remove_dir_all`, or tempfile's `tempfile_in`, `make_in`, `persist` or
//! `persist_noclobber`, or a symlink made with `fs::symlink`, `symlinkat`, `soft_link`,
//! `symlink_file` or
//! `symlink_dir` — at any *one* remaining site
//! silently forfeits all of that for the artifact it touches, and "did we remember every
//! write site?" is an unbounded search that three reviewers can each answer differently.
//! This test converts it into a machine-checked invariant: a raw write in
//! `crates/mds-cli/src/**` is a failure unless it appears in [`ALLOWED_RAW_WRITES`] with a
//! written justification — and, in a file [`LICENCE_SCOPES`] names, inside the module it
//! names.
//!
//! # Scope and lexical limits (what this guard does NOT see)
//!
//! The scan is lexical. It matches the needles in [`NEEDLES`] after masking comment and
//! string-literal text and blanking every `#[cfg(test)]` item — a `mod tests { … }` or
//! `mod tests;`, or a test-only `fn` — up to its own closing brace or `;` (test code
//! legitimately writes fixtures with `std::fs::write`). It therefore does NOT catch:
//!
//! - A file a hand-built `OpenOptions` (or `File::options()`) opens to write without
//!   `.create_new(` — with `.write(true)`, `.create(true)`, `.truncate(true)` or
//!   `.append(true)`, a file that may already exist — and then writes. Needling
//!   `OpenOptions::new(` was rejected deliberately: it would fire on read-only opens too,
//!   and an allow-list full of read-only entries is an allow-list nobody reads.
//! - A symlink made by the bare name `symlink(`, imported with
//!   `use std::os::unix::fs::symlink;`: the bare name is part of `is_symlink(` and
//!   `check_symlink(`, which the crate calls to read a file's type, so a needle on it
//!   fires on reads. The qualified `fs::symlink(` is a needle. Product code makes no
//!   symlink at all: every link the suite makes, it makes in test code — a
//!   `#[cfg(test)]` item, or a file under `tests/` (such as `common::make_symlink`),
//!   which this scan does not read.
//! - Any other call that writes, links or removes a file and is no needle — rustix's
//!   path-based `open` with `OFlags::CREATE`, `mkdir`, `link`, `unlink` or `chmod`, or
//!   another of tempfile's constructors (`NamedTempFile::new`, `Builder::tempfile`) or its
//!   `keep`. The needles are the calls a raw write in this crate has used or a review has
//!   named; a new kind of call needs a needle of its own when it is first used.
//! - A write reached through an alias (`use std::fs::write as w;`) or a helper in another
//!   crate.
//! - Production code after a `#[cfg(test)]` on an item with neither a body nor a `;` of
//!   its own — a struct field, say: the blanking runs on to the next `;`, or to the end
//!   of the next braced block, and hides everything up to there.
//!
//! The scanner helpers below are copied from `crates/mds-core/tests/yaml_funnel.rs`, and
//! the `#[cfg(test)]` blanking from `crates/mds-core/tests/output_cap_funnel.rs`:
//! integration-test binaries are separate crates and cannot share code across crates.

use std::path::{Path, PathBuf};

/// Raw write entry points that must be funnelled. `std::fs::write(` contains
/// `fs::write(`, so the short form matches both the qualified and imported spellings;
/// `.create_new(` is a file a hand-built `OpenOptions` creates; `create_dir_all(` and
/// `create_dir(` create directories by path, following any symlink in it, and `mkdirat(`
/// one relative to a descriptor; `openat(` is a descriptor-relative open the write
/// primitive alone should make; `fs::set_permissions(` changes a mode by path, which a
/// swapped component redirects (the primitive uses `fchmod` on its own descriptor);
/// `fs::rename(` — `std::fs::rename(` and rustix's alike — moves a file by path, and
/// `renameat(` relative to a descriptor, `renameat_with(` with flags; `fs::linkat(` gives
/// a file a second name relative to a descriptor, and `unlinkat(` removes one;
/// `remove_file(` — `std::fs::remove_file(` and an imported `fs::remove_file(` alike —
/// removes a file by path, through any symlink on the way; `fs::copy(` writes a file by
/// path, `hard_link(` gives one a second name by path, and `remove_dir(` and
/// `remove_dir_all(` remove a directory by path, the second with everything below it;
/// tempfile's `tempfile_in(` creates a temporary file, and `make_in(` one the caller's own
/// open creates, which `.persist(` moves over a file by path and `persist_noclobber(`
/// moves to a name no file has. `fs::symlink(` —
/// `std::os::unix::fs::symlink(` and rustix's alike — makes a symbolic link by path,
/// `symlinkat(` one relative to a descriptor, std's deprecated `soft_link(` one by path,
/// and on Windows `symlink_file(` and `symlink_dir(` a link to a file or a directory; the
/// first is qualified because the bare `symlink(` is part of `is_symlink(` and
/// `check_symlink(`. `create_dir(` is not part of `create_dir_all(`, nor `fs::rename(` of
/// `fs::renameat(`, nor `renameat(` of `renameat_with(`, nor `fs::linkat(` of
/// `fs::unlinkat(` — which is why the link's needle is the qualified spelling — nor
/// `remove_dir(` of `remove_dir_all(`, nor `.persist(` of `.persist_noclobber(`, nor
/// `hard_link(` of the primitive's `no_hard_links(`, nor `fs::symlink(` of
/// `fs::symlinkat(`, so each call is counted once.
const NEEDLES: &[&str] = &[
    "fs::write(",
    "File::create(",
    ".create_new(",
    "create_dir_all(",
    "create_dir(",
    "mkdirat(",
    "openat(",
    "fs::set_permissions(",
    "fs::rename(",
    "renameat(",
    "renameat_with(",
    "fs::linkat(",
    "unlinkat(",
    "remove_file(",
    "fs::copy(",
    "hard_link(",
    "remove_dir(",
    "remove_dir_all(",
    "tempfile_in(",
    "make_in(",
    ".persist(",
    "persist_noclobber(",
    "fs::symlink(",
    "symlinkat(",
    "soft_link(",
    "symlink_file(",
    "symlink_dir(",
];

/// Production sites that may keep a raw write: `(file basename, needle, max hits, why)`.
///
/// `max` is exact, not a ceiling with slack: an entry whose site count drops to zero is
/// reported as dead by [`write_sites_are_funnelled`] and by
/// [`every_allowlist_entry_is_live`], so a removed site cannot leave a stale licence
/// behind for a future raw write to hide under.
const ALLOWED_RAW_WRITES: &[(&str, &str, usize, &str)] = &[
    (
        "watch.rs",
        ".create_new(",
        1,
        "the readiness marker a debug build creates for the test suite, in `mod \
         ready_trigger` (#390): created new at <path>.tmp, never through an entry already \
         there, then renamed — already atomic",
    ),
    (
        "watch.rs",
        "fs::rename(",
        1,
        "the readiness marker a debug build creates for the test suite, in `mod \
         ready_trigger` (#390): <path>.tmp, created new, renamed onto the marker path an \
         absolute environment variable names — the rename is its atomic step",
    ),
    (
        "watch.rs",
        "remove_file(",
        1,
        "the readiness marker a debug build creates for the test suite, in `mod \
         ready_trigger` (#390): an entry already at <path>.tmp — a leftover, or a planted \
         link, the entry itself and never what a link points to — removed before the \
         marker is created new once more; no file mds writes",
    ),
];

/// Files whose licences cover one module alone: `(file basename, module)`. A raw write in
/// such a file outside `mod <module> { … }` is a violation whatever [`ALLOWED_RAW_WRITES`]
/// licenses there, so a licence for code only a debug build compiles cannot cover a raw
/// write added beside it. `tests/panic_hook.rs` pins each such module under
/// `#[cfg(debug_assertions)]`.
const LICENCE_SCOPES: &[(&str, &str)] = &[("watch.rs", "ready_trigger")];

#[test]
fn write_sites_are_funnelled() {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let files = rust_files(&src_dir);

    // Non-vacuity: the source tree was actually walked.
    assert!(
        files.len() >= 5,
        "non-vacuity: expected to walk at least 5 source files under {}, found {}",
        src_dir.display(),
        files.len()
    );

    let mut violations: Vec<String> = Vec::new();
    // Hits observed per allow-list entry, indexed in step with ALLOWED_RAW_WRITES.
    let mut allowed_seen = vec![0usize; ALLOWED_RAW_WRITES.len()];

    for file in &files {
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .expect("source file names are UTF-8");
        let raw = std::fs::read_to_string(file).expect("source must be readable");
        let code = blank_cfg_test_items(&mask_comments_and_strings(&raw));

        violations.extend(file_violations(name, &code, &mut allowed_seen));
    }

    // Anti-rot: an allow-list entry whose site is gone would licence a future raw write.
    let dead: Vec<String> = ALLOWED_RAW_WRITES
        .iter()
        .zip(&allowed_seen)
        .filter(|((_, _, max, _), seen)| *seen != max)
        .map(|((f, n, max, _), seen)| format!("  {f}: `{n}` expected {max} hit(s), found {seen}"))
        .collect();
    assert!(
        dead.is_empty(),
        "allow-list entry is dead or drifted ({} entr(ies)). Update ALLOWED_RAW_WRITES \
         to match reality — a stale entry is a licence for a raw write nobody reviewed.\n{}",
        dead.len(),
        dead.join("\n")
    );

    assert!(
        violations.is_empty(),
        "raw write sites outside the atomic funnel ({} found).\n{}\n\n\
         Route the write through `mds_runtime::write::atomic_write_file` — `Parents::Create` \
         makes it create the directories an output goes in. If a site genuinely must \
         stay raw, add it to ALLOWED_RAW_WRITES with a written justification.",
        violations.len(),
        violations.join("\n")
    );
}

/// The raw writes in the file `name`, whose masked and test-blanked text is `code`, that
/// no licence covers: one line each, and every one outside the module [`LICENCE_SCOPES`]
/// confines the file's licences to. Each hit a licence covers is counted in
/// `allowed_seen`, indexed in step with [`ALLOWED_RAW_WRITES`].
fn file_violations(name: &str, code: &str, allowed_seen: &mut [usize]) -> Vec<String> {
    let mut violations = Vec::new();
    let (licensed, unlicensed, scope) = licensed_split(name, code);
    for needle in NEEDLES {
        for line in needle_lines(&unlicensed, needle) {
            violations.push(format!(
                "  {name}:{line}: raw `{needle}` outside `mod {scope}`, which alone this \
                 file's licences cover"
            ));
        }
        let hits = needle_lines(&licensed, needle);
        if hits.is_empty() {
            continue;
        }
        let allowed = match ALLOWED_RAW_WRITES
            .iter()
            .position(|(f, n, _, _)| *f == name && n == needle)
        {
            Some(idx) => {
                allowed_seen[idx] += hits.len();
                ALLOWED_RAW_WRITES[idx].2
            }
            None => 0,
        };
        for line in hits.iter().skip(allowed) {
            violations.push(format!(
                "  {name}:{line}: raw `{needle}` ({allowed} allow-listed for this file)"
            ));
        }
    }
    violations
}

/// Positive self-check (the guard must be observed rejecting something before "no
/// violations" is evidence of anything). Operates on synthetic source strings only — no
/// filesystem access, so it cannot be satisfied by the repo happening to be clean.
#[test]
fn the_guard_flags_a_planted_raw_write() {
    // A raw write in ordinary production code is a violation.
    assert_eq!(
        scan_violation_count("fn f(p: &Path, s: &str) { std::fs::write(&p, s).unwrap(); }"),
        1,
        "a planted std::fs::write in a plain fn must be flagged"
    );

    // The same call inside a #[cfg(test)] mod is not.
    assert_eq!(
        scan_violation_count(
            "fn f() {}\n#[cfg(test)]\nmod tests {\n    fn t(p: &Path) { std::fs::write(&p, \"x\").unwrap(); }\n}\n"
        ),
        0,
        "a write inside #[cfg(test)] mod tests must not be flagged"
    );

    // A test-only item ends at its own closing brace or `;`, never at a later `mod`: the
    // production code between a `#[cfg(test)] fn` and `mod tests` is scanned, and so is
    // the code after a `#[cfg(test)] mod tests;` declaration.
    for planted in [
        "#[cfg(test)]\nfn h() {}\nfn prod(p: &Path) { std::fs::write(p, \"x\").unwrap(); }\n#[cfg(test)]\nmod tests {}\n",
        "impl S {\n    #[cfg(test)]\n    fn h(&self) -> &[u8] { &self.0 }\n}\nfn prod(p: &Path) { std::fs::write(p, \"x\").unwrap(); }\n#[cfg(test)]\nmod tests {}\n",
        "#[cfg(test)]\nmod tests;\nfn prod(p: &Path) { std::fs::write(p, \"x\").unwrap(); }\n",
    ] {
        assert_eq!(
            scan_violation_count(planted),
            1,
            "a raw write after a test-only item must be flagged: {planted:?}"
        );
    }
    // The test-only function itself is not scanned.
    assert_eq!(
        scan_violation_count(
            "#[cfg(test)]\nfn h(p: &Path) { std::fs::write(p, \"x\").unwrap(); }\nfn prod() {}\n"
        ),
        0,
        "a write inside a #[cfg(test)] fn must not be flagged"
    );

    // Inside a line comment it is not.
    assert_eq!(
        scan_violation_count("fn f() {\n    // std::fs::write(&p, s);\n}\n"),
        0,
        "a needle inside a // comment must not be flagged"
    );

    // Inside a string literal it is not.
    assert_eq!(
        scan_violation_count("fn f() -> &'static str { \"std::fs::write(&p, s)\" }"),
        0,
        "a needle inside a string literal must not be flagged"
    );

    // The second needle is live too.
    assert_eq!(
        scan_violation_count("fn f(p: &Path) { let _ = std::fs::File::create(p); }"),
        1,
        "a planted File::create in a plain fn must be flagged"
    );

    // So is the third: a file a hand-built `OpenOptions` creates new.
    assert_eq!(
        scan_violation_count(
            "fn f(p: &Path) { let _ = OpenOptions::new().write(true).create_new(true).open(p); }"
        ),
        1,
        "a planted create_new open in a plain fn must be flagged"
    );

    // And the anchored write's own entry points (#160): a directory created by path or
    // relative to a descriptor, a descriptor-relative open, a mode changed by path, a
    // rename by path or relative to a descriptor, and a removal relative to a descriptor
    // or by path — each counted once.
    for planted in [
        "fn f(p: &Path) { let _ = std::fs::create_dir_all(p); }",
        "fn f(p: &Path) { let _ = std::fs::create_dir(p); }",
        "fn f(d: BorrowedFd, n: &OsStr) { let _ = rustix::fs::mkdirat(d, n, Mode::from_raw_mode(0o777)); }",
        "fn f(d: BorrowedFd, n: &OsStr) { let _ = rustix::fs::openat(d, n, OFlags::RDONLY, Mode::empty()); }",
        "fn f(p: &Path) { let _ = std::fs::set_permissions(p, Permissions::from_mode(0o600)); }",
        "fn f(a: &Path, b: &Path) { let _ = std::fs::rename(a, b); }",
        "fn f(a: &Path, b: &Path) { let _ = rustix::fs::rename(a, b); }",
        "fn f(d: BorrowedFd, a: &OsStr, b: &OsStr) { let _ = rustix::fs::renameat(d, a, d, b); }",
        "fn f(d: BorrowedFd, a: &OsStr, b: &OsStr) { let _ = fs::renameat_with(d, a, d, b, RenameFlags::NOREPLACE); }",
        "fn f(d: BorrowedFd, a: &OsStr, b: &OsStr) { let _ = rustix::fs::linkat(d, a, d, b, AtFlags::empty()); }",
        "fn f(d: BorrowedFd, a: &OsStr) { let _ = rustix::fs::unlinkat(d, a, AtFlags::empty()); }",
        "fn f(p: &Path) { let _ = std::fs::remove_file(p); }",
        "fn f(p: &Path) { let _ = fs::remove_file(p); }",
        // A copy, a second name and a directory removed, by path; a temporary file made
        // and moved into place with the tempfile crate — each counted once.
        "fn f(a: &Path, b: &Path) { let _ = std::fs::copy(a, b); }",
        "fn f(a: &Path, b: &Path) { let _ = std::fs::hard_link(a, b); }",
        "fn f(p: &Path) { let _ = std::fs::remove_dir(p); }",
        "fn f(p: &Path) { let _ = std::fs::remove_dir_all(p); }",
        "fn f(d: &Path) { let _ = tempfile::Builder::new().tempfile_in(d); }",
        "fn f(d: &Path) { let _ = tempfile::tempfile_in(d); }",
        "fn f(d: &Path) { let _ = tempfile::Builder::new().make_in(d, |p| File::open(p)); }",
        "fn f(t: NamedTempFile, p: &Path) { let _ = t.persist(p); }",
        "fn f(t: NamedTempFile, p: &Path) { let _ = t.persist_noclobber(p); }",
        // A symlink made by path or relative to a descriptor, through std or rustix, on
        // unix or on Windows — each counted once.
        "fn f(a: &Path, b: &Path) { let _ = std::os::unix::fs::symlink(a, b); }",
        "fn f(a: &Path, b: &Path) { let _ = rustix::fs::symlink(a, b); }",
        "fn f(a: &Path, d: BorrowedFd, b: &OsStr) { let _ = rustix::fs::symlinkat(a, d, b); }",
        "fn f(a: &Path, b: &Path) { let _ = std::fs::soft_link(a, b); }",
        "fn f(a: &Path, b: &Path) { let _ = std::os::windows::fs::symlink_file(a, b); }",
        "fn f(a: &Path, b: &Path) { let _ = std::os::windows::fs::symlink_dir(a, b); }",
    ] {
        assert_eq!(scan_violation_count(planted), 1, "must be flagged: {planted}");
    }
    // Reading a link, or a name that merely ends in `symlink`, makes none.
    assert_eq!(
        scan_violation_count(
            "fn f(p: &Path) -> bool { p.is_symlink() || std::fs::symlink_metadata(p).is_ok() \
             || mds::NativeFs::check_symlink(p).is_ok() || make_symlink(p, p) }"
        ),
        0,
        "`is_symlink(`, `symlink_metadata(`, `check_symlink(` and `make_symlink(` make no link"
    );
    // The primitive's own test for a filesystem without hard links makes none.
    assert_eq!(
        scan_violation_count("fn f(e: Errno) -> bool { no_hard_links(e) }"),
        0,
        "`no_hard_links(` is not `hard_link(`"
    );
    // A mode set through the file's own descriptor is not a path-based call.
    assert_eq!(
        scan_violation_count(
            "fn f(file: &File, p: Permissions) { let _ = file.set_permissions(p); }"
        ),
        0,
        "File::set_permissions works on the open file"
    );
}

/// The readiness marker's licences cover `mod ready_trigger` alone, the module only a
/// debug build compiles: a raw write in it is licensed; the same write beside it, or in a
/// module of another name, is not. A file whose licences have no scope keeps them
/// throughout.
#[test]
fn a_licence_scoped_to_a_module_covers_that_module_alone() {
    let rename = "fn f(a: &Path, b: &Path) { let _ = std::fs::rename(a, b); }";
    let violations = |name: &str, code: &str| {
        let masked = blank_cfg_test_items(&mask_comments_and_strings(code));
        file_violations(name, &masked, &mut vec![0usize; ALLOWED_RAW_WRITES.len()])
    };
    let inside = format!("#[cfg(debug_assertions)]\nmod ready_trigger {{\n    {rename}\n}}\n");
    assert_eq!(
        violations("watch.rs", &inside),
        Vec::<String>::new(),
        "the marker's rename inside its module is licensed"
    );
    let beside = format!("{inside}{rename}\n");
    assert_eq!(
        violations("watch.rs", &beside).len(),
        1,
        "a rename beside the module is not"
    );
    let renamed = inside.replace("mod ready_trigger", "mod elsewhere");
    assert_eq!(
        violations("watch.rs", &renamed).len(),
        1,
        "a rename in a module of another name is not"
    );
    let unlicensed = "fn f(p: &Path) { let _ = std::fs::remove_file(p); }";
    assert_eq!(
        violations("other.rs", unlicensed).len(),
        1,
        "a file with no licence has none"
    );
}

/// The byte range of `mod name { … }` in already-masked source, from `mod` to the brace
/// matching its `{`.
fn module_range(code: &str, name: &str) -> Option<std::ops::Range<usize>> {
    let header = format!("mod {name} {{");
    let start = code.find(&header)?;
    let close = match_brace(code, start + header.len() - 1)?;
    Some(start..close + 1)
}

/// The already-masked `code` of the file `name` in two parts, each the whole text with
/// the other part blanked — what the file's licences cover, and what they do not — and
/// the module [`LICENCE_SCOPES`] confines them to. A file with no scope is licensed
/// throughout, and its module is empty; a file whose module is gone is licensed nowhere.
fn licensed_split(name: &str, code: &str) -> (String, String, &'static str) {
    let Some(&(_, module)) = LICENCE_SCOPES.iter().find(|(file, _)| *file == name) else {
        return (code.to_owned(), String::new(), "");
    };
    match module_range(code, module) {
        Some(range) => (
            blank_ranges(code, &[0..range.start, range.end..code.len()]),
            blank_ranges(code, &[range]),
            module,
        ),
        None => (String::new(), code.to_owned(), module),
    }
}

/// Anti-rot companion: every allow-list entry names a file that exists and still contains
/// exactly its count of masked hits of its needle, where the file's licences cover.
#[test]
fn every_allowlist_entry_is_live() {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for (file, needle, max, why) in ALLOWED_RAW_WRITES {
        let path = src_dir.join(file);
        assert!(
            path.is_file(),
            "allow-list names {file}, which does not exist under {} (justification: {why})",
            src_dir.display()
        );
        let raw = std::fs::read_to_string(&path).expect("source must be readable");
        let code = blank_cfg_test_items(&mask_comments_and_strings(&raw));
        let (licensed, _, _) = licensed_split(file, &code);
        let hits = count_occurrences(&licensed, needle);
        assert_eq!(
            hits, *max,
            "allow-list expects {max} raw `{needle}` in {file}, found {hits} \
             (justification: {why})"
        );
    }
}

// ── Scanner ───────────────────────────────────────────────────────────────────

/// Total needle hits in `src` after masking and `#[cfg(test)]` blanking.
fn scan_violation_count(src: &str) -> usize {
    let code = blank_cfg_test_items(&mask_comments_and_strings(src));
    NEEDLES.iter().map(|n| count_occurrences(&code, n)).sum()
}

/// 1-based line numbers of every non-overlapping `needle` occurrence in `code`.
///
/// `mask_comments_and_strings` preserves both byte offsets and newlines, so a line
/// number computed over the masked text is the line number in the original source.
fn needle_lines(code: &str, needle: &str) -> Vec<usize> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    // Bounded: `start` advances by at least `needle.len()` each iteration.
    while let Some(pos) = code[start..].find(needle) {
        let abs = start + pos;
        lines.push(code[..abs].matches('\n').count() + 1);
        start = abs + needle.len();
    }
    lines
}

/// Count non-overlapping occurrences of `needle` in `haystack`.
fn count_occurrences(haystack: &str, needle: &str) -> usize {
    let mut count = 0;
    let mut start = 0;
    // Bounded: `start` advances by at least `needle.len()` each iteration.
    while let Some(pos) = haystack[start..].find(needle) {
        count += 1;
        start += pos + needle.len();
    }
    count
}

fn duplicate_basenames(paths: &[PathBuf]) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    let mut duplicates = std::collections::BTreeSet::new();
    for path in paths {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("source file names are UTF-8");
        if !seen.insert(name) {
            duplicates.insert(name);
        }
    }
    duplicates.into_iter().map(str::to_owned).collect()
}

#[test]
#[should_panic(expected = "duplicate Rust source basenames: [\"x.rs\"]")]
fn rust_files_refuses_duplicate_basenames() {
    let dir = tempfile::tempdir().unwrap();
    for file in ["a/x.rs", "b/y.rs"] {
        let path = dir.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    assert_eq!(rust_files(dir.path()).len(), 2);
    std::fs::rename(dir.path().join("b/y.rs"), dir.path().join("b/x.rs")).unwrap();
    rust_files(dir.path());
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    // Bounded: the source tree is finite and acyclic (read_dir does not traverse symlinks).
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() && p.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(p);
            }
        }
    }
    out.sort();
    let duplicates = duplicate_basenames(&out);
    assert!(
        duplicates.is_empty(),
        "duplicate Rust source basenames: {duplicates:?}"
    );
    out
}

/// Replace the CONTENT of line comments, block comments, string literals and char
/// literals with spaces, preserving overall length and newlines. This keeps needles that
/// appear in rustdoc or inside a string from counting, and makes the brace matching in
/// [`cfg_test_ranges`] safe (no braces hide inside strings/comments).
fn mask_comments_and_strings(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = vec![b' '; b.len()];
    // Copy newlines through so line structure is preserved.
    for (i, &c) in b.iter().enumerate() {
        if c == b'\n' {
            out[i] = b'\n';
        }
    }
    let mut i = 0usize;
    while i < b.len() {
        // Line comment.
        if b[i] == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment (not nested — Rust allows nesting, but the codebase does not rely
        // on it here; a needle would have to sit inside a nested comment to escape).
        if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                i += 1;
            }
            i = (i + 2).min(b.len());
            continue;
        }
        // Raw string: r"...", r#"..."#, r##"..."##, ... — only when `r` starts a token.
        if b[i] == b'r'
            && matches!(b.get(i + 1), Some(&b'"') | Some(&b'#'))
            && !prev_is_ident_byte(b, i)
        {
            let mut hashes = 0usize;
            let mut j = i + 1;
            while b.get(j) == Some(&b'#') {
                hashes += 1;
                j += 1;
            }
            if b.get(j) == Some(&b'"') {
                j += 1;
                // Scan to a `"` followed by exactly `hashes` `#`.
                while j < b.len() {
                    if b[j] == b'"' && (0..hashes).all(|k| b.get(j + 1 + k) == Some(&b'#')) {
                        j += 1 + hashes;
                        break;
                    }
                    j += 1;
                }
                i = j.min(b.len());
                continue;
            }
        }
        // Normal string literal.
        if b[i] == b'"' {
            let mut j = i + 1;
            while j < b.len() {
                if b[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if b[j] == b'"' {
                    j += 1;
                    break;
                }
                j += 1;
            }
            i = j.min(b.len());
            continue;
        }
        // Char literal `'x'` / `'\n'` — but not a lifetime `'a`. Only treat as a literal
        // when a closing quote follows within a few bytes.
        if b[i] == b'\'' {
            let mut j = i + 1;
            let mut closed = false;
            let mut steps = 0;
            while j < b.len() && steps < 8 {
                if b[j] == b'\\' {
                    j += 2;
                    steps += 1;
                    continue;
                }
                if b[j] == b'\'' {
                    closed = true;
                    j += 1;
                    break;
                }
                j += 1;
                steps += 1;
            }
            if closed {
                i = j.min(b.len());
                continue;
            }
        }
        // Not a masked region: copy the byte through verbatim.
        out[i] = b[i];
        i += 1;
    }
    String::from_utf8(out).expect("masking preserves UTF-8 boundaries on ASCII delimiters")
}

/// Already-masked `code` with every `#[cfg(test)]`-guarded item blanked: each byte but a
/// newline replaced by a space, so byte offsets and line numbers stay where they were.
fn blank_cfg_test_items(code: &str) -> String {
    blank_ranges(code, &cfg_test_ranges(code))
}

/// Byte ranges of every `#[cfg(test)]`-guarded item in fully masked source, from the
/// attribute to the item's end: its first `;` (a `mod name;` declaration) or the brace
/// matching its first `{` (an inline `mod tests { … }`, or a test-only `fn`). The item
/// ends there, never at a later `mod` — a `#[cfg(test)] fn` above `mod tests` would
/// otherwise hide all the production code between them. Ported from
/// `crates/mds-core/tests/output_cap_funnel.rs`.
fn cfg_test_ranges(code: &str) -> Vec<std::ops::Range<usize>> {
    const ATTR: &str = "#[cfg(test)]";
    let mut ranges = Vec::new();
    let mut from = 0usize;
    // Bounded: each iteration moves `from` past the attribute it examined.
    while let Some(rel) = code[from..].find(ATTR) {
        let attr = from + rel;
        let item = attr + ATTR.len();
        from = item;
        let end = match (code[item..].find('{'), code[item..].find(';')) {
            (Some(bo), semi) if semi.is_none_or(|s| bo < s) => {
                match_brace(code, item + bo).map(|close| close + 1)
            }
            (_, Some(so)) => Some(item + so + 1),
            _ => None,
        };
        if let Some(end) = end {
            ranges.push(attr..end);
            from = end;
        }
    }
    ranges
}

/// `text` with every byte in `ranges` (except newlines) replaced by a space.
fn blank_ranges(text: &str, ranges: &[std::ops::Range<usize>]) -> String {
    let mut out = text.as_bytes().to_vec();
    for range in ranges {
        for byte in &mut out[range.clone()] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    }
    String::from_utf8(out).expect("blanking with ASCII spaces keeps UTF-8 valid")
}

/// Is the byte before `i` part of an identifier (so `r` is a suffix, not a raw-string
/// prefix, e.g. `str` / `for`)?
fn prev_is_ident_byte(b: &[u8], i: usize) -> bool {
    i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')
}

/// Index of the `}` matching the `{` at `open` in already-masked text.
fn match_brace(text: &str, open: usize) -> Option<usize> {
    let b = text.as_bytes();
    let mut depth = 0i32;
    let mut i = open;
    while i < b.len() {
        match b[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}
