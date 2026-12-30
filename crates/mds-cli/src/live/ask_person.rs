//! The question about the addresses of a live folder: what it shows, and who can say yes.
//! Each name in it goes through the escapes of a line, so a template draws no line of it.

use std::io::{BufRead as _, BufReader, IsTerminal as _, Read};
use std::net::IpAddr;

use mds::{AddressKind, AllowItem, EntrySends, Host, MdsError, Origin, SentSource};
use mds_runtime::folder::{NotListed, PageSends};
use mds_runtime::state::LiveFolder;
use mds_runtime::trust::{Check, Grant, Refused, SinceYes, TextPart, TrustError};

use super::Folder;
use crate::output::{eprint_error, ewrite, ewriteln, safe_inline};

/// The most bytes of one answer.
const MAX_ANSWER: u64 = 1024;

const HERE: &str = " (a program on this computer)";
const NEAR: &str = " (in your own network)";
const SPECIAL: &str = " (a special address, not on the internet)";

#[derive(Clone, Copy)]
pub(super) enum Question {
    /// The addresses of the templates of a folder.
    Folder,
    /// The example page and its address.
    Example,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Answer {
    Yes,
    No,
    NotATerminal,
}

/// Ask `question` on the error output and read one line of the input. Only a person at a
/// terminal can answer: with a pipe for one of the two, print the question and say so.
/// The text before the question is the work of the caller.
pub(super) fn ask(question: Question) -> Answer {
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        match question {
            Question::Folder => ewriteln!("Allow this for this folder?"),
            Question::Example => {
                ewriteln!("Add the page and allow this address for this folder?");
            }
        }
        ewriteln!("A person must run this command in a terminal. Nothing is stored.");
        return Answer::NotATerminal;
    }
    match question {
        Question::Folder => ewrite!("Allow this for this folder? [y/N] "),
        Question::Example => {
            ewrite!("Add the page and allow this address for this folder? [y/N] ");
        }
    }
    if typed_yes() {
        Answer::Yes
    } else {
        Answer::No
    }
}

/// Read one line of the input after a question, and say whether it is a yes.
pub(crate) fn typed_yes() -> bool {
    let line = one_line(std::io::stdin().lock());
    if !line.ends_with(b"\n") {
        ewriteln!();
    }
    is_yes(&line)
}

/// One line of `input`, at most [`MAX_ANSWER`] bytes of it. A read that fails gives what
/// came before.
fn one_line(input: impl Read) -> Vec<u8> {
    let mut line = Vec::new();
    let _ = BufReader::new(input.take(MAX_ANSWER)).read_until(b'\n', &mut line);
    line
}

/// Only a whole line with `y` or `yes` is a yes: the end of the input is none.
fn is_yes(line: &[u8]) -> bool {
    line.strip_suffix(b"\n").is_some_and(|line| {
        let word = line.trim_ascii();
        word.eq_ignore_ascii_case(b"y") || word.eq_ignore_ascii_case(b"yes")
    })
}

/// A record that the person sees, with the template of its page.
struct Asked {
    template: String,
    /// The label of the template, as records name a file.
    module: String,
    record: EntrySends,
    /// All that the request sends, in words.
    sent: String,
}

/// Why the records of a page are not asked.
enum LeftOut {
    Refused(Refused),
    /// Refused only because of a secret of the stored yes.
    OldSecret(Refused),
}

/// What a yes would add for the pages of a folder.
pub(super) struct Review {
    templates: usize,
    asked: Vec<Asked>,
    /// Each record of the pages that a yes covers, before or after this one.
    covered: Vec<EntrySends>,
    /// Each record that the pages have now, also of a page that is not asked: a stored
    /// yes that one of them uses stays.
    now: Vec<EntrySends>,
    left_out: Vec<(String, LeftOut)>,
    errors: Vec<(String, MdsError)>,
}

