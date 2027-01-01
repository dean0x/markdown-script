//! The example page that `mds start` offers for a folder with no template.

use std::ffi::OsString;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use mds::{AllowItem, MdsError};
use mds_runtime::folder::list_pages;
use mds_runtime::publisher::PageSpec;
use mds_runtime::trust::{self, PersonAtTerminal};
use mds_runtime::write::{self, DirIdentity, Durability, NotCreated, Parents, Removal};

use super::ask_person::{Answer, Question};
use super::{failed, open_state, Folder, PageGuard};
use crate::output::{ewriteln, safe_inline, WriteTarget};

/// The address that the example reads.
pub(super) const ORIGIN: &str = "https://endoflife.date";

/// The example of `LIVE.md`.
const TEMPLATE: &str = include_str!("node.mds");

/// The most entries of the folder that are counted and looked at.
const MAX_ENTRIES: usize = 10_000;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Offered {
    Added,
    No,
    NotATerminal,
}

/// Offer the example, and on a yes write its template and store the yes for its address.
/// `origin` is the address that the template reads, `answer` asks, and `var` gives the
/// environment of the state folder.
pub(super) fn offer(
    folder: &Folder,
    origin: &str,
    answer: impl FnOnce(Question) -> Answer,
    var: impl FnMut(&str) -> Option<OsString>,
) -> Result<Offered, MdsError> {
    let Some(name) = free_name(&folder.path) else {
        ewriteln!("No name is free for the example. Your pages stay as they are.");
        return Ok(Offered::No);
    };
    let count = markdown_pages(&folder.path);
    ewriteln!(
        "{} has {} Markdown {} and no live page. Your pages stay as they are.",
        safe_inline(folder.name()),
        safe_inline(count),
        safe_inline(if count == 1 { "page" } else { "pages" })
    );
    ewriteln!(
        "I can add one example: {}, the Node.js versions that get security fixes now.",
        safe_inline(folder.file(&format!("{name}.md")))
    );
    ewriteln!(
        "It reads {}. The request sends only this address. No text of this folder leaves.",
        safe_inline(origin)
    );
    match answer(Question::Example) {
        Answer::Yes => {
            add(folder, &name, origin, var)?;
            Ok(Offered::Added)
        }
        Answer::No => {
            ewriteln!(
                "To make a page, put a template in {}/ and run {} again.",
                safe_inline(folder.file("_templates")),
                safe_inline(folder.command("start", ""))
            );
            Ok(Offered::No)
        }
        Answer::NotATerminal => Ok(Offered::NotATerminal),
    }
}

/// The entries of `dir`, at most [`MAX_ENTRIES`].
fn entries(dir: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .take(MAX_ENTRIES)
        .filter_map(Result::ok)
}

/// The Markdown files directly in the folder.
fn markdown_pages(folder: &Path) -> usize {
    entries(folder)
        .filter(|entry| {
            let name = entry.file_name();
            let markdown = Path::new(&name)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"));
            markdown && name != "LIVE.md" && entry.file_type().is_ok_and(|kind| !kind.is_dir())
        })
        .count()
}

/// The first name of the example that no file, link or template has, in any capitals.
fn free_name(folder: &Path) -> Option<String> {
    let templates = folder.join("_templates");
    let names = ["node".to_owned(), "node-versions".to_owned()]
        .into_iter()
        .chain((2..=9).map(|number| format!("node-versions-{number}")));
    let taken = |dir: &Path, file: &str| {
        fs::symlink_metadata(dir.join(file)).is_ok()
            || entries(dir).any(|entry| entry.file_name().eq_ignore_ascii_case(file))
    };
    names.into_iter().find(|name| {
        !taken(folder, &format!("{name}.md")) && !taken(&templates, &format!("{name}.mds"))
    })
}

