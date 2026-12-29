//! The block of one live folder in the exclude file of Git.
//!
//! The block is between two marker lines that hold the ID of the folder. It names each
//! page from the top of the work tree, `.ignore` of the live folder and the temporary
//! files of the writer. A name stays in the block while its file is a live page, or can
//! not be read. All text
//! outside the block stays byte for byte, so two live folders, or a person, can share
//! the file. The file is replaced only while it is unchanged since it was read. No link
//! below the folder of the repository is followed on the way to it.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::Path;

use crate::text::{io_cause, safe_inline};
use crate::write::{
    read_capped, replace_shared, CappedRead, PrivateIo, WriteTarget, TEMP_PREFIX, TEMP_SUFFIX,
};

/// Where the exclude file is, below the folder that all work trees of a repository share.
pub const FILE: &str = "info/exclude";
/// The most tries to replace an exclude file that changes.
pub const MAX_TRIES: u32 = 8;
/// The largest exclude file that is changed.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Write the block of the folder `id` into the exclude file of the repository whose
/// common folder is `common`: the pages `pages` of the folder `prefix`, which is empty
/// at the top of the work tree and else ends with `/`. `is_live` says whether a path from
/// the top is a live page. `between` runs after each read, for a test.
///
/// # Errors
///
/// The reason, with no path.
pub fn write_block(
    common: &Path,
    id: &str,
    prefix: &str,
    pages: &BTreeSet<String>,
    is_live: &dyn Fn(&str) -> bool,
    between: &mut dyn FnMut(),
) -> Result<(), String> {
    change(common, between, &|old| {
        Some(rewrite(old, id, prefix, pages, is_live))
    })
}

/// Drop from the block of the folder `id` each name that `is_live` says is no live page.
/// An exclude file with no such block stays as it is. The arguments are those of
/// [`write_block`].
///
/// # Errors
///
/// The reason, with no path.
pub fn free_names(
    common: &Path,
    id: &str,
    prefix: &str,
    is_live: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    change(common, &mut || {}, &|old| {
        let lines: Vec<&[u8]> = old.split_inclusive(|byte| *byte == b'\n').collect();
        block_of(&lines, id)?;
        Some(rewrite(old, id, prefix, &BTreeSet::new(), is_live))
    })
}

