//! Write funnel of the file writer: every write, rename and removal of a file in this
//! crate is in `write.rs`, and there only at the sites [`ALLOWED_RAW_WRITES`] lists, each
//! with its reason. A raw write in any other file of `src/` fails. It also pins the tail
//! of the primitive ([`primitive_pin_violations`]): the unix arm syncs the temporary file
//! and then its directory, renames with `renameat` and restores a mode with `fchmod`; the
//! Windows arm syncs the temporary file and renames it with std's `fs::rename`.
//!
//! The command line holds its own sources to the same rule in
//! `crates/mds-cli/tests/write_funnel.rs`, whose lexical limits are the limits of this
//! scan too. The needles and the scanner are the same: integration-test binaries are
//! separate crates and cannot share code across crates.

use std::path::{Path, PathBuf};

/// Raw write entry points that must be funnelled: the list of the command line's gate,
/// which says what each one does.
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

/// Sites of the writer that keep a raw write: `(file basename, needle, max hits, why)`.
/// `max` is exact: an entry whose count differs fails, so a removed site cannot leave a
/// licence behind for a later raw write.
const ALLOWED_RAW_WRITES: &[(&str, &str, usize, &str)] = &[
    (
        "write.rs",
        "create_dir_all(",
        2,
        "the primitive creates a missing anchor by path, as the user typed it, in its unix \
         and its Windows arm (#160); nothing below the anchor is created this way",
    ),
    (
        "write.rs",
        "create_dir(",
        1,
        "the primitive's Windows arm creates a missing directory below the anchor by path, \
         once its parent is checked not to be a link — the residual SECURITY.md documents \
         (#160)",
    ),
    (
        "write.rs",
        "mkdirat(",
        1,
        "the primitive's unix walk creates a missing directory below the anchor in the one \
         above it (#160)",
    ),
    (
        "write.rs",
        "openat(",
        7,
        "the primitive's unix walk: the anchor, and each directory below it without \
         following a symlink — one call each, made again once the directory is created, \
         or to read where a search-only open is refused — the directory a rewrite's \
         rename was made in, opened again to read so it can be synced, the temporary \
         file, created new without following one, and one read-only open for a rewrite, \
         a removal's proof, or a capped cache read, without following a symlink; also \
         the file a new file's commit writes in \
         place on a filesystem without hard links, created new without following one \
         (#160); and the lock file of a folder, made for its owner alone without \
         following a symlink",
    ),
    (
        "write.rs",
        "renameat(",
        1,
        "the primitive's unix tail: the temporary file renamed over the target in the \
         directory the walk opened (#160)",
    ),
    (
        "write.rs",
        "renameat_with(",
        1,
        "a new file's commit (`mds init` without `--force`): the temporary file renamed \
         onto the target in the directory the walk opened, never over a file there \
         (#160)",
    ),
    (
        "write.rs",
        "fs::linkat(",
        1,
        "a new file's commit where no rename that never replaces is to be had: the \
         temporary file linked to the target in the directory the walk opened, which \
         fails on a file there (#160)",
    ),
    (
        "write.rs",
        "unlinkat(",
        3,
        "the temporary file's guard: a temporary file not renamed over its target — a \
         failed write's, or a linked one's — removed from the directory the walk opened; \
         `remove_proven`'s unix arm: a file proven, removed from the directory the walk \
         opened while its name is still that file; and a new file written in place whose \
         write failed part-way, removed from that directory while its name is still the \
         file it created (#160)",
    ),
    (
        "write.rs",
        "remove_file(",
        1,
        "`remove_proven`'s Windows arm: a file proven, removed by path once each directory \
         below the anchor is checked not to be a link — the residual SECURITY.md documents \
         (#160)",
    ),
    (
        "write.rs",
        "make_in(",
        1,
        "the primitive's Windows arm: the temporary file, given a name of tempfile's beside \
         the target in the directory the walk checked (#160)",
    ),
    (
        "write.rs",
        ".create_new(",
        1,
        "the primitive's Windows arm: the temporary file `make_in` names, created new — a \
         plain file, never one tempfile marks temporary, which a rename by std would leave \
         marked (#160)",
    ),
    (
        "write.rs",
        "fs::rename(",
        1,
        "the primitive's Windows arm: the temporary file renamed over the target by path, \
         once the target is checked, when the commit may replace it — std's rename, which \
         replaces a file another program holds open where tempfile's `persist` fails; the \
         primitive pin holds it in `mod windows` (#160)",
    ),
    (
        "write.rs",
        "persist_noclobber(",
        1,
        "a new file's commit on Windows: the temporary file moved onto the target by path \
         without replacing, which fails on a file there (#160)",
    ),
];

