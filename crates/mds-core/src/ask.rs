//! Entry-module questions and fault policy.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use serde_yaml_ng::{Mapping, Value};

use crate::evaluator::budget::{MemBudget, Part};
use crate::parser::is_valid_identifier;
use crate::scope::VarLayer;
use crate::{MdsError, Value as RuntimeValue};

pub(crate) const NAME: &str = "ask";
pub(crate) const FAULT: &str = "on_fault";
const RESERVED: &str = "`ask` is reserved for answers; rename the variable";
const MAX_QUESTIONS: usize = 8;
const MAX_CHOICES: usize = 200;
const MAX_CHARS: usize = 200;

pub(crate) fn check_binding(name: &str) -> Result<(), MdsError> {
    if name == NAME {
        return Err(MdsError::syntax(RESERVED));
    }
    Ok(())
}

pub(crate) fn reserved_header_key(mapping: &Mapping) -> Option<&'static str> {
    [NAME, FAULT]
        .into_iter()
        .find(|key| mapping.contains_key(*key))
}

pub(crate) fn check_entry(mapping: Option<&Mapping>, entry: bool) -> Result<(), MdsError> {
    if !entry {
        if let Some(key) = mapping.and_then(reserved_header_key) {
            return Err(MdsError::yaml_error(format!(
                "`{key}:` is reserved for the entry module; rename the variable"
            )));
        }
    }
    Ok(())
}

pub(crate) fn validate_header(mapping: &Mapping) -> Result<(), MdsError> {
    if let Some(policy) = mapping.get(FAULT) {
        match policy.as_str() {
            Some("old") if mapping.contains_key(NAME) => {
                return Err(MdsError::yaml_error(
                    "`on_fault: old` cannot be used with `ask:`; use `no_answer`",
                ));
            }
            Some("old" | "no_answer") => {}
            _ => {
                return Err(MdsError::yaml_error(
                    "`on_fault` is reserved; use `no_answer` or `old`, or rename the variable",
                ))
            }
        }
    }
    let Some(raw) = mapping.get(NAME) else {
        return Ok(());
    };
    let rules = raw
        .as_mapping()
        .ok_or_else(|| MdsError::yaml_error(RESERVED))?;
    if !(1..=MAX_QUESTIONS).contains(&rules.len()) {
        return Err(MdsError::yaml_error("`ask:` needs 1 to 8 questions"));
    }
    for (key, rule) in rules {
        key.as_str()
            .filter(|name| is_valid_identifier(name))
            .ok_or_else(|| MdsError::yaml_error("each question name must be an identifier"))?;
        match rule {
            Value::String(text) if text == "text" => {}
            Value::Sequence(values) => {
                if !(1..=MAX_CHOICES).contains(&values.len()) {
                    return Err(MdsError::yaml_error("a question needs 1 to 200 choices"));
                }
                for (index, value) in values.iter().enumerate() {
                    let text = value.as_str().ok_or_else(|| {
                        MdsError::yaml_error("put each non-text choice in quotes")
                    })?;
                    if !valid_text(text) {
                        return Err(MdsError::yaml_error("each choice needs 1 to 200 characters on one line without control characters"));
                    }
                    if values[..index].contains(value) {
                        return Err(MdsError::yaml_error("a question has a duplicate choice"));
                    }
                }
            }
            Value::Mapping(source) => {
                if !source
                    .get("from")
                    .and_then(Value::as_str)
                    .is_some_and(valid_path)
                    || source
                        .keys()
                        .any(|key| !matches!(key.as_str(), Some("from" | "each")))
                {
                    return Err(MdsError::yaml_error(
                        "use `from:` with a data entry path and optional `each:`",
                    ));
                }
                if source
                    .get("each")
                    .is_some_and(|key| !key.as_str().is_some_and(is_valid_identifier))
                {
                    return Err(MdsError::yaml_error("`each:` needs a field name"));
                }
            }
            _ => {
                return Err(MdsError::yaml_error(
                    "use `text`, a list, or `from:` for each question",
                ))
            }
        }
    }
    Ok(())
}

fn valid_path(path: &str) -> bool {
    path.split('.').all(is_valid_identifier)
        && path.split('.').count() <= crate::limits::MAX_DOT_SEGMENTS
}