/// Write the template as a new file and store the yes. With no yes stored, the file goes
/// again.
fn add(
    folder: &Folder,
    name: &str,
    origin: &str,
    var: impl FnMut(&str) -> Option<OsString>,
) -> Result<(), MdsError> {
    let text = TEMPLATE.replace(ORIGIN, origin);
    let identity =
        DirIdentity::of(&folder.path).ok_or_else(|| failed("the folder is not there"))?;
    let below = PathBuf::from("_templates").join(format!("{name}.mds"));
    let target = WriteTarget::below(&folder.path, &folder.typed, &below).below_checked_anchor(
        &folder.path,
        0,
        identity,
    );
    match write::create_new(&target, &text, Durability::RenameOnly, Parents::Create) {
        Ok(()) => {}
        Err(NotCreated::Exists) => {
            return Err(failed(
                "a template of this name is there now. Nothing is added.",
            ))
        }
        Err(NotCreated::Failed(error)) => return Err(error),
    }
    let allowed = allow(folder, name, origin, var);
    if allowed.is_err() {
        let ours = write::remove_proven(&target, |file| {
            let mut found = String::new();
            file.take(text.len() as u64 + 1)
                .read_to_string(&mut found)?;
            Ok(found == text)
        });
        if !matches!(ours, Ok(Removal::Removed | Removal::Missing)) {
            ewriteln!(
                "{} stays.",
                safe_inline(folder.file(&format!("_templates/{name}.mds")))
            );
        }
    }
    allowed
}

