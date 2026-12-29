//! What the request of each URL entry sends, as names and origins. It never holds a value.
//!
//! The list comes from the resolved declarations, before any read or send: each
//! reference of a request is followed to the source of its value, also through other
//! entries.

use super::decl::{HeaderSource, RequestTemplate, Source};
use super::graph::{Graph, Node};
use super::request::Method;
use super::resolve::{self, Chain};
use super::step::literal_origin;
use super::url::Origin;
use super::DataLabel;
use crate::ask::Questions;
use crate::evaluator::budget::{MemBudget, Part};
use crate::scope::VarLayer;
use crate::{FileSystem, MdsError};

/// A source of a value that a request sends. A file is named by its project-relative
/// label.
///
/// This enum is `#[non_exhaustive]`: new sources may be added in minor releases.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SentSource {
    /// A local data file.
    DataFile { path: String },
    /// A page collection: the file that declares it and its `pages` pattern.
    Pages { module: String, pages: String },
    /// The response of another URL entry. The sources of that entry are listed too.
    UrlEntry {
        module: String,
        entry: String,
        origin: Origin,
    },
    /// The answer to a question of `ask:`. `free` says that the answer is free text: the
    /// question has no choice list and no `from:`. A record of a question with choices
    /// does not cover free text.
    Question { name: String, free: bool },
    /// A runtime value of the host.
    RuntimeValue { name: String },
    /// A frontmatter value and a file that declares it.
    Frontmatter { module: String, name: String },
}

/// What the request of one URL entry sends: the file that declares the entry, the entry,
/// the origin, the method, the secret names and each source of a value in its URL,
/// headers and body.
///
/// This type is `#[non_exhaustive]`: obtain values from [`EntrySends::new`] and the list
/// functions, such as [`list_sends_native_fs`](crate::list_sends_native_fs).
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntrySends {
    /// The project-relative label of the declaring file.
    pub module: String,
    pub entry: String,
    pub origin: Origin,
    pub method: Method,
    /// The names of the secrets of the secret headers.
    pub secrets: Vec<String>,
    pub sources: Vec<SentSource>,
}

impl EntrySends {
    /// An entry that sends no secret and no value of a source.
    #[must_use]
    pub fn new(
        module: impl Into<String>,
        entry: impl Into<String>,
        origin: Origin,
        method: Method,
    ) -> Self {
        Self {
            module: module.into(),
            entry: entry.into(),
            origin,
            method,
            secrets: Vec::new(),
            sources: Vec::new(),
        }
    }

    /// The same entry with these secret names.
    #[must_use]
    pub fn with_secrets(self, secrets: Vec<String>) -> Self {
        Self { secrets, ..self }
    }

    /// The same entry with these sources.
    #[must_use]
    pub fn with_sources(self, sources: Vec<SentSource>) -> Self {
        Self { sources, ..self }
    }

    /// This record names the file, the entry, the origin and the method of `other`, and
    /// each secret and source that `other` sends.
    #[must_use]
    pub fn covers(&self, other: &Self) -> bool {
        self.same_request(other)
            && other.secrets.iter().all(|name| self.secrets.contains(name))
            && other
                .sources
                .iter()
                .all(|source| self.sources.contains(source))
    }

    /// The two name the same file, entry, origin and method.
    fn same_request(&self, other: &Self) -> bool {
        self.module == other.module
            && self.entry == other.entry
            && self.origin == other.origin
            && self.method == other.method
    }
}

/// Add `sends` to `list`. One file can be resolved more than once in a compile (as a
/// base and through its child), so the same request joins its names.
pub(crate) fn add(list: &mut Vec<EntrySends>, sends: EntrySends) {
    let Some(known) = list.iter_mut().find(|known| known.same_request(&sends)) else {
        list.push(sends);
        return;
    };
    for name in sends.secrets {
        if !known.secrets.contains(&name) {
            known.secrets.push(name);
        }
    }
    for source in sends.sources {
        if !known.sources.contains(&source) {
            known.sources.push(source);
        }
    }
}

/// The scope in which the references of the entries of one graph get their values.
pub(crate) struct Scope<'a, 'g> {
    pub(crate) graph: &'a Graph<'g>,
    pub(crate) runtime: &'a VarLayer,
    /// The declarations of the files of the scope, for the files of frontmatter values.
    pub(crate) chain: &'a Chain,
    pub(crate) questions: Option<Questions<'a>>,
    pub(crate) fs: &'a dyn FileSystem,
}

