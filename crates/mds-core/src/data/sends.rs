//! What the request of each URL entry sends, as names, origins and hashes of its fixed
//! text. It never holds a value or a text of a request.
//!
//! The list comes from the resolved declarations, before any read or send: each
//! reference of a request is followed to the source of its value, also through other
//! entries.

use std::collections::btree_map::Entry;
use std::collections::BTreeMap;

use super::decl::{BodyNode, BodyTemplate, HeaderSource, RequestTemplate, Source};
use super::digest::Sha256;
use super::graph::{Graph, Node};
use super::policy::Opening;
use super::request::Method;
use super::resolve::{self, Chain};
use super::step::literal_origin;
use super::url::Origin;
use super::DataLabel;
use crate::ask::{ChoiceSource, Questions};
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

/// The SHA-256 hashes of the fixed text of a request, one for each part: the text of its
/// declaration as it is written, with its `{{…}}` references, and which source each value
/// comes from. A hash is never the text.
///
/// This type is `#[non_exhaustive]`: obtain values from [`FixedText::new`],
/// [`FixedText::with_value_sources`] and the list functions.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixedText {
    /// The URL before its first `?`.
    pub address: [u8; 32],
    /// The URL after its first `?`.
    pub query: [u8; 32],
    /// The header names and values. A secret header gives its literal prefix and the
    /// name of its secret.
    pub headers: [u8; 32],
    /// The body.
    pub body: [u8; 32],
    /// Which source each value comes from: for each question that the request itself uses
    /// and that is not free text, a written list or the `from:` path and `each:`; and the
    /// file or pages of each data entry that it refers to. `None` when there is neither.
    pub value_sources: Option<[u8; 32]>,
}

impl FixedText {
    /// Hashes that a host kept, as a record of the list functions gave them, with none of
    /// the value sources.
    #[must_use]
    pub fn new(address: [u8; 32], query: [u8; 32], headers: [u8; 32], body: [u8; 32]) -> Self {
        Self {
            address,
            query,
            headers,
            body,
            value_sources: None,
        }
    }

    /// The same hashes with the hash of the value sources.
    #[must_use]
    pub fn with_value_sources(self, value_sources: [u8; 32]) -> Self {
        Self {
            value_sources: Some(value_sources),
            ..self
        }
    }

    /// The hashes of the request that `template` declares. Each part has its own domain,
    /// and each text and list gives its length first, so two declarations that differ
    /// never give one input.
    fn of(template: &RequestTemplate) -> Self {
        let (address, query) = match template.url.split_once('?') {
            Some((address, query)) => (address, Some(query)),
            None => (template.url.as_str(), None),
        };
        Self {
            address: Hashed::part(b"mds fixed address 1\0").text(address).end(),
            query: match query {
                Some(query) => Hashed::part(b"mds fixed query 1\0").tag(1).text(query),
                None => Hashed::part(b"mds fixed query 1\0").tag(0),
            }
            .end(),
            headers: headers_hash(template),
            body: match &template.body {
                None => Hashed::part(b"mds fixed body 1\0").tag(0),
                Some(BodyTemplate::Text(text)) => {
                    Hashed::part(b"mds fixed body 1\0").tag(1).text(text)
                }
                Some(BodyTemplate::Json(node)) => {
                    Hashed::part(b"mds fixed body 1\0").tag(2).node(node)
                }
            }
            .end(),
            value_sources: None,
        }
    }
}

fn headers_hash(template: &RequestTemplate) -> [u8; 32] {
    let mut hashed = Hashed::part(b"mds fixed headers 1\0").count(template.headers.len());
    for header in &template.headers {
        hashed = hashed.text(&header.name);
        hashed = match &header.value {
            HeaderSource::Text(text) => hashed.tag(0).text(text),
            HeaderSource::Secret { name, prefix } => hashed.tag(1).text(prefix).text(name),
        };
    }
    hashed.end()
}

/// The input of one hash, given piece by piece, so no copy of the text is made.
struct Hashed(Sha256);

impl Hashed {
    fn part(domain: &[u8]) -> Self {
        let mut state = Sha256::new();
        state.update(domain);
        Self(state)
    }

    /// The kind of what comes next.
    fn tag(mut self, tag: u8) -> Self {
        self.0.update(&[tag]);
        self
    }

    fn count(mut self, count: usize) -> Self {
        self.0.update(&(count as u64).to_le_bytes());
        self
    }

    fn text(self, text: &str) -> Self {
        let mut hashed = self.count(text.len());
        hashed.0.update(text.as_bytes());
        hashed
    }