#[test]
fn write_sites_are_funnelled() {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let files = rust_files(&src_dir);

    // Non-vacuity: the source tree was walked.
    assert!(
        files.len() >= 3,
        "non-vacuity: expected to walk at least 3 source files under {}, found {}",
        src_dir.display(),
        files.len()
    );

    let mut violations: Vec<String> = Vec::new();
    // Hits observed per allow-list entry, indexed in step with ALLOWED_RAW_WRITES.
    let mut allowed_seen = vec![0usize; ALLOWED_RAW_WRITES.len()];
    let mut durability_pin_checked = false;

    for file in &files {
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .expect("source file names are UTF-8");
        let raw = std::fs::read_to_string(file).expect("source must be readable");
        let code = blank_cfg_test_items(&mask_comments_and_strings(&raw));

        // Lexical pin for the tail of the primitive itself: the funnel is only worth
        // enforcing while what sits at the end of it still syncs and renames.
        if name == "write.rs" {
            let pins = primitive_pin_violations(&code);
            assert!(
                pins.is_empty(),
                "the write primitive's tail moved — the funnel guard is pointless if the \
                 choke point stops being durable or anchored:\n{}",
                pins.join("\n")
            );
            durability_pin_checked = true;
        }

        violations.extend(file_violations(name, &code, &mut allowed_seen));
    }

    assert!(
        durability_pin_checked,
        "non-vacuity: write.rs was never scanned — the walk did not reach the choke point"
    );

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
         Route the write through `write::atomic_write_file` — `Parents::Create` makes it \
         create the directories an output goes in. If a site genuinely must stay raw, add \
         it to ALLOWED_RAW_WRITES with a written justification.",
        violations.len(),
        violations.join("\n")
    );
}

/// The files that may call the write with no sync, and how often. What they write may be
/// lost in a crash, and their reader takes a damaged file as no entry: a value, which is
/// asked for again, the kept text of a page, and the record of changes of a page. The
/// records of the pages, a yes and pages are synced.
const UNSYNCED_CALLERS: &[(&str, usize)] = &[("history.rs", 1), ("publish.rs", 1), ("store.rs", 1)];

#[test]
fn only_what_may_be_lost_is_written_with_no_sync() {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let callers: Vec<(String, usize)> = rust_files(&src_dir)
        .iter()
        // The function is in the writer.
        .filter(|file| !file.ends_with("write.rs"))
        .filter_map(|file| {
            let raw = std::fs::read_to_string(file).expect("source must be readable");
            let code = blank_cfg_test_items(&mask_comments_and_strings(&raw));
            let calls = needle_lines(&code, "replace_private_unsynced(").len();
            let name = file.file_name()?.to_str()?.to_owned();
            (calls > 0).then_some((name, calls))
        })
        .collect();
    let allowed: Vec<(String, usize)> = UNSYNCED_CALLERS
        .iter()
        .map(|&(name, calls)| (name.to_owned(), calls))
        .collect();
    assert_eq!(callers, allowed);
}

