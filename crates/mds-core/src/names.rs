//! Where a module gets each imported or exported name, and which of them a later one replaces.
//!
//! An import or definition can take a name that an earlier one gave. The last one wins, so
//! the module can use other text than its author expects. This record names both places.

use std::collections::HashMap;

use crate::error::LineColumns;
use crate::lint::sanitize_control_chars_wire;
use crate::resolver::SOURCE_LABEL;

/// Most replaced names that one module reports.
const MAX_REPLACED: usize = 100;

/// The directive or frontmatter entry that gives a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    Merge,
    Selective,
    Define,
    ReExport,
    Wildcard,
}

#[derive(Debug, Clone)]
struct Place {
    origin: Origin,
    /// The path as written. Empty for a definition.
    path: String,
    offset: usize,
    in_base: bool,
}

#[derive(Debug, Clone)]
struct Replaced {
    name: String,
    old: usize,
    new: usize,
    /// Report it only if the module reads the prompt.
    if_prompt_read: bool,
}

/// The display name and the text of a source file.
pub(crate) type SourceText<'a> = (&'a str, &'a str);

/// A name that a later import, export or definition replaces.
pub(crate) struct NameConflict {
    pub(crate) message: String,
    pub(crate) help: &'static str,
    /// The byte offset of the later one, in the module itself.
    pub(crate) offset: usize,
    /// The later one is in the module itself, not in its `@extends` base, and
    /// `duplicate-export` does not report the pair.
    pub(crate) lint: bool,
}

/// The names that the imports, exports and definitions of a module give.
#[derive(Debug, Clone, Default)]
pub(crate) struct Names {
    places: Vec<Place>,
    imported: HashMap<String, usize>,
    exported: HashMap<String, usize>,
    replaced: Vec<Replaced>,
    /// The next places are in the `@extends` base.
    pub(crate) in_base: bool,
}

impl Names {
    /// Start a directive or a frontmatter entry. The next names come from it.
    #[inline(never)]
    pub(crate) fn enter(&mut self, origin: Origin, path: &str, offset: usize) {
        self.places.push(Place {
            origin,
            path: path.to_owned(),
            offset,
            in_base: self.in_base,
        });
    }

    /// Record that the current place gives `name` to the module. `replaces` tells that the
    /// module had another function, or another prompt, with this name.
    pub(crate) fn import(&mut self, name: &str, replaces: bool) {
        self.record(name, replaces, false);
    }

    /// Record that the current place gives `name` to the importers of the module.
    pub(crate) fn export(&mut self, name: &str, replaces: bool) {
        self.record(name, replaces, true);
    }

    #[inline(never)]
    fn record(&mut self, name: &str, replaces: bool, export: bool) {
        let new = self.places.len().saturating_sub(1);
        let names = if export {
            &mut self.exported
        } else {
            &mut self.imported
        };
        let Some(old) = names.insert(name.to_owned(), new).filter(|_| replaces) else {
            return;
        };
        let origin = |place: usize| self.places.get(place).map(|place| place.origin);
        // A merge import gives the prompt of a file also to a module that wants only its
        // functions. The loss of such a prompt matters only to a module that reads it.
        let incidental = !export && name == "prompt" && origin(old) == Some(Origin::Merge);
        if incidental && origin(new) != Some(Origin::Merge) {
            return;
        }
        if self.replaced.len() <= MAX_REPLACED {
            self.replaced.push(Replaced {
                name: name.to_owned(),
                old,
                new,
                if_prompt_read: incidental,
            });
        }
    }

    pub(crate) fn asks_for_prompt_use(&self) -> bool {
        self.replaced.iter().any(|replaced| replaced.if_prompt_read)
    }

    /// Describe each replaced name. `own` is the module, `base` its `@extends` base.
    #[inline(never)]
    pub(crate) fn conflicts(
        &self,
        own: SourceText<'_>,
        base: SourceText<'_>,
        prompt_read: bool,
    ) -> Vec<NameConflict> {
        self.replaced
            .iter()
            .filter(|replaced| prompt_read || !replaced.if_prompt_read)
            .filter_map(|replaced| {
                let old = self.places.get(replaced.old)?;
                let new = self.places.get(replaced.new)?;
                let show = |place: &Place| {
                    let (file, source) = if place.in_base { base } else { own };
                    place.show(&replaced.name, file, source)
                };
                let mut message = format!("{} replaces {}", show(new), show(old));
                // §4.6 and the row of `mds::name_collision` in the spec.
                if matches!(new.origin, Origin::Merge | Origin::Define) {
                    message.push_str(". The spec calls this an error");
                }
                let exports = matches!(new.origin, Origin::ReExport);
                Some(NameConflict {
                    message: sanitize_control_chars_wire(&message).into_owned(),
                    help: if exports {
                        "Export only one of them."
                    } else {
                        "To keep both, import one file with `as`."
                    },
                    offset: new.offset,
                    lint: !new.in_base && !(exports && old.origin == Origin::ReExport),
                })
            })
            .collect()
    }
}

impl Place {
    #[inline(never)]
    fn show(&self, name: &str, file: &str, source: &str) -> String {
        let line = LineColumns::new(source)
            .at(self.offset)
            .map_or(1, |(line, _)| line);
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

/// Add one warning for each conflict. A base resolves more than once, so skip a text that is
/// already there.
#[inline(never)]
pub(crate) fn warn(conflicts: &[NameConflict], file: &str, warnings: &mut Vec<String>) {
    let mut push = |text: String| {
        if !warnings.contains(&text) {
            warnings.push(text);
        }
    };
    for conflict in conflicts.iter().take(MAX_REPLACED) {
        push(format!("{}. {}", conflict.message, conflict.help));
    }
    if conflicts.len() > MAX_REPLACED {
        push(format!(
            "{}: more than {MAX_REPLACED} names replace an earlier name",
            sanitize_control_chars_wire(file)
        ));
    }
}
