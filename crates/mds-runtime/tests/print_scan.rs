//! The library writes to no standard stream and does not end the process. It is the file
//! writer of the command line, and the command line owns its output: it prints only
//! through its own checked writers.
//!
//! The scan reads every `.rs` file under `src/` by a recursive walk and checks that each
//! declared module is a file of the walk, so a new or moved module can not stay unread.
//! In code, not in a comment, a string or a `#[cfg(test)]` item, it refuses the print and
//! debug macros, the standard streams and the end of the process. File writes are the
//! work of this crate: `tests/write_funnel.rs` holds them.
//!
//! Controls: each refused form, planted in a child module of a fixture tree, is found;
//! the same forms in comments, strings and test items are not; a module with no file is
//! found; a walk that finds no file fails.

use std::fs;
use std::path::{Path, PathBuf};

/// Macros that write to a standard stream.
const MACROS: &[&str] = &["print", "println", "eprint", "eprintln", "dbg"];

/// Names that open a standard stream.
const NAMES: &[&str] = &["stdout", "stderr", "Stdout", "Stderr"];

/// What may not follow `process::`: a call that ends the process, and an import that
/// could bring one in under its bare name.
const PROCESS_ENDS: &[&str] = &["exit", "abort", "{", "*"];

/// The pipes of a child program, as `(file, form, count)`: the streams of another
/// program, not of this one. The count is exact, so a form that goes leaves no licence.
const CHILD_PIPES: &[(&str, &str, usize)] = &[
    ("repo.rs", "child.stdout.take()", 1),
    ("repo.rs", ".stdout(Stdio::piped())", 1),
    ("repo.rs", ".stderr(Stdio::null())", 1),
    ("autostart/system.rs", "child.stdout.take()", 1),
    ("autostart/system.rs", "child.stderr.take()", 1),
    ("autostart/system.rs", ".stdout(Stdio::piped())", 1),
    ("autostart/system.rs", ".stderr(Stdio::piped())", 1),
];

/// `code` of the file `name` without its [`CHILD_PIPES`], and each count that differs.
fn without_child_pipes(name: &str, mut code: String, found: &mut Vec<String>) -> String {
    for (file, form, count) in CHILD_PIPES {
        if *file != name {
            continue;
        }
        let seen = code.matches(form).count();
        if seen != *count {
            found.push(format!("{name}: {seen} of `{form}`, not {count}"));
        }
        code = code.replace(form, "");
    }
    code
}

/// The files that the walk of `src/` must read.
const KNOWN_FILES: &[&str] = &[
    "base.rs",
    "lib.rs",
    "policy.rs",
    "state.rs",
    "text.rs",
    "trust.rs",
    "write.rs",
];

/// The deepest directory level that the walk reads.
const MAX_DIRS: usize = 64;

/// Every `.rs` file under `root`, by its path below `root` with `/` between names, with
/// its text, in name order.
fn walk(root: &Path) -> Vec<(String, String)> {
    let mut pending: Vec<PathBuf> = vec![root.to_path_buf()];
    let mut files = Vec::new();
    for _ in 0..MAX_DIRS {
        let Some(dir) = pending.pop() else { break };
        for entry in fs::read_dir(&dir).expect("read a source directory") {
            let path = entry.expect("read a source directory entry").path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let below = path.strip_prefix(root).expect("a path below the root");
                let name = below
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                files.push((name, fs::read_to_string(&path).expect("read a source")));
            }
        }
    }
    assert!(
        pending.is_empty(),
        "the source tree nests deeper than the bound of the walk"
    );
    files.sort();
    files
}