/// The raw writes in the file `name`, whose masked and test-blanked text is `code`, that
/// no licence covers. Each hit a licence covers is counted in `allowed_seen`, indexed in
/// step with [`ALLOWED_RAW_WRITES`].
fn file_violations(name: &str, code: &str, allowed_seen: &mut [usize]) -> Vec<String> {
    let mut violations = Vec::new();
    for needle in NEEDLES {
        let hits = needle_lines(code, needle);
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

/// A licence covers its own file and its own count: the writer's rename in another file,
/// or a second one beside the licensed one, is a violation.
#[test]
fn a_licence_covers_its_file_and_its_count_alone() {
    let rename = "fn f(a: &Path, b: &Path) { let _ = std::fs::rename(a, b); }\n";
    let violations = |name: &str, code: &str| {
        let masked = blank_cfg_test_items(&mask_comments_and_strings(code));
        file_violations(name, &masked, &mut vec![0usize; ALLOWED_RAW_WRITES.len()])
    };
    assert_eq!(violations("write.rs", rename), Vec::<String>::new());
    assert_eq!(violations("text.rs", rename).len(), 1, "another file");
    assert_eq!(
        violations("write.rs", &rename.repeat(2)).len(),
        1,
        "a second one"
    );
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

/// The primitive's tail, pinned on synthetic sources: a unix arm that syncs the temporary
/// file and its directory, renames with `renameat` and restores a mode with `fchmod`, and
/// a Windows arm that syncs the temporary file and renames it with std's `fs::rename`,
/// pass; each one dropped, alone, fails, and so does a Windows arm that moves the file
/// with tempfile's `persist` in place of that rename, or renames it twice.
#[test]
fn the_primitive_pins_flag_a_tail_that_stopped_syncing() {
    let unix = |body: &str| {
        format!("mod unix {{ fn w() {{ {body} }} }}\nmod windows {{ fn w() {{ t.as_file().sync_all(); std::fs::rename(t.path(), p); }} }}")
    };
    let complete =
        unix("fs::fchmod(&f, m); f.sync_all(); fs::renameat(d, t, d, n); dir.sync_all();");
    assert_eq!(primitive_pin_violations(&complete), Vec::<String>::new());

    for (dropped, body) in [
        (
            "the directory sync",
            "fs::fchmod(&f, m); f.sync_all(); fs::renameat(d, t, d, n);",
        ),
        (
            "renameat",
            "fs::fchmod(&f, m); f.sync_all(); std::fs::rename(t, n); dir.sync_all();",
        ),
        (
            "fchmod",
            "f.sync_all(); fs::renameat(d, t, d, n); dir.sync_all();",
        ),
    ] {
        assert_eq!(
            primitive_pin_violations(&unix(body)).len(),
            1,
            "dropping {dropped} must be flagged"
        );
    }
    let windows = complete.replace("t.as_file().sync_all();", "");
    assert_eq!(
        primitive_pin_violations(&windows).len(),
        1,
        "the Windows sync"
    );
    let windows = complete.replace("std::fs::rename(t.path(), p);", "");
    assert_eq!(
        primitive_pin_violations(&windows).len(),
        1,
        "the Windows rename"
    );
    let windows = complete.replace("std::fs::rename(t.path(), p);", "t.persist(p);");
    assert_eq!(
        primitive_pin_violations(&windows).len(),
        1,
        "tempfile's persist in place of the Windows rename"
    );
    let windows = complete.replace(
        "std::fs::rename(t.path(), p);",
        "std::fs::rename(t.path(), p); std::fs::rename(p, q);",
    );
    assert_eq!(
        primitive_pin_violations(&windows).len(),
        1,
        "a second Windows rename"
    );
    assert_eq!(
        primitive_pin_violations("fn f() {}").len(),
        2,
        "a primitive with neither arm"
    );
}

/// What the primitive's masked source `code` no longer does at its tail: one line per
/// pin missed. The unix arm (`mod unix`) must call `.sync_all()` exactly twice — the
/// temporary file before the rename and its directory after it, the durable tier's two
/// syncs — rename with `renameat(` and restore a replaced file's mode with `fchmod(`;
/// the Windows arm (`mod windows`) must call `.sync_all()` exactly once and `fs::rename(`
/// exactly once — std's rename, never tempfile's `persist`, which fails over a file
/// another program holds open (#160). With write.rs's one `fs::rename(` licence, that
/// rename is the only one write.rs makes by path.
fn primitive_pin_violations(code: &str) -> Vec<String> {
    let mut missed = Vec::new();
    match module_block(code, "unix") {
        Some(unix) => {
            let syncs = count_occurrences(unix, ".sync_all()");
            if syncs != 2 {
                missed.push(format!(
                    "  mod unix: {syncs} .sync_all() call(s); the temporary file and its \
                     directory need one each"
                ));
            }
            for (needle, why) in [
                (
                    "renameat(",
                    "the rename relative to the directory it walked to",
                ),
                (
                    "fchmod(",
                    "the mode restored on the temporary file's own descriptor",
                ),
            ] {
                if !unix.contains(needle) {
                    missed.push(format!("  mod unix: no {needle}: {why}"));
                }
            }
        }
        None => missed.push("  no mod unix".to_owned()),
    }
    match module_block(code, "windows") {
        Some(windows) => {
            let syncs = count_occurrences(windows, ".sync_all()");
            let renames = count_occurrences(windows, "fs::rename(");
            if syncs != 1 || renames != 1 {
                missed.push(format!(
                    "  mod windows: {syncs} .sync_all() call(s) and {renames} fs::rename( \
                     call(s); the temporary file needs one sync, and one rename by std, which \
                     replaces a file another program holds open"
                ));
            }
        }
        None => missed.push("  no mod windows".to_owned()),
    }
    missed
}

/// The body of `mod name { … }` in already-masked source, brace-matched.
fn module_block<'a>(code: &'a str, name: &str) -> Option<&'a str> {
    module_range(code, name).map(|range| &code[range])
}

/// The byte range of `mod name { … }` in already-masked source, from `mod` to the brace
/// matching its `{`.
fn module_range(code: &str, name: &str) -> Option<std::ops::Range<usize>> {
    let header = format!("mod {name} {{");
    let start = code.find(&header)?;
    let close = match_brace(code, start + header.len() - 1)?;
    Some(start..close + 1)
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