impl Review {
    /// What `grant` does not cover of the lists of the pages.
    pub(super) fn against(listed: Vec<PageSends>, grant: &Grant) -> Self {
        let mut review = Self {
            templates: listed.len(),
            asked: Vec::new(),
            covered: Vec::new(),
            now: Vec::new(),
            left_out: Vec::new(),
            errors: Vec::new(),
        };
        for page in listed {
            let sends = match page.sends {
                Ok(sends) => sends,
                Err(NotListed::Error(error)) => {
                    review.errors.push((page.template, error));
                    continue;
                }
                // The catch of the compile said it.
                Err(NotListed::Panicked) => continue,
            };
            review.now.extend_from_slice(&sends.records);
            let needed = match grant.check(&sends.records, 0) {
                Check::Allowed => {
                    review.covered.extend(sends.records);
                    continue;
                }
                Check::Refused(why) => {
                    review.left_out.push((page.template, LeftOut::Refused(why)));
                    continue;
                }
                Check::Needs(needed) => needed,
            };
            if let Some(why) = grant.old_secret(&sends.records) {
                review
                    .left_out
                    .push((page.template, LeftOut::OldSecret(why)));
            } else {
                let asked = needed.into_iter().map(|record| Asked {
                    template: page.template.clone(),
                    module: sends.module.clone(),
                    sent: sent(&record, &sends.records),
                    record,
                });
                review.asked.extend(asked);
                review.covered.extend(sends.records);
            }
        }
        review
    }

    /// After a yes: what a person has to do for each secret of the pages that is not set
    /// for its origin.
    pub(super) fn tell_missing_secrets(&self, folder: &LiveFolder) {
        let grant = Grant::stored(folder).with_secrets(folder);
        match grant.missing_secrets(&self.covered) {
            Some(needed) => {
                for one in needed {
                    ewriteln!("{}", safe_inline(one.why()));
                }
            }
            None => ewriteln!("The secrets of this computer can not be read now."),
        }
    }

    pub(super) fn asks(&self) -> bool {
        !self.asked.is_empty()
    }

    /// The records that the question shows, each once.
    pub(super) fn records(&self) -> Vec<EntrySends> {
        let mut records: Vec<EntrySends> = Vec::new();
        for asked in &self.asked {
            if !records.contains(&asked.record) {
                records.push(asked.record.clone());
            }
        }
        records
    }

    /// Each record that the pages have now.
    pub(super) fn now(&self) -> &[EntrySends] {
        &self.now
    }

    /// Show the errors of the templates that have no list.
    pub(super) fn tell_errors(&mut self) {
        for (template, error) in self.errors.drain(..) {
            ewriteln!("{}: has an error.", safe_inline(template));
            eprint_error(miette::Report::new(error));
        }
    }

    /// Say why the records of a page are not asked.
    pub(super) fn tell_left_out(&self, folder: &Folder) {
        for (template, why) in &self.left_out {
            match why {
                LeftOut::Refused(refused) => {
                    ewriteln!("{}: {}", safe_inline(template), safe_inline(refused));
                }
                LeftOut::OldSecret(refused) => {
                    ewriteln!("{}: {}", safe_inline(template), safe_inline(refused));
                    ewriteln!(
                        "Run {}, then {}.",
                        safe_inline(folder.command("allow", " --remove")),
                        safe_inline(folder.command("allow", ""))
                    );
                }
            }
        }
    }

    /// The text before the question: for each address, each request and all that it sends,
    /// and what a request changed since the yes of its entry. Each record is shown; no list
    /// is cut.
    pub(super) fn show(&self, folder: &Folder, stored: &Grant) {
        let mut origins: Vec<&Origin> = Vec::new();
        let mut reading: Vec<&str> = Vec::new();
        for asked in &self.asked {
            if !origins.contains(&&asked.record.origin) {
                origins.push(&asked.record.origin);
            }
            if !reading.contains(&asked.template.as_str()) {
                reading.push(&asked.template);
            }
        }
        let had_a_yes = !stored.origins().is_empty();
        let address = if origins.len() == 1 {
            "a network address"
        } else {
            "network addresses"
        };
        let count = reading.len();
        let what = match (self.templates, had_a_yes) {
            (1, false) => format!("1 template. It reads {address}:"),
            (1, true) => format!("1 template. It needs a new yes for {address}:"),
            (all, false) => format!(
                "{all} templates. {count} of them {} network addresses:",
                if count == 1 { "reads" } else { "read" }
            ),
            (all, true) => format!(
                "{all} templates. {count} of them {} a new yes for network addresses:",
                if count == 1 { "needs" } else { "need" }
            ),
        };
        ewriteln!("{} has {}", safe_inline(folder.name()), safe_inline(what));
        let seen = self.records();
        for origin in origins {
            ewriteln!("  {}{}", safe_inline(origin), safe_inline(place(origin)));
            let mut shown: Vec<(&str, &EntrySends)> = Vec::new();
            for asked in &self.asked {
                let line = (asked.template.as_str(), &asked.record);
                if asked.record.origin != *origin || shown.contains(&line) {
                    continue;
                }
                shown.push(line);
                let from = if asked.record.module == asked.module {
                    String::new()
                } else {
                    format!(" from `{}`", asked.record.module)
                };
                ewriteln!(
                    "    {}, entry `{}`{}: the request sends {}.",
                    safe_inline(&asked.template),
                    safe_inline(&asked.record.entry),
                    safe_inline(from),
                    safe_inline(&asked.sent)
                );
                if let Some(since) = stored.since_yes(&asked.record, &self.now) {
                    ewriteln!("      {}", safe_inline(changed(&since, origin)));
                }
                for line in goes_on(stored, &asked.record, &seen, &self.now) {
                    ewriteln!("      {}", safe_inline(line));
                }
            }
        }
        let before = if had_a_yes {
            ", besides what you allowed before"
        } else {
            ""
        };
        ewriteln!(
            "No other text of this folder leaves{}.",
            safe_inline(before)
        );
    }
}