/// `src` with the text of each comment and each string or character literal replaced by
/// spaces. Line breaks stay, so a byte offset keeps its line.
fn mask(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let blank = |c: char| if c == '\n' { '\n' } else { ' ' };
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                out.push(' ');
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            let mut depth = 0usize;
            while i < chars.len() {
                let pair = (chars[i], chars.get(i + 1).copied());
                if pair == ('/', Some('*')) {
                    depth += 1;
                    out.push_str("  ");
                    i += 2;
                } else if pair == ('*', Some('/')) {
                    depth -= 1;
                    out.push_str("  ");
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    out.push(blank(chars[i]));
                    i += 1;
                }
            }
        } else if c == '"' {
            out.push('"');
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    out.push(' ');
                    i += 1;
                }
                out.push(blank(chars[i]));
                i += 1;
            }
            if i < chars.len() {
                out.push('"');
                i += 1;
            }
        } else if let Some(hashes) = raw_string_start(&chars, i) {
            // `r`, the hashes and the quote stay; the text up to the closing quote and
            // the same count of hashes is masked.
            let open = i + 1 + hashes;
            out.extend(&chars[i..=open]);
            i = open + 1;
            while i < chars.len() && !closes_raw(&chars, i, hashes) {
                out.push(blank(chars[i]));
                i += 1;
            }
            let close = (i + 1 + hashes).min(chars.len());
            out.extend(&chars[i..close]);
            i = close;
        } else if c == '\'' {
            match char_literal_end(&chars, i) {
                Some(end) => {
                    out.push('\'');
                    out.extend(chars[i + 1..end].iter().map(|c| blank(*c)));
                    out.push('\'');
                    i = end + 1;
                }
                // A lifetime or a label.
                None => {
                    out.push('\'');
                    i += 1;
                }
            }
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The count of hashes of a raw string that starts at `i` (`r"`, `r#"`, `br"`), or
/// `None` when no raw string starts there.
fn raw_string_start(chars: &[char], i: usize) -> Option<usize> {
    if chars[i] != 'r' {
        return None;
    }
    let before = i.checked_sub(1).map(|j| chars[j]);
    let prefix_ok = match before {
        None => true,
        Some('b') => i < 2 || !is_ident_char(chars[i - 2]),
        Some(prev) => !is_ident_char(prev),
    };
    if !prefix_ok {
        return None;
    }
    let hashes = chars[i + 1..].iter().take_while(|c| **c == '#').count();
    (chars.get(i + 1 + hashes) == Some(&'"')).then_some(hashes)
}

/// A quote at `i` followed by `hashes` hashes ends a raw string.
fn closes_raw(chars: &[char], i: usize, hashes: usize) -> bool {
    chars[i] == '"' && (1..=hashes).all(|n| chars.get(i + n) == Some(&'#'))
}

/// The index of the closing quote of a character literal that opens at `i`, or `None`
/// for a lifetime or a label.
fn char_literal_end(chars: &[char], i: usize) -> Option<usize> {
    match chars.get(i + 1) {
        // An escape: `'\n'`, `'\''`, `'\u{7f}'`.
        Some('\\') => (i + 3..chars.len().min(i + 14)).find(|&j| chars[j] == '\''),
        Some(_) if chars.get(i + 2) == Some(&'\'') => Some(i + 2),
        _ => None,
    }
}

/// Each identifier of masked `code` with its byte offset and the text after it.
fn idents(code: &str) -> Vec<(usize, &str, &str)> {
    let mut found = Vec::new();
    let mut start = None;
    for (at, c) in code.char_indices().chain([(code.len(), ' ')]) {
        match (start, is_ident_char(c)) {
            (None, true) => start = Some(at),
            (Some(from), false) => {
                found.push((from, &code[from..at], code[at..].trim_start()));
                start = None;
            }
            _ => {}
        }
    }
    found
}

fn line_of(code: &str, at: usize) -> usize {
    code[..at].matches('\n').count() + 1
}

/// Masked `code` with each `#[cfg(test)]` item replaced by spaces: from the attribute to
/// the item's first `;`, or to the brace that closes its first `{`. Line breaks stay.
fn blank_test_items(code: &str) -> String {
    const ATTR: &str = "#[cfg(test)]";
    let mut out = code.as_bytes().to_vec();
    let mut from = 0;
    // Each turn moves `from` past the attribute that it read.
    while let Some(found) = code[from..].find(ATTR) {
        let start = from + found;
        from = start + ATTR.len();
        let Some(end) = item_end(&code[from..]).map(|len| from + len) else {
            continue;
        };
        for byte in &mut out[start..end] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
        from = end;
    }
    String::from_utf8(out).expect("spaces keep the text UTF-8")
}

/// The length of the item at the start of masked `code`, or `None` when it has no end.
fn item_end(code: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (at, c) in code.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            ';' if depth == 0 => return Some(at + 1),
            _ => {}
        }
    }
    None
}