fn valid_text(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 4 * MAX_CHARS
        && text.chars().count() <= MAX_CHARS
        && !text
            .chars()
            .any(|c| matches!(c, '\n' | '\t') || crate::escape_class::is_control_char(c))
}

pub(crate) fn check_runtime(vars: &VarLayer) -> Result<(), MdsError> {
    if vars.contains_key(NAME) {
        return check_binding(NAME);
    }
    if vars.contains_key(FAULT) {
        return Err(MdsError::syntax(
            "`on_fault` is a reserved header key; rename the variable",
        ));
    }
    Ok(())
}

pub(crate) type Answers = HashMap<String, String>;

/// The values that a question accepts.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskChoices {
    /// One non-empty line of text.
    FreeText,
    /// Select one value from this list.
    List(Vec<String>),
    /// The data entry needs an answer before it can supply its list.
    Pending,
}

/// One question declared by the entry module.
///
/// Use `..` in a pattern to allow new fields.
///
/// ```compile_fail,E0638
/// fn name(question: mds::AskQuestion) -> String {
///     let mds::AskQuestion { name, choices: _ } = question;
///     name
/// }
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AskQuestion {
    /// Name used in the answer map.
    pub name: String,
    /// Values that the question accepts.
    pub choices: AskChoices,
}

impl AskQuestion {
    /// Create a question with its answer name and accepted choices.
    #[must_use]
    pub fn new(name: String, choices: AskChoices) -> Self {
        Self { name, choices }
    }
}

/// Where the choices of a question come from.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) enum ChoiceSource<'a> {
    /// A list that the header writes.
    List,
    /// The `from:` path as it is written, and `each:`.
    From {
        path: &'a str,
        each: Option<&'a str>,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct Questions<'a> {
    rules: &'a Mapping,
    pub(crate) entry: &'a str,
}

impl<'a> Questions<'a> {
    pub(crate) fn new(mapping: Option<&'a Mapping>, entry: &'a str) -> Option<Self> {
        Some(Self {
            rules: mapping?.get(NAME)?.as_mapping()?,
            entry,
        })
    }

    pub(crate) fn names(self) -> impl Iterator<Item = &'a str> {
        self.rules.keys().filter_map(Value::as_str)
    }

    pub(crate) fn source(self, name: &str) -> Option<Option<&'a str>> {
        Some(source_path(self.rules.get(name)?).map(root))
    }

    /// Where the choices of a question come from. `None` for free text.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn choice_source(self, name: &str) -> Option<ChoiceSource<'a>> {
        let rule = self.rules.get(name)?;
        match source_path(rule) {
            Some(path) => Some(ChoiceSource::From {
                path,
                each: rule.get("each").and_then(Value::as_str),
            }),
            None => rule.as_sequence().map(|_| ChoiceSource::List),
        }
    }

    /// The question has no choice list and no `from:`, so the reader writes the answer.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn is_free(self, name: &str) -> bool {
        self.rules
            .get(name)
            .is_some_and(|rule| rule.as_sequence().is_none() && source_path(rule).is_none())
    }

    pub(crate) fn sources(self) -> impl Iterator<Item = &'a str> {
        self.rules.values().filter_map(source_path).map(root)
    }

    pub(crate) fn check_sources(self, has_data: &dyn Fn(&str) -> bool) -> Result<(), MdsError> {
        for (name, rule) in self.rules {
            if let Some(path) = source_path(rule) {
                if !has_data(root(path)) {
                    return Err(MdsError::yaml_error(format!(
                        "question `{}` uses unknown data entry `{}`",
                        name.as_str().unwrap_or_default(),
                        root(path)
                    )));
                }
            }
        }
        Ok(())
    }
}

fn source_path(rule: &Value) -> Option<&str> {
    rule.as_mapping()?.get("from")?.as_str()
}

pub(crate) fn root(path: &str) -> &str {
    path.split_once('.').map_or(path, |(root, _)| root)
}

// Keep accepted answers separate until validation finishes. Request fields can read
// only these values, never the host map.
pub(crate) struct Resolution<'a> {
    questions: Questions<'a>,
    answers: Option<&'a Answers>,
    choices: HashMap<&'a str, AskChoices>,
    pub(crate) values: HashMap<String, RuntimeValue>,
    fault: Option<(&'static str, &'a str)>,
}