/// A line for each request that was allowed before, stays allowed with a yes to `seen`
/// and takes a value from the entry of `asked`, also through other entries: its address
/// can get a value of the new answer. A request of a page that gives no list now counts.
/// `now` is each record that the pages have now.
fn goes_on(
    stored: &Grant,
    asked: &EntrySends,
    seen: &[EntrySends],
    now: &[EntrySends],
) -> Vec<String> {
    let mut lines = Vec::new();
    for record in stored.kept_takers(asked, seen, now) {
        let from = if record.module == asked.module {
            String::new()
        } else {
            format!(" from `{}`", record.module)
        };
        let line = format!(
            "A value that comes from its answer can also go to {} (entry `{}`{from}), which \
             you allowed before.",
            record.origin, record.entry
        );
        // One entry can have several stored requests.
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    lines
}

/// The yes of a run with a list of addresses, and a line for each page that the list does
/// not cover.
pub(super) fn grant_of_run(items: &[AllowItem], listed: &[PageSends]) -> Result<Grant, TrustError> {
    let records: Vec<EntrySends> = listed
        .iter()
        .filter_map(|page| page.sends.as_ref().ok())
        .flat_map(|sends| sends.records.iter().cloned())
        .collect();
    let grant = Grant::for_run(items, &records)?;
    tell_secrets_of_run(&grant.sendable(0));
    for page in listed {
        let Ok(sends) = &page.sends else {
            continue;
        };
        match grant.check(&sends.records, 0) {
            Check::Allowed => {}
            Check::Refused(refused) => {
                ewriteln!("{}: {}", safe_inline(&page.template), safe_inline(refused));
            }
            Check::Needs(needed) => {
                let mut missing: Vec<&Origin> = Vec::new();
                for record in &needed {
                    let listed = items.iter().any(|item| item.origin() == record.origin);
                    if !listed && !missing.contains(&&record.origin) {
                        missing.push(&record.origin);
                        ewriteln!(
                            "{}: needs {}, which is not in --allow-net.",
                            safe_inline(&page.template),
                            safe_inline(&record.origin)
                        );
                    }
                }
            }
        }
    }
    Ok(grant)
}

/// Say which secrets a run with the records `records` can send, and where, and each
/// other origin that can get a value which one of them opened. No person is asked in such
/// a run, so it says this at its start, also with `--quiet`.
fn tell_secrets_of_run(records: &[EntrySends]) {
    let mut sent: Vec<(&str, &Origin)> = Vec::new();
    for record in records {
        for name in &record.secrets {
            if !sent.contains(&(name.as_str(), &record.origin)) {
                sent.push((name, &record.origin));
            }
        }
    }
    for (name, origin) in &sent {
        ewriteln!(
            "This run can send your secret `{}` to {}.",
            safe_inline(name),
            safe_inline(origin)
        );
    }
    let mut passed: Vec<(&str, &Origin)> = Vec::new();
    for record in records {
        for opening in &record.opened_by {
            let to = (opening.secret.as_str(), &record.origin);
            if !sent.contains(&to) && !passed.contains(&to) {
                passed.push(to);
            }
        }
    }
    for (name, origin) in passed {
        ewriteln!(
            "This run can send a value that your secret `{}` opens to {}.",
            safe_inline(name),
            safe_inline(origin)
        );
    }
}

/// What a request changed since the yes of its entry; `now` is its origin. A record holds
/// only hashes of the fixed text of its template, and a print of that text could show a
/// key, so the line names the parts.
fn changed(since: &SinceYes, now: &Origin) -> String {
    match since {
        SinceYes::Origin(was) => format!("was: {was}, now: {now}"),
        SinceYes::Opened => "since your yes: a secret opens a value of it now".to_owned(),
        SinceYes::Text(parts) => {
            let names: Vec<&str> = parts
                .iter()
                .map(|part| match part {
                    TextPart::Address => "the address",
                    TextPart::Query => "the query",
                    TextPart::Headers => "the headers",
                    TextPart::Body => "the body",
                    TextPart::ValueSources => "which source a value comes from",
                })
                .collect();
            format!("changed since your yes: {}", names.join(", "))
        }
        SinceYes::SourcesNotNamed => {
            "not in your yes: which source each value comes from".to_owned()
        }
    }
}

/// All that the request of a record sends, with the records `page` of its page. No record
/// holds the fixed text of the template, and a template can hold any text in an address,
/// so the line says that it leaves.
fn sent(record: &EntrySends, page: &[EntrySends]) -> String {
    let fixed = "the address and the headers in the template";
    let secrets = record
        .secrets
        .iter()
        .map(|name| format!("your secret `{name}` for {}", record.origin));
    let values = record.sources.iter().map(|one| {
        let names = opened_by(one, page);
        if names.is_empty() {
            return source(one);
        }
        let secrets = if names.len() == 1 {
            "secret"
        } else {
            "secrets"
        };
        format!(
            "{}, which your {secrets} `{}` opens",
            source(one),
            names.join("` and `")
        )
    });
    let all: Vec<String> = secrets.chain(values).collect();
    if all.is_empty() {
        return format!("only {fixed}");
    }
    format!("{fixed}, with {}", all.join(", "))
}

/// The secrets that open the entry that `value` comes from: those that it sends and those
/// that open a value of it, each once.
fn opened_by<'a>(value: &SentSource, page: &'a [EntrySends]) -> Vec<&'a str> {
    let SentSource::UrlEntry { module, entry, .. } = value else {
        return Vec::new();
    };
    let mut names: Vec<&str> = page
        .iter()
        .filter(|record| record.module == *module && record.entry == *entry)
        .flat_map(|record| {
            let passed_on = record.opened_by.iter().map(|opening| &opening.secret);
            record.secrets.iter().chain(passed_on)
        })
        .map(String::as_str)
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