/// Each refused form in the code of `files`, as `file:line: form`.
fn print_findings(files: &[(String, String)]) -> Vec<String> {
    let mut found = Vec::new();
    for (name, src) in files {
        let code = without_child_pipes(name, blank_test_items(&mask(src)), &mut found);
        for (at, ident, rest) in idents(&code) {
            let after_path = |end: &&str| {
                rest.strip_prefix("::")
                    .is_some_and(|tail| tail.trim_start().starts_with(*end))
            };
            let form =
                if MACROS.contains(&ident) && rest.starts_with('!') && !rest.starts_with("!=") {
                    format!("{ident}!")
                } else if NAMES.contains(&ident) {
                    ident.to_owned()
                } else if ident == "process" && PROCESS_ENDS.iter().any(after_path) {
                    "process::".to_owned()
                } else {
                    continue;
                };
            found.push(format!("{name}:{}: `{form}`", line_of(&code, at)));
        }
    }
    found
}

/// The count of `mod NAME;` declarations in `files`, and each one with no file in the
/// walk, as rustc resolves it with no `#[path]`. A `#[path]` attribute is a finding too.
fn module_findings(files: &[(String, String)]) -> (usize, Vec<String>) {
    let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
    let mut declared = 0;
    let mut found = Vec::new();
    for (name, src) in files {
        let code = mask(src);
        if code.contains("#[path") {
            found.push(format!("{name}: a `#[path]` attribute"));
        }
        let (dir, file) = name.rsplit_once('/').unwrap_or(("", name));
        let stem = file.strip_suffix(".rs").unwrap_or(file);
        let base = match (file, dir) {
            ("lib.rs" | "main.rs" | "mod.rs", dir) => dir.to_owned(),
            (_, "") => stem.to_owned(),
            (_, dir) => format!("{dir}/{stem}"),
        };
        let list = idents(&code);
        for pair in list.windows(2) {
            let [(_, keyword, _), (_, module, rest)] = pair else {
                continue;
            };
            if *keyword != "mod" || !rest.starts_with(';') {
                continue;
            }
            declared += 1;
            let path = |tail: &str| match base.as_str() {
                "" => format!("{module}{tail}"),
                base => format!("{base}/{module}{tail}"),
            };
            if !names.contains(&path(".rs").as_str()) && !names.contains(&path("/mod.rs").as_str())
            {
                found.push(format!("{name}: `mod {module};` has no file in the walk"));
            }
        }
    }
    (declared, found)
}

/// A fixture crate tree in the temporary directory: `lib.rs` declares `outer`, and
/// `outer.rs` declares the child module `outer/inner.rs`. The tree is removed at the end.
struct Fixture(PathBuf);

impl Fixture {
    fn new(test: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "mds-runtime-print-scan-{test}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("outer")).expect("make the fixture tree");
        fs::write(root.join("lib.rs"), "mod outer;\n").expect("write lib.rs");
        fs::write(root.join("outer.rs"), "mod inner;\n").expect("write outer.rs");
        Self(root)
    }