impl<'a> Resolution<'a> {
    pub(crate) fn new(
        questions: Questions<'a>,
        answers: Option<&'a Answers>,
        shared: bool,
    ) -> Self {
        let fault = answers.filter(|a| !shared && !a.is_empty()).and_then(|a| {
            let known = questions
                .names()
                .filter(|name| a.contains_key(*name))
                .count();
            (known != a.len()).then_some(("an answer names an unknown question", ""))
        });
        Self {
            questions,
            answers,
            choices: HashMap::new(),
            values: HashMap::new(),
            fault,
        }
    }

    pub(crate) fn refresh(
        &mut self,
        runtime: &VarLayer,
        vars: &VarLayer,
        mem: &mut MemBudget,
    ) -> Result<(), MdsError> {
        for (key, rule) in self.questions.rules {
            let name = key.as_str().ok_or_else(MdsError::internal)?;
            if self.choices.contains_key(name) {
                continue;
            }
            let choices = if let Some(path) = source_path(rule) {
                let mut parts = path.split('.');
                let entry = parts.next().ok_or_else(MdsError::internal)?;
                let Some(value) = runtime.value(entry).or_else(|| vars.value(entry)) else {
                    continue;
                };
                let value = parts.try_fold(value, field).ok_or_else(bad_list)?;
                let RuntimeValue::Array(items) = value else {
                    return Err(bad_list());
                };
                let each = rule.get("each").and_then(Value::as_str);
                AskChoices::List(choices_from(
                    items.iter().map(|item| {
                        match each.map_or(Some(item), |key| field(item, key)) {
                            Some(RuntimeValue::String(text)) => Some(text.as_str()),
                            _ => None,
                        }
                    }),
                    items.len(),
                    mem,
                )?)
            } else if let Some(items) = rule.as_sequence() {
                AskChoices::List(choices_from(
                    items.iter().map(Value::as_str),
                    items.len(),
                    mem,
                )?)
            } else {
                AskChoices::FreeText
            };
            let answer = self.answers.and_then(|answers| answers.get(name));
            match answer {
                None => {
                    self.fault.get_or_insert(("missing answer for", name));
                }
                Some(answer)
                    if valid_text(answer)
                        && match &choices {
                            AskChoices::List(items) => items.contains(answer),
                            AskChoices::FreeText => true,
                            AskChoices::Pending => false,
                        } =>
                {
                    mem.charge(Part::Temp, Some(name.len() + answer.len() + 128))?;
                    self.values
                        .insert(name.to_owned(), RuntimeValue::String(answer.clone()));
                }
                Some(_) => {
                    self.fault.get_or_insert(("invalid answer for", name));
                }
            }
            self.choices.insert(name, choices);
        }
        Ok(())
    }

    /// Whether the list can advance with a response from the current round.
    pub(crate) fn waits_for_choices(&self, pending: &HashSet<String>) -> bool {
        self.questions.sources().any(|name| pending.contains(name))
    }

    /// A pending request can advance; an unusable answer cannot.
    pub(crate) fn blocks(&self, path: &str, blocked: &HashSet<&str>) -> bool {
        let Some(name) = path.strip_prefix("ask.") else {
            return blocked.contains(root(path));
        };
        !self.values.contains_key(name)
            && (self.choices.contains_key(name)
                || self
                    .answers
                    .and_then(|answers| answers.get(name))
                    .is_none_or(|text| !valid_text(text))
                || self
                    .questions
                    .source(name)
                    .flatten()
                    .is_some_and(|source| blocked.contains(source)))
    }

    pub(crate) fn finish(mut self) -> Result<Option<RuntimeValue>, MdsError> {
        if let Some((reason, name)) = self.fault {
            let questions = self
                .questions
                .names()
                .map(|name| AskQuestion {
                    name: name.to_owned(),
                    choices: self.choices.remove(name).unwrap_or(AskChoices::Pending),
                })
                .collect();
            return Err(answer_error(reason, name, questions));
        }
        Ok((self.values.len() == self.questions.rules.len())
            .then_some(RuntimeValue::Object(self.values)))
    }
}