/// Store the yes for the one request of the new template, which sends its address alone.
fn allow(
    folder: &Folder,
    name: &str,
    origin: &str,
    var: impl FnMut(&str) -> Option<OsString>,
) -> Result<(), MdsError> {
    let live = open_state(folder, var)?;
    let page = PageSpec {
        name: name.to_owned(),
        template: format!("_templates/{name}.mds"),
    };
    let records = list_pages(&folder.path, &[page], &PageGuard)
        .into_iter()
        .find_map(|page| page.sends.ok())
        .map(|sends| sends.records)
        .unwrap_or_default();
    let expected = AllowItem::parse(origin).map_err(failed)?.origin();
    let alone = matches!(records.as_slice(), [record]
        if record.origin == expected && record.secrets.is_empty() && record.sources.is_empty());
    if !alone {
        return Err(failed(
            "the example does not send its address alone. Nothing is added.",
        ));
    }
    let person = PersonAtTerminal::stated_by_the_caller();
    trust::give(&live, person, &records, &[]).map_err(failed)
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use mds_fetch::Fetcher;
    use mds_runtime::folder::{Running, Setup};
    use mds_runtime::publisher::Permits;
    use mds_runtime::state::Starter;
    use mds_runtime::trust::Grant;

    use super::*;

    /// A server on 127.0.0.1 that answers as the address of the example does.
    fn server() -> u16 {
        const BODY: &str = r#"{"result":{"releases":[{"name":"24","isLts":true,"isEol":false,
            "latest":{"name":"24.1.0"},"eolFrom":"2028-04-30"}]}}"#;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(16).flatten() {
                let mut stream = stream;
                let mut request = [0; 4096];
                let _ = stream.read(&mut request);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: \
                     {}\r\nConnection: close\r\n\r\n{BODY}",
                    BODY.len()
                );
            }
        });
        port
    }

    struct Place {
        temp: tempfile::TempDir,
        folder: Folder,
    }

    fn place() -> Place {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir_all(temp.path().join("notes")).unwrap();
        fs::create_dir_all(temp.path().join("home/Library/Application Support")).unwrap();
        let folder = Folder::open(Some(temp.path().join("notes"))).unwrap();
        Place { temp, folder }
    }

    fn var(temp: &Path) -> impl FnMut(&str) -> Option<OsString> + '_ {
        |_| Some(temp.join("home").into_os_string())
    }

    #[test]
    fn the_example_is_the_one_of_live_md() {
        let guide = include_str!("../../../mds-runtime/src/folder/live.md").replace("\r\n", "\n");
        let fence = format!("```mds\n{}```\n", TEMPLATE.replace("\r\n", "\n"));
        assert!(guide.contains(&fence), "{fence}");
        assert!(TEMPLATE.contains(ORIGIN));
    }

    #[test]
    fn a_yes_adds_a_page_that_gets_its_value_and_keeps_each_other_file() {
        let place = place();
        let notes = place.folder.path.clone();
        fs::write(notes.join("node.md"), "mine\n").unwrap();
        let origin = format!("http://127.0.0.1:{}", server());

        let added = offer(
            &place.folder,
            &origin,
            |_| Answer::Yes,
            var(place.temp.path()),
        );
        assert_eq!(added.unwrap(), Offered::Added);
        assert_eq!(fs::read_to_string(notes.join("node.md")).unwrap(), "mine\n");
        let written = fs::read_to_string(notes.join("_templates/node-versions.mds")).unwrap();
        assert_eq!(written, TEMPLATE.replace(ORIGIN, &origin));

        let live = open_state(&place.folder, var(place.temp.path())).unwrap();
        let origins: Vec<String> = Grant::stored(&live)
            .origins()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(origins, [origin]);

        let mut setup = Setup::new(
            Starter::Window,
            Arc::new(PageGuard),
            Permits::new(),
            Box::new(|policy| Fetcher::new(policy, &[])),
        );
        setup.watchers = None;
        let running = Running::start_folder(Arc::new(live), setup).unwrap();
        let page = notes.join("node-versions.md");
        let wanted = "- Node 24: newest version 24.1.0, security fixes until 2028-04-30";
        let end = Instant::now() + Duration::from_secs(30);
        while !fs::read_to_string(&page).is_ok_and(|text| text.contains(wanted)) {
            assert!(Instant::now() < end, "{:?}", fs::read_to_string(&page));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(running.stop().is_empty());
    }

    #[test]
    fn a_no_or_no_terminal_makes_nothing() {
        for (answer, offered) in [
            (Answer::No, Offered::No),
            (Answer::NotATerminal, Offered::NotATerminal),
        ] {
            let place = place();
            let found = offer(&place.folder, ORIGIN, |_| answer, var(place.temp.path()));
            assert_eq!(found.unwrap(), offered);
            assert_eq!(fs::read_dir(&place.folder.path).unwrap().count(), 0);
            // The state folder is in a folder of the home, which differs by system.
            let home = place.temp.path().join("home");
            assert_eq!(fs::read_dir(&home).unwrap().count(), 1);
            let state = home.join("Library/Application Support");
            assert_eq!(fs::read_dir(state).unwrap().count(), 0);
        }
    }

    #[test]
    fn a_yes_that_can_not_be_stored_takes_the_example_away_again() {
        let place = place();
        // No state folder can be made with a relative home.
        let added = offer(
            &place.folder,
            ORIGIN,
            |_| Answer::Yes,
            |_| Some("home".into()),
        );
        assert!(added.is_err());
        let templates = place.folder.path.join("_templates");
        assert!(!templates.join("node.mds").exists());
    }

    #[test]
    fn a_template_that_came_after_the_look_is_not_replaced() {
        let place = place();
        let template = place.folder.path.join("_templates/node.mds");
        let other = template.clone();
        let added = offer(
            &place.folder,
            ORIGIN,
            move |_| {
                fs::create_dir_all(other.parent().unwrap()).unwrap();
                fs::write(&other, "theirs\n").unwrap();
                Answer::Yes
            },
            var(place.temp.path()),
        );
        assert!(added.is_err());
        assert_eq!(fs::read_to_string(&template).unwrap(), "theirs\n");
    }

    #[test]
    fn the_name_is_the_first_that_nothing_has() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path();
        let name = || free_name(folder);
        assert_eq!(name().as_deref(), Some("node"));
        fs::write(folder.join("Node.md"), "mine\n").unwrap();
        assert_eq!(name().as_deref(), Some("node-versions"));
        fs::create_dir_all(folder.join("_templates")).unwrap();
        fs::write(folder.join("_templates/node-versions.mds"), "A\n").unwrap();
        assert_eq!(name().as_deref(), Some("node-versions-2"));
        #[cfg(unix)]
        std::os::unix::fs::symlink("nowhere", folder.join("node-versions-2.md")).unwrap();
        #[cfg(not(unix))]
        fs::write(folder.join("node-versions-2.md"), "mine\n").unwrap();
        assert_eq!(name().as_deref(), Some("node-versions-3"));
        for number in 3..=9 {
            fs::write(folder.join(format!("node-versions-{number}.md")), "mine\n").unwrap();
        }
        assert_eq!(name(), None);
    }
}