/// Replace the exclude file of `common` with what `new` makes of it, while it is the file
/// that was read. `None` leaves it.
fn change(
    common: &Path,
    between: &mut dyn FnMut(),
    new: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
) -> Result<(), String> {
    // A link at `info` would take the write to another folder.
    match fs::symlink_metadata(common.join("info")) {
        Ok(meta) if !meta.is_dir() => {
            return Err(refused("info in the repository is a link or not a folder"));
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound => {
            return Err(refused(&safe_inline(io_cause(&e))));
        }
        _ => {}
    }
    let target = WriteTarget::below(common, common, Path::new(FILE));
    for _ in 0..MAX_TRIES {
        let old = match read_capped(&target, MAX_BYTES).map_err(failed)? {
            None => None,
            Some(CappedRead::Bytes { bytes, .. }) => Some(bytes),
            Some(CappedRead::TooLarge) => return Err("the exclude file is too large".to_owned()),
        };
        between();
        let Some(new) = new(old.as_deref().unwrap_or_default()) else {
            return Ok(());
        };
        if old.as_ref() == Some(&new)
            || replace_shared(&target, old.as_deref(), &new).map_err(failed)?
        {
            return Ok(());
        }
    }
    Err("the exclude file changed each time it was written".to_owned())
}

fn failed(failure: PrivateIo) -> String {
    let cause = match failure {
        PrivateIo::Link => "it is a link".to_owned(),
        PrivateIo::NotAFile => "it is not a regular file".to_owned(),
        PrivateIo::Io(e) | PrivateIo::NotSynced(e) => safe_inline(io_cause(&e)),
        _ => "it can not be used".to_owned(),
    };
    refused(&cause)
}

/// The reason why the exclude file is not written, from its cause.
pub(crate) fn refused(cause: &str) -> String {
    format!("the exclude file of Git can not be written: {cause}")
}

/// `text` with each sign of the pattern language taken as itself.
fn escape(text: &str) -> String {
    let mut pattern = String::with_capacity(text.len());
    for sign in text.chars() {
        if matches!(sign, '\\' | '*' | '?' | '[' | ']' | '!' | '#') {
            pattern.push('\\');
        }
        pattern.push(sign);
    }
    pattern
}

/// The path from the top that the line `/…` names; `None` for a line that is a pattern
/// for more than one name.
fn named(line: &[u8]) -> Option<String> {
    let mut signs = std::str::from_utf8(line).ok()?.strip_prefix('/')?.chars();
    let mut name = String::new();
    while let Some(sign) = signs.next() {
        match sign {
            '\\' => name.push(signs.next()?),
            '*' | '?' | '[' => return None,
            sign => name.push(sign),
        }
    }
    Some(name)
}

/// A line without its end.
fn content(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn first_line(id: &str) -> String {
    format!("# >>> mds live folder {id} >>>")
}

fn last_line(id: &str) -> String {
    format!("# <<< mds live folder {id} <<<")
}

/// The first and the last line of the last whole block of the folder `id`: a first line
/// with no last line is text of a person.
fn block_of(lines: &[&[u8]], id: &str) -> Option<(usize, usize)> {
    let (start, end) = (first_line(id), last_line(id));
    let mut block = None;
    let mut open = None;
    for (at, line) in lines.iter().enumerate() {
        if content(line) == start.as_bytes() {
            open = Some(at);
        } else if content(line) == end.as_bytes() {
            if let Some(open) = open.take() {
                block = Some((open, at));
            }
        }
    }
    block
}

/// The exclude file `old` with the block of the folder `id` as it is now.
fn rewrite(
    old: &[u8],
    id: &str,
    prefix: &str,
    pages: &BTreeSet<String>,
    is_live: &dyn Fn(&str) -> bool,
) -> Vec<u8> {
    let lines: Vec<&[u8]> = old.split_inclusive(|byte| *byte == b'\n').collect();
    let block = block_of(&lines, id);

    let own_ignore = format!("{prefix}.ignore");
    let mut names: BTreeSet<String> = pages
        .iter()
        .map(|page| format!("{prefix}{page}.md"))
        .collect();
    if let Some((open, close)) = block {
        let before = lines[open + 1..close]
            .iter()
            .filter_map(|line| named(content(line)));
        names.extend(before.filter(|name| *name != own_ignore && is_live(name)));
    }
    // A temporary file is beside its page.
    let mut folders: BTreeSet<&str> = names
        .iter()
        .filter_map(|name| name.rsplit_once('/').map(|(folder, _)| folder))
        .collect();
    let live = prefix.strip_suffix('/').unwrap_or_default();
    folders.insert(live);

    let mut new = format!("{}\n/{}\n", first_line(id), escape(&own_ignore));
    for folder in folders {
        let folder = match folder {
            "" => String::new(),
            folder => format!("{}/", escape(folder)),
        };
        new.push_str(&format!("/{folder}{TEMP_PREFIX}*{TEMP_SUFFIX}\n"));
    }
    for name in &names {
        new.push_str(&format!("/{}\n", escape(name)));
    }
    new.push_str(&last_line(id));
    new.push('\n');

    match block {
        Some((open, close)) => [
            lines[..open].concat(),
            new.into_bytes(),
            lines[close + 1..].concat(),
        ]
        .concat(),
        None => {
            let mut all = old.to_vec();
            if !all.is_empty() && !all.ends_with(b"\n") {
                all.push(b'\n');
            }
            all.extend_from_slice(new.as_bytes());
            all
        }
    }
}
