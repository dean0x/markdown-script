//! `mds changes`: what changed in the values from addresses of a live folder, the newest
//! change first. It reads the records that the program of the folder keeps, so it needs
//! no program, and it makes nothing on disk.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use mds::MdsError;
use mds_runtime::history::{self, Change};
use mds_runtime::notice::utc;
use mds_runtime::state::LiveFolder;

use super::read_page::folder_of_page;
use super::status::Report;
use super::{environment, failed, recorded_state, Folder};
use crate::output::{ewriteln, safe_inline, safe_path};

/// What a side shows of a field that is not there.
const NO_FIELD: &str = "(no field)";

/// `mds changes`. The result is the exit code, as that of `mds status`: 0 also with no
/// change or with a folder that this computer does not know, and 2 for a path that is no
/// page of a live folder.
pub(crate) fn run_changes(place: Option<PathBuf>) -> Result<i32, MdsError> {
    match place {
        Some(page) if is_page_file(&page) => of_page(&page),
        folder => of_folder(&Folder::open(folder)?),
    }
}

/// Whether `place` names a page file or a template, which can be missing.
fn is_page_file(place: &Path) -> bool {
    let of_a_page = |kind| kind == "md" || kind == "mds";
    !place.is_dir() && place.extension().is_some_and(of_a_page)
}

fn of_folder(folder: &Folder) -> Result<i32, MdsError> {
    let Some(live) = recorded_state(folder)? else {
        let mut report = Report::default();
        report.line(format_args!(
            "This computer does not know {} as a live folder. {} makes it one.",
            folder.name(),
            folder.command("start", "")
        ));
        report.print()?;
        return Ok(0);
    };
    tell(
        folder,
        &changes(&live)?,
        format_args!("the pages of {}", folder.name()),
    )
}

fn of_page(path: &Path) -> Result<i32, MdsError> {
    let Some((live, page)) = history::page_of(environment, path) else {
        ewriteln!(
            "{}: is not a page of a live folder.",
            safe_inline(safe_path(path))
        );
        return Ok(2);
    };
    let mut found = changes(&live)?;
    found.retain(|change| change.page == page);
    let folder = folder_of_page(path);
    let of = folder.file(&format!("{page}.md"));
    tell(&folder, &found, format_args!("{of}"))
}

fn changes(live: &LiveFolder) -> Result<Vec<Change>, MdsError> {
    history::changes_of(live, SystemTime::now()).map_err(failed)
}

/// Print one block for each change of `folder`, or one sentence that names `of`.
fn tell(folder: &Folder, changes: &[Change], of: std::fmt::Arguments<'_>) -> Result<i32, MdsError> {
    let mut report = Report::default();
    if changes.is_empty() {
        report.line(format_args!("No change is recorded for {of}."));
    }
    for change in changes {
        block(&mut report, folder, change);
    }
    report.print()?;
    Ok(0)
}

fn block(report: &mut Report, folder: &Folder, change: &Change) {
    report.line(format_args!(
        "{} {}: {} from {}",
        utc(change.at),
        folder.file(&format!("{}.md", change.page)),
        change.entry,
        change.origin
    ));
    if change.fields.is_empty() {
        report.line("  changed");
        return;
    }
    for field in &change.fields {
        let path = match field.path.as_str() {
            "" => String::new(),
            path => format!("{path}: "),
        };
        report.line(format_args!(
            "  {path}{} -> {}",
            field.before.as_deref().unwrap_or(NO_FIELD),
            field.after.as_deref().unwrap_or(NO_FIELD)
        ));
    }
    // With values that are too large the count says too little.
    if change.uncounted {
        report.line("  and more");
    } else if change.more > 0 {
        report.line(format_args!("  and {} more", change.more));
    }
}