    /// The walk of the tree with `text` in the child module.
    fn with_child(&self, text: &str) -> Vec<(String, String)> {
        fs::write(self.0.join("outer").join("inner.rs"), text).expect("write the child");
        walk(&self.0)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What is wrong with the sources below `root`; empty when nothing is. A walk that does
/// not read each known file fails, so the scan can not pass by reading nothing.
fn source_findings(root: &Path) -> Vec<String> {
    let files = walk(root);
    let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
    let mut found: Vec<String> = KNOWN_FILES
        .iter()
        .filter(|known| !names.contains(known))
        .map(|known| format!("the walk did not read {known}"))
        .collect();
    found.extend(module_findings(&files).1);
    found.extend(print_findings(&files));
    found
}

/// Controls: the pipes of a child program are let through in their file alone, and any
/// other stream there, or one more pipe, is found.
#[test]
fn a_stream_beside_the_pipes_of_a_child_is_found() {
    let pipes = "fn f() { child.stdout.take(); c.stdout(Stdio::piped()).stderr(Stdio::null()); }";
    let found = |name: &str, more: &str| {
        print_findings(&[(name.to_owned(), format!("{pipes}\n{more}"))]).len()
    };
    assert_eq!(found("repo.rs", ""), 0);
    assert_eq!(found("repo.rs", "fn g() { std::io::stderr(); }"), 1);
    assert!(found("repo.rs", "fn g() { child.stdout.take(); }") > 0);
    assert!(found("other.rs", "") > 0);
}

/// The sources of the library hold no refused form, the walk reads each known file, and
/// each declared module is a file of the walk.
#[test]
fn the_sources_write_to_no_stream() {
    assert_eq!(
        source_findings(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src")),
        Vec::<String>::new(),
        "the library must write to no standard stream and not end the process"
    );
}

/// A walk that finds no file reports each known file.
#[test]
fn a_scan_that_finds_no_file_fails() {
    let fixture = Fixture::new("empty");
    let empty = fixture.0.join("empty");
    fs::create_dir(&empty).expect("make an empty directory");
    assert_eq!(source_findings(&empty).len(), KNOWN_FILES.len());
}

/// Each refused form, planted in a child module two levels down, is found at its line.
/// Control: the same forms in comments, strings, character literals and test items give
/// nothing, and the walk reads the child module.
#[test]
fn a_planted_form_in_a_child_module_is_found() {
    const QUOTED: &str = r####"// println!("x"); std::io::stdout(); std::process::exit(1);
/* eprintln!("y"); /* dbg!(1) */ stderr */
pub fn quoted() -> (&'static str, char, char, &'static str) {
    (
        "print!(\"x\") std::process::exit stdout",
        '"',
        '\'',
        r#"stderr "eprint!" Stdout"#,
    )
}
pub fn kept() {
    let _ = (std::process::id(), rustix::process::geteuid());
}
#[cfg(test)]
mod tests {
    fn notice() {
        if true {
            eprintln!("{}", std::process::id());
        }
    }
}
#[cfg(test)]
use std::io::stderr;
"####;
    const PLANTS: &[(&str, &str)] = &[
        ("println!(\"x\");", "println!"),
        ("print!(\"x\");", "print!"),
        ("eprintln!(\"x\");", "eprintln!"),
        ("eprint!(\"x\");", "eprint!"),
        ("dbg!(1);", "dbg!"),
        ("let _ = std::io::stdout();", "stdout"),
        ("let _ = std::io::stderr();", "stderr"),
        ("let _: Option<Stdout> = None;", "Stdout"),
        ("let _: Option<Stderr> = None;", "Stderr"),
        ("std::process::exit(1);", "process::"),
        ("std::process::abort();", "process::"),
        ("use std::process::{exit as end};", "process::"),
        ("use std::process::*;", "process::"),
    ];
    let fixture = Fixture::new("plant");

    let control = fixture.with_child(QUOTED);
    assert!(
        control.iter().any(|(name, _)| name == "outer/inner.rs"),
        "control: the walk reads the child module"
    );
    assert_eq!(
        print_findings(&control),
        Vec::<String>::new(),
        "control: a form in a comment, a string or a test item is not product code"
    );

    for (plant, form) in PLANTS {
        let files = fixture.with_child(&format!("pub fn f() {{\n    {plant}\n}}\n"));
        assert_eq!(
            print_findings(&files),
            vec![format!("outer/inner.rs:2: `{form}`")],
            "{plant}"
        );
    }
    // A test item ends where it ends: the code after it is read.
    let after = fixture.with_child("#[cfg(test)]\nmod tests {}\nfn f() {\n    dbg!(1);\n}\n");
    assert_eq!(print_findings(&after), vec!["outer/inner.rs:4: `dbg!`"]);
}

/// A declared module with no file in the walk is found, and so is a `#[path]`
/// attribute, which the resolution of the walk does not model. Control: the fixture
/// tree with a child that declares nothing gives nothing.
#[test]
fn a_module_outside_the_walk_is_found() {
    let fixture = Fixture::new("module");
    assert_eq!(
        module_findings(&fixture.with_child("pub fn f() {}\n")),
        (2, Vec::new()),
        "control: every module is a file of the walk"
    );
    assert_eq!(
        module_findings(&fixture.with_child("mod gone;\n")),
        (
            3,
            vec!["outer/inner.rs: `mod gone;` has no file in the walk".to_owned()]
        )
    );
    let (_, found) = module_findings(&fixture.with_child("#[path = \"x.rs\"]\nmod moved;\n"));
    assert!(
        found.contains(&"outer/inner.rs: a `#[path]` attribute".to_owned()),
        "{found:?}"
    );
}