    /// One value of a mapping body. The parser bounds the depth of the tree.
    fn node(self, node: &BodyNode) -> Self {
        match node {
            BodyNode::Map(entries) => entries
                .iter()
                .fold(self.tag(0).count(entries.len()), |hashed, (key, value)| {
                    hashed.text(key).node(value)
                }),
            BodyNode::List(items) => items
                .iter()
                .fold(self.tag(1).count(items.len()), Self::node),
            BodyNode::Text(text) => self.tag(2).text(text),
            BodyNode::Bool(flag) => self.tag(3).tag(u8::from(*flag)),
            BodyNode::Number(number) => {
                let mut hashed = self.tag(4);
                hashed.0.update(&number.to_bits().to_le_bytes());
                hashed
            }
            BodyNode::Null => self.tag(5),
        }
    }

    fn end(self) -> [u8; 32] {
        self.0.finish()
    }
}

/// What the request of one URL entry sends: the file that declares the entry, the entry,
/// the origin, the method, the secret names, each source of a value in its URL, headers
/// and body, each entry and secret that open a value of it, and the hashes of its fixed
/// text.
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
    /// Each URL entry that the request takes a value from, also through other entries,
    /// with each secret that the entry sends: sorted, each once.
    pub opened_by: Vec<Opening>,
    /// The hashes of the fixed text of the request. The list functions always give them.
    /// A record with none covers each fixed text.
    pub fixed_text: Option<FixedText>,
}

impl EntrySends {
    /// An entry that sends no secret and no value of a source. The record names no fixed
    /// text, so it covers each fixed text.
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
            opened_by: Vec::new(),
            fixed_text: None,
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

    /// The same entry with these entries and secrets that open a value of it.
    #[must_use]
    pub fn with_opened_by(self, opened_by: Vec<Opening>) -> Self {
        Self { opened_by, ..self }
    }

    /// The same entry with these hashes of its fixed text.
    #[must_use]
    pub fn with_fixed_text(self, fixed_text: FixedText) -> Self {
        Self {
            fixed_text: Some(fixed_text),
            ..self
        }
    }