fn source(source: &SentSource) -> String {
    match source {
        SentSource::DataFile { path } => format!("the data file `{path}`"),
        SentSource::Pages { module, pages } => {
            format!("data of the pages `{pages}` (from `{module}`)")
        }
        SentSource::UrlEntry {
            module,
            entry,
            origin,
        } => format!("a value from the entry `{entry}` of `{module}` ({origin})"),
        SentSource::Question { name, free } => {
            let typed = if *free {
                " (a reader can type any text)"
            } else {
                ""
            };
            format!("the answer to the question `{name}`{typed}")
        }
        SentSource::RuntimeValue { name } => format!("the value `{name}` of this run"),
        SentSource::Frontmatter { module, name } => {
            format!("the value `{name}` in the header of `{module}`")
        }
        // A kind of a newer version of mds-core. A yes does not store it.
        _ => "a value of a kind that this version can not name".to_owned(),
    }
}

/// Where an address is, when it is not on the internet. A name can point anywhere; the
/// request checks the address that it gets.
fn place(origin: &Origin) -> &'static str {
    let kind = match origin.host() {
        Host::Name(name) if name == "localhost" || name.ends_with(".localhost") => {
            Some(AddressKind::ThisComputer)
        }
        Host::V4(address) => mds::address_kind(IpAddr::V4(*address)),
        Host::V6(address) => mds::address_kind(IpAddr::V6(*address)),
        _ => None,
    };
    match kind {
        None => "",
        Some(AddressKind::ThisComputer) => HERE,
        Some(AddressKind::OwnNetwork) => NEAR,
        // A kind of a newer version of mds-core is not on the internet either.
        Some(_) => SPECIAL,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_whole_line_of_y_or_yes_is_a_yes() {
        for line in ["y\n", "Y\n", "yes\n", "yEs\r\n", "  y  \n"] {
            assert!(is_yes(line.as_bytes()), "{line:?}");
        }
        for line in ["", "y", "yes", "\n", "n\n", "yess\n", "y y\n", "ye\n"] {
            assert!(!is_yes(line.as_bytes()), "{line:?}");
        }
    }

    /// A terminal has its own limit of a line, so the limit is tested without one.
    #[test]
    fn a_line_over_the_limit_is_no_yes() {
        let typed = |spaces: usize| format!("{}y\nrest", " ".repeat(spaces));
        assert!(is_yes(&one_line(typed(1022).as_bytes())));
        for spaces in [1023, 1024, 5000] {
            let line = one_line(typed(spaces).as_bytes());
            assert!(line.len() <= 1024, "{}", line.len());
            assert!(!is_yes(&line), "{spaces}");
        }
    }

    #[test]
    fn each_kind_of_source_has_its_words() {
        let origin = AllowItem::parse("a.test").unwrap().origin();
        let record = EntrySends::new("_templates/t.mds", "e", origin.clone(), mds::Method::Get);
        assert_eq!(
            sent(&record, &[]),
            "only the address and the headers in the template"
        );
        let sources = vec![
            SentSource::DataFile {
                path: "d.json".to_owned(),
            },
            SentSource::Pages {
                module: "m.mds".to_owned(),
                pages: "p/*.md".to_owned(),
            },
            SentSource::UrlEntry {
                module: "m.mds".to_owned(),
                entry: "o".to_owned(),
                origin,
            },
            SentSource::Question {
                name: "q".to_owned(),
                free: true,
            },
            SentSource::Question {
                name: "c".to_owned(),
                free: false,
            },
            SentSource::RuntimeValue {
                name: "r".to_owned(),
            },
            SentSource::Frontmatter {
                module: "m.mds".to_owned(),
                name: "v".to_owned(),
            },
        ];
        assert_eq!(
            sent(&record.with_sources(sources), &[]),
            "the address and the headers in the template, with the data file `d.json`, data \
             of the pages `p/*.md` (from `m.mds`), a value from \
             the entry `o` of `m.mds` (https://a.test), the answer to the question `q` (a \
             reader can type any text), the answer to the question `c`, the value `r` of this \
             run, the value `v` in the header of `m.mds`"
        );
    }

    /// No page can ask for a yes of a body yet, so the words of each part are tested
    /// here.
    #[test]
    fn a_change_since_the_yes_names_each_part() {
        let origin = |host: &str| AllowItem::parse(host).unwrap().origin();
        let parts = SinceYes::Text(vec![
            TextPart::Address,
            TextPart::Query,
            TextPart::Headers,
            TextPart::Body,
            TextPart::ValueSources,
        ]);
        assert_eq!(
            changed(&parts, &origin("new.test")),
            "changed since your yes: the address, the query, the headers, the body, which \
             source a value comes from"
        );
        assert_eq!(
            changed(&SinceYes::SourcesNotNamed, &origin("new.test")),
            "not in your yes: which source each value comes from"
        );
        assert_eq!(
            changed(&SinceYes::Origin(origin("old.test")), &origin("new.test")),
            "was: https://old.test, now: https://new.test"
        );
    }

    #[test]
    fn an_address_that_is_not_on_the_internet_says_where_it_is() {
        let at = |text: &str| place(&AllowItem::parse(text).unwrap().origin());
        for text in [
            "http://127.0.0.1:1",
            "https://127.9.9.9",
            "https://0.0.0.0",
            "https://localhost",
            "https://a.localhost",
            "https://[::1]",
            "https://[::ffff:127.0.0.1]",
        ] {
            assert_eq!(at(text), " (a program on this computer)", "{text}");
        }
        for text in [
            "https://10.0.0.1",
            "https://172.16.0.1",
            "https://192.168.1.1",
            "https://169.254.1.1",
            "https://100.64.0.1",
            "https://[fd00::1]",
            "https://[fe80::1]",
            "https://[fec0::1]",
            "https://[::ffff:10.0.0.1]",
        ] {
            assert_eq!(at(text), " (in your own network)", "{text}");
        }
        for text in [
            "https://192.0.0.1",
            "https://198.18.0.5",
            "https://224.0.0.1",
            "https://240.0.0.1",
            "https://255.255.255.255",
            "https://[::2]",
            "https://[::ffff:0:808:808]",
            "https://[64:ff9b::a00:1]",
            "https://[64:ff9b:1::1]",
            "https://[2001::1]",
            "https://[2002::1]",
            "https://[ff02::1]",
            "https://[::ffff:8.8.8.8]",
        ] {
            let special = " (a special address, not on the internet)";
            assert_eq!(at(text), special, "{text}");
        }
        for text in ["https://a.test", "https://8.8.8.8", "https://100.128.0.1"] {
            assert_eq!(at(text), "", "{text}");
        }
    }
}