/// What the URL entry of `node` sends. `None` when the source of a value is not known.
/// The bytes of the record are charged as temporaries.
pub(crate) fn entry_sends<'g>(
    node: Node<'g>,
    template: &'g RequestTemplate,
    scope: &Scope<'_, 'g>,
    mem: &mut MemBudget,
) -> Result<Option<EntrySends>, MdsError> {
    let origin = literal_origin(&template.url, mem)?;
    let mut sends = EntrySends::new(node.module, &node.entry.name, origin, template.method);
    charge(
        mem,
        size_of::<EntrySends>() + node.module.len() + node.entry.name.len(),
    )?;
    for header in &template.headers {
        if let HeaderSource::Secret { name, .. } = &header.value {
            charge(mem, size_of::<String>() + name.len())?;
            sends.secrets.push(name.clone());
        }
    }
    // The entry and each entry that it takes a value from, each one once. The graph
    // holds at most `MAX_DATA_ENTRIES_PER_COMPILE` entries, which bounds the list.
    let mut entries = vec![(node, template)];
    let mut next = 0;
    while let Some(&(node, template)) = entries.get(next) {
        next += 1;
        for path in &template.refs {
            let mut segments = path.split('.');
            let mut root = segments.next().unwrap_or_default();
            if root == crate::ask::NAME {
                let name = segments.next().unwrap_or_default();
                let Some((questions, from)) = scope
                    .questions
                    .filter(|questions| questions.entry == node.position.0)
                    .and_then(|questions| Some((questions, questions.source(name)?)))
                else {
                    return Ok(None);
                };
                let question = SentSource::Question {
                    name: name.into(),
                    free: questions.is_free(name),
                };
                push(&mut sends.sources, question, name.len(), mem)?;
                let Some(from) = from else { continue };
                root = from;
            }
            if scope.runtime.value(root).is_some() {
                let runtime = SentSource::RuntimeValue { name: root.into() };
                push(&mut sends.sources, runtime, root.len(), mem)?;
                continue;
            }
            let Some(other) = scope.graph.nodes().find(|other| other.entry.name == root) else {
                let mut known = false;
                for module in resolve::frontmatter_modules(scope.chain, root) {
                    known = true;
                    let bytes = module.len() + root.len();
                    let value = SentSource::Frontmatter {
                        module: module.into(),
                        name: root.into(),
                    };
                    push(&mut sends.sources, value, bytes, mem)?;
                }
                if !known {
                    return Ok(None);
                }
                continue;
            };
            match &other.entry.source {
                Source::File(written) => {
                    let label = DataLabel {
                        module: other.module,
                        entry: &other.entry.name,
                        input: super::DataInput::Declaration,
                    };
                    let (key, _) = resolve::canonical_file(scope.fs, other.dir, written, label)?;
                    let path = crate::source_path::display_path_for(scope.fs, &key);
                    let bytes = path.len();
                    push(
                        &mut sends.sources,
                        SentSource::DataFile { path },
                        bytes,
                        mem,
                    )?;
                }
                Source::Collection { pages, .. } => {
                    let bytes = other.module.len() + pages.len();
                    let value = SentSource::Pages {
                        module: other.module.into(),
                        pages: pages.clone(),
                    };
                    push(&mut sends.sources, value, bytes, mem)?;
                }
                Source::Url(url) => {
                    let value = SentSource::UrlEntry {
                        module: other.module.into(),
                        entry: other.entry.name.clone(),
                        origin: literal_origin(&url.url, mem)?,
                    };
                    let bytes = other.module.len() + other.entry.name.len() + url.url.len();
                    push(&mut sends.sources, value, bytes, mem)?;
                    if !entries
                        .iter()
                        .any(|(known, _)| known.entry.name == other.entry.name)
                    {
                        charge(mem, size_of::<(Node<'_>, &RequestTemplate)>())?;
                        entries.push((other, url));
                    }
                }
            }
        }
    }
    Ok(Some(sends))
}

fn push(
    sources: &mut Vec<SentSource>,
    source: SentSource,
    text_bytes: usize,
    mem: &mut MemBudget,
) -> Result<(), MdsError> {
    if !sources.contains(&source) {
        charge(mem, 2 * size_of::<SentSource>() + text_bytes)?;
        sources.push(source);
    }
    Ok(())
}

fn charge(mem: &mut MemBudget, bytes: usize) -> Result<(), MdsError> {
    mem.charge(Part::Temp, Some(bytes))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{decl, graph};
    use crate::VirtualFs;

    /// A name that the graph accepts as a frontmatter value, but that no file of the
    /// chain declares, has no known source: there is no record to permit. Control: a
    /// runtime value of that name is a known source.
    #[test]
    fn a_value_with_no_known_source_gives_no_record() {
        let mapping: serde_yaml_ng::Mapping =
            serde_yaml_ng::from_str("data:\n  u: https://a.example/{{region}}\n").unwrap();
        let mut mem = MemBudget::default();
        let entries =
            decl::parse_declarations(mapping.get("data").unwrap(), "main.mds", &mut mem).unwrap();
        let nodes = [Node {
            entry: &entries[0],
            position: ("main.mds", 0),
            module: "main.mds",
            dir: "",
        }];
        let graph = graph::analyze(&nodes, |name| name == "region", |_| false, None).unwrap();
        let Source::Url(template) = &nodes[0].entry.source else {
            panic!("a URL entry");
        };
        let fs = VirtualFs::new(Default::default());
        let chain = None;
        let sends = |runtime: &VarLayer, mem: &mut MemBudget| {
            let scope = Scope {
                graph: &graph,
                runtime,
                chain: &chain,
                questions: None,
                fs: &fs,
            };
            entry_sends(nodes[0], template, &scope, mem).unwrap()
        };
        assert_eq!(sends(&VarLayer::new(), &mut mem), None);
        let mut runtime = VarLayer::new();
        runtime.insert("region".into(), crate::Value::Null.into());
        let known = sends(&runtime, &mut mem).unwrap();
        assert_eq!(
            known.sources,
            [SentSource::RuntimeValue {
                name: "region".into()
            }]
        );
    }
}
