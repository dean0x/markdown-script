//! Where a module gets each imported or exported name, and which of them a later one replaces.
//!
//! An import or definition can take a name that an earlier one gave. The last one wins, so
//! the module can use other text than its author expects. This record names both places.

use crate::error::{LineColumns, SerializedSpan};
use crate::lint::rules::import_name_conflict::RULE;
use crate::lint::{sanitize_control_chars_wire, LintDiagnostic, Severity};
use crate::resolver::{line_len_at, SOURCE_LABEL};

/// Most replaced names that one module reports.
const MAX_REPLACED: usize = 100;

/// Most given names that the searches of one module read. It bounds the time for a module
/// that replaces thousands of names.
const MAX_SEARCHED: usize = 10_000_000;

/// The directive or frontmatter entry that gives a name.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    Merge,
    Selective,
    Define,
    ReExport,
    Wildcard,
}

struct Place {
    origin: Origin,
    /// The path as written. Empty for a definition.
    path: String,
    offset: usize,
    line: usize,
}

struct Given {
    name: String,
    /// The index of its place.
    place: usize,
    export: bool,
}

struct Replaced {
    /// The indexes of the two given names.
    old: usize,
    new: usize,
    /// Report it only if the module reads the prompt.
    if_prompt_read: bool,
}

/// The names that the imports, exports and definitions of a module give.
pub(crate) struct Names<'a> {
    lines: LineColumns<'a>,
    places: Vec<Place>,
    given: Vec<Given>,
    /// The number of given names that the searches read.
    searched: usize,
    replaced: Vec<Replaced>,
}

impl<'a> Names<'a> {
    #[inline(never)]
    pub(crate) fn new(source: &'a str) -> Self {
        Names {
            lines: LineColumns::new(source),
            places: Vec::new(),
            given: Vec::new(),
            searched: 0,
            replaced: Vec::new(),
        }
    }

    /// Start a directive or a frontmatter entry. The next names come from it.
    pub(crate) fn enter(&mut self, origin: Origin, path: &str, offset: usize) {
        self.places.push(Place {
            origin,
            path: path.to_owned(),
            offset,
            line: self.lines.at(offset).map_or(1, |(line, _)| line),
        });
    }

    /// Record that the current place gives `name` to the module, or to its importers if
    /// `export` is set. `replaces` tells that the module had another function, or another
    /// prompt, with this name.
    pub(crate) fn give(&mut self, name: &str, export: bool, replaces: bool) {
        let place = self.places.len().saturating_sub(1);
        let is_merge = |place: usize| {
            self.places
                .get(place)
                .is_some_and(|place| place.origin == Origin::Merge)
        };
        // A name of an `@extends` base is not in the list, so a search can find nothing.
        if replaces && self.replaced.len() <= MAX_REPLACED && self.searched <= MAX_SEARCHED {
            self.searched += self.given.len();
            let old = self
                .given
                .iter()
                .rposition(|given| given.export == export && given.name == name);
            if let Some(old) = old {
                // A merge import gives the prompt of a file also to a module that wants only
                // its functions. The loss of such a prompt matters only to a module that
                // reads it.
                let incidental = !export && name == "prompt" && is_merge(self.given[old].place);
                if !incidental || is_merge(place) {
                    self.replaced.push(Replaced {
                        old,
                        new: self.given.len(),
                        if_prompt_read: incidental,
                    });
                }
            }
        }
        self.given.push(Given {
            name: name.to_owned(),
            place,
            export,
        });
    }

    /// Add one warning for each replaced name of the module `file` with the text `source`,
    /// and the same finding to `lint`.
    pub(crate) fn report(
        &self,
        file: &str,
        source: &str,
        prompt_read: bool,
        warnings: &mut Vec<String>,
        mut lint: Option<&mut Vec<LintDiagnostic>>,
    ) {
        let start = warnings.len();
        for replaced in &self.replaced {
            if replaced.if_prompt_read && !prompt_read {
                continue;
            }
            let given = &self.given[replaced.new];
            let new = &self.places[given.place];
            let old = &self.places[self.given[replaced.old].place];
            let full = warnings.len() - start == MAX_REPLACED;
            let message = if full {
                format!("{file}: more than {MAX_REPLACED} names replace an earlier name")
            } else {
                // §4.6 and the row of `mds::name_collision` in the spec.
                let spec = match new.origin {
                    Origin::Merge | Origin::Define => " The spec calls this an error.",
                    _ => "",
                };
                let (new, old) = (new.show(&given.name, file), old.show(&given.name, file));
                format!("{new} replaces {old}.{spec}")
            };
            let message = sanitize_control_chars_wire(&message).into_owned();
            if full {
                warnings.push(message);
                return;
            }
            let help = if new.origin == Origin::ReExport {
                "Export only one of them."
            } else {
                "To keep both, import one file with `as`."
            };
            let warning = format!("{message} {help}");
            // A base can resolve more than once, and each time it gives the same texts.
            if warnings.len() == start && warnings.contains(&warning) {
                return;
            }
            warnings.push(warning);
            // `duplicate-export` reports two re-exports.
            if new.origin == Origin::ReExport && old.origin == Origin::ReExport {
                continue;
            }
            if let Some(lint) = &mut lint {
                let mut finding = LintDiagnostic::new(RULE, Severity::Warn, message);
                finding.help = Some(help.to_owned());
                finding.span = Some(SerializedSpan::new(
                    new.offset,
                    line_len_at(source, new.offset),
                ));
                lint.push(finding);
            }
        }
    }
}

impl Place {
    #[inline(never)]
    fn show(&self, name: &str, file: &str) -> String {
        let line = self.line;
        let place = if file == SOURCE_LABEL {
            format!("line {line}")
        } else {
            format!("{file}:{line}")
        };
        match self.origin {
            Origin::Define => format!("the local @define '{name}' ({place})"),
            _ => format!("'{name}' from \"{}\" ({place})", self.path),
        }
    }
}
