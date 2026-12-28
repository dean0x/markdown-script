//! Entry-module questions and fault policy.

use serde_yaml_ng::{Mapping, Value};

use crate::parser::is_valid_identifier;
use crate::MdsError;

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

pub(crate) fn check_entry(mapping: Option<&Mapping>, entry: bool) -> Result<(), MdsError> {
    if !entry {
        for key in [NAME, FAULT] {
            if mapping.is_some_and(|map| map.contains_key(key)) {
                return Err(MdsError::yaml_error(format!(
                    "`{key}:` is reserved for the entry module; rename the variable"
                )));
            }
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
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

pub(crate) fn check_runtime(vars: &crate::scope::VarLayer) -> Result<(), MdsError> {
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