pub(crate) fn field<'a>(value: &'a RuntimeValue, name: &str) -> Option<&'a RuntimeValue> {
    match value {
        RuntimeValue::Object(fields) => fields.get(name),
        _ => None,
    }
}

fn bad_list() -> MdsError {
    MdsError::yaml_error("`from:` must give 1 to 200 distinct text choices; each choice needs 1 to 200 characters on one line without control characters")
}

fn choices_from<'a>(
    texts: impl Iterator<Item = Option<&'a str>>,
    count: usize,
    mem: &mut MemBudget,
) -> Result<Vec<String>, MdsError> {
    if !(1..=MAX_CHOICES).contains(&count) {
        return Err(bad_list());
    }
    mem.charge(Part::Temp, Some(count * size_of::<String>()))?;
    let mut items = Vec::<String>::with_capacity(count);
    for text in texts {
        let text = text.filter(|text| valid_text(text)).ok_or_else(bad_list)?;
        if items.iter().any(|item| item == text) {
            return Err(bad_list());
        }
        mem.charge(Part::Temp, Some(text.len()))?;
        items.push(text.to_owned());
    }
    Ok(items)
}

pub(crate) fn answer_error(reason: &str, name: &str, questions: Vec<AskQuestion>) -> MdsError {
    let mut message = reason.to_owned();
    if !name.is_empty() {
        message.push(' ');
        message.push_str(name);
    }
    for question in &questions {
        message.push_str("; ");
        message.push_str(&question.name);
        message.push_str(": ");
        match &question.choices {
            AskChoices::FreeText => message.push_str("free text"),
            AskChoices::Pending => message.push_str("choices need data"),
            AskChoices::List(items) => {
                const SHOW: usize = 20;
                for (i, item) in items.iter().take(SHOW).enumerate() {
                    if i != 0 {
                        message.push_str(", ");
                    }
                    message.push_str(&crate::sanitize_control_chars_wire(item));
                }
                if items.len() > SHOW && write!(message, " ({} more)", items.len() - SHOW).is_err()
                {
                    return MdsError::internal();
                }
            }
        }
    }
    MdsError::Ask { message, questions }
}

/// The value of the `on_fault:` header key. The compiler validates it but does not apply it.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnFault {
    /// The header value `no_answer`.
    NoAnswer,
    /// The header value `old`, which is not permitted with `ask:`.
    Old,
}

/// The runtime keys in a source header.
///
/// Use `..` in a pattern to allow new fields.
///
/// ```compile_fail,E0638
/// fn has_ask(header: mds::RuntimeHeader) -> bool {
///     let mds::RuntimeHeader { has_ask, on_fault: _ } = header;
///     has_ask
/// }
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RuntimeHeader {
    /// The source declares `ask:`. Compile to get its available choices.
    pub has_ask: bool,
    /// The declared policy, if present.
    pub on_fault: Option<OnFault>,
}

/// Read the runtime keys of the source header. This does not evaluate the body or read data.
///
/// # Errors
/// Returns an error if the source is too large or its header is invalid.
pub fn inspect_runtime_header(source: &str) -> Result<RuntimeHeader, MdsError> {
    let Some(map) = header_mapping(source)? else {
        return Ok(RuntimeHeader::default());
    };
    let on_fault = map.get(FAULT).map(|value| {
        if value.as_str() == Some("old") {
            OnFault::Old
        } else {
            OnFault::NoAnswer
        }
    });
    Ok(RuntimeHeader {
        has_ask: map.contains_key(NAME),
        on_fault,
    })
}

fn header_mapping(source: &str) -> Result<Option<Mapping>, MdsError> {
    crate::ModuleCache::check_source_size(source)?;
    let header = crate::lexer::header(source)?;
    let (mapping, _) =
        crate::resolver::parse_frontmatter_mapping(header.as_ref(), &mut MemBudget::default())?;
    Ok(mapping)
}

/// The data entry that gives the choices of the only question of the header.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn list_entry(source: &str) -> Result<Option<String>, MdsError> {
    let mapping = header_mapping(source)?;
    let Some(questions) = Questions::new(mapping.as_ref(), "") else {
        return Ok(None);
    };
    let mut names = questions.names();
    let (Some(name), None) = (names.next(), names.next()) else {
        return Ok(None);
    };
    Ok(questions.source(name).flatten().map(str::to_owned))
}