    /// This record names the file, the entry, the origin and the method of `other`, each
    /// secret and source that `other` sends, and each entry with its secret that opens a
    /// value of it. A record with hashes of its fixed text
    /// ([`EntrySends::fixed_text`]) covers only a record with the same hashes. A record
    /// with none, as [`EntrySends::new`] gives it, covers each fixed text.
    #[must_use]
    pub fn covers(&self, other: &Self) -> bool {
        self.same_request(other)
            && self
                .fixed_text
                .is_none_or(|fixed| other.fixed_text == Some(fixed))
            && other.secrets.iter().all(|name| self.secrets.contains(name))
            && other
                .opened_by
                .iter()
                .all(|opening| self.opened_by.contains(opening))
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
/// base and through its child), so the same request joins its names. A request with other
/// fixed text is another one.
pub(crate) fn add(list: &mut Vec<EntrySends>, sends: EntrySends) {
    let Some(known) = list
        .iter_mut()
        .find(|known| known.same_request(&sends) && known.fixed_text == sends.fixed_text)
    else {
        list.push(sends);
        return;
    };
    for name in sends.secrets {
        if !known.secrets.contains(&name) {
            known.secrets.push(name);
        }
    }
    for opening in sends.opened_by {
        if let Err(at) = known.opened_by.binary_search(&opening) {
            known.opened_by.insert(at, opening);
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

/// Each data file and page collection entry that a request itself refers to, by name, with
/// its file, or its declaring file and pages.
type DataEntries<'g> = BTreeMap<&'g str, (Option<&'g str>, String)>;

/// What the URL entry of `node` sends. `None` when the source of a value is not known.
/// The bytes of the record are charged as temporaries.
pub(crate) fn entry_sends<'g>(
    node: Node<'g>,
    template: &'g RequestTemplate,
    scope: &Scope<'_, 'g>,
    mem: &mut MemBudget,
) -> Result<Option<EntrySends>, MdsError> {
    let origin = literal_origin(&template.url, mem)?;
    // Where the choices of each question that the request itself uses come from, by name.
    let mut chosen = BTreeMap::new();
    let mut data = DataEntries::new();
    let mut sends = EntrySends::new(node.module, &node.entry.name, origin, template.method)
        .with_fixed_text(FixedText::of(template));
    charge(
        mem,
        size_of::<EntrySends>() + node.module.len() + node.entry.name.len(),
    )?;
    for name in secret_names(template) {
        charge(mem, size_of::<String>() + name.len())?;
        sends.secrets.push(name.to_owned());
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
                // An entry that the request takes a value from has its own record, and
                // that record asks for its questions.
                if next == 1 && !chosen.contains_key(name) {
                    if let Some(source) = questions.choice_source(name) {
                        charge(mem, size_of::<(&str, ChoiceSource<'_>)>() + name.len())?;
                        chosen.insert(name, source);
                    }
                }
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
                    // An entry that the request takes a value from has its own record.
                    if next == 1 {
                        note(&mut data, &other.entry.name, None, &path, mem)?;
                    }
                    let bytes = path.len();
                    push(
                        &mut sends.sources,
                        SentSource::DataFile { path },
                        bytes,
                        mem,
                    )?;
                }
                Source::Collection { pages, .. } => {
                    if next == 1 {
                        note(&mut data, &other.entry.name, Some(other.module), pages, mem)?;
                    }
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
                        for name in secret_names(url) {
                            let opening = Opening::new(other.module, &other.entry.name, name);
                            if let Err(at) = sends.opened_by.binary_search(&opening) {
                                let text = other.module.len() + other.entry.name.len() + name.len();
                                charge(mem, size_of::<Opening>() + text)?;
                                sends.opened_by.insert(at, opening);
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(hash) = value_sources_hash(&chosen, &data) {
        sends.fixed_text = sends.fixed_text.map(|fixed| fixed.with_value_sources(hash));
    }
    Ok(Some(sends))
}

/// Note the data entry `name` once, with its file, or its declaring file and pages.
fn note<'g>(
    data: &mut DataEntries<'g>,
    name: &'g str,
    module: Option<&'g str>,
    text: &str,
    mem: &mut MemBudget,
) -> Result<(), MdsError> {
    if let Entry::Vacant(slot) = data.entry(name) {
        charge(mem, size_of::<(&str, Option<&str>, String)>() + text.len())?;
        slot.insert((module, text.to_owned()));
    }
    Ok(())
}

/// The hash of the kind of source of each question of `chosen` and of the source of each
/// entry of `data`. `None` when there is neither.
fn value_sources_hash(
    chosen: &BTreeMap<&str, ChoiceSource<'_>>,
    data: &DataEntries<'_>,
) -> Option<[u8; 32]> {
    if chosen.is_empty() && data.is_empty() {
        return None;
    }
    let mut hashed = Hashed::part(b"mds fixed value sources 1\0").count(chosen.len());
    for (name, source) in chosen {
        hashed = hashed.text(name);
        hashed = match source {
            ChoiceSource::List => hashed.tag(0),
            ChoiceSource::From { path, each: None } => hashed.tag(1).text(path).tag(0),
            ChoiceSource::From {
                path,
                each: Some(each),
            } => hashed.tag(1).text(path).tag(1).text(each),
        };
    }
    hashed = hashed.count(data.len());
    for (name, (module, text)) in data {
        hashed = hashed.text(name);
        hashed = match module {
            None => hashed.tag(0),
            Some(module) => hashed.tag(1).text(module),
        }
        .text(text);
    }
    Some(hashed.end())
}

/// The names of the secrets of the secret headers of `template`.
fn secret_names(template: &RequestTemplate) -> impl Iterator<Item = &str> {
    template
        .headers
        .iter()
        .filter_map(|header| match &header.value {
            HeaderSource::Secret { name, .. } => Some(name.as_str()),
            HeaderSource::Text(_) => None,
        })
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

    /// Two records of one request join their names only with the same fixed text: a
    /// record of other text stays its own. What opens a value stays sorted.
    #[test]
    fn only_records_of_one_fixed_text_join() {
        let origin = crate::AllowItem::parse("a.example").unwrap().origin();
        let record = |byte: u8, secret: &str| {
            EntrySends::new("main.mds", "u", origin.clone(), Method::Get)
                .with_secrets(vec![secret.to_owned()])
                .with_fixed_text(FixedText::new([byte; 32], [0; 32], [0; 32], [0; 32]))
        };
        let mut list = Vec::new();
        let opening = |secret: &str| Opening::new("main.mds", "k", secret);
        let opened = |sends: EntrySends| {
            let pairs = sends.secrets.iter().map(|name| opening(name)).collect();
            sends.with_opened_by(pairs)
        };
        add(&mut list, opened(record(1, "B")));
        add(&mut list, opened(record(1, "A")));
        add(&mut list, opened(record(1, "B")));
        add(&mut list, opened(record(2, "C")));
        let secrets: Vec<&[String]> = list.iter().map(|sends| &sends.secrets[..]).collect();
        assert_eq!(secrets, [&["B", "A"][..], &["C"][..]]);
        let pairs: Vec<&[Opening]> = list.iter().map(|sends| &sends.opened_by[..]).collect();
        assert_eq!(
            pairs,
            [&[opening("A"), opening("B")][..], &[opening("C")][..]]
        );

        // Other value sources are other fixed text too.
        let mut list = Vec::new();
        let fixed = FixedText::new([1; 32], [0; 32], [0; 32], [0; 32]);
        let chosen =
            |byte: u8| record(1, "A").with_fixed_text(fixed.with_value_sources([byte; 32]));
        for one in [record(1, "A"), chosen(1), chosen(2), chosen(1)] {
            add(&mut list, one);
        }
        assert_eq!(list, [record(1, "A"), chosen(1), chosen(2)]);
    }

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
