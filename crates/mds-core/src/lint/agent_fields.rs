//! Frontmatter fields of coding-agent files: subagents, commands and skills.
//!
//! MDS emits frontmatter verbatim, so a template can be the source of a file that
//! another tool reads. The tool uses these fields, and the body does not need them.
//! `unused-variable` must not report them.
//!
//! The field names and types come from the public documentation:
//! - <https://code.claude.com/docs/en/sub-agents>
//! - <https://code.claude.com/docs/en/skills> (commands use the same fields)
//! - <https://agentskills.io/specification>

use serde_yaml_ng::{Mapping, Value};

use super::facts::RESERVED;

// The value types that a field accepts, one bit each.
const TEXT: u8 = 1;
/// A list of texts.
const TEXTS: u8 = 1 << 1;
/// A list of texts and mappings.
const LIST: u8 = 1 << 2;
const MAP: u8 = 1 << 3;
/// A whole number.
const COUNT: u8 = 1 << 4;
const FLAG: u8 = 1 << 5;

/// The documented fields, with the value types that each one accepts.
///
/// One table and one search keep the WASM binary small.
const FIELDS: &[(&str, u8)] = &[
    ("name", TEXT),
    ("description", TEXT),
    ("model", TEXT),
    ("effort", TEXT),
    ("color", TEXT),
    ("memory", TEXT),
    ("isolation", TEXT),
    ("permissionMode", TEXT),
    ("initialPrompt", TEXT),
    ("when_to_use", TEXT),
    ("context", TEXT),
    ("agent", TEXT),
    ("shell", TEXT),
    ("license", TEXT),
    ("compatibility", TEXT),
    ("tools", TEXT | TEXTS),
    ("disallowedTools", TEXT | TEXTS),
    ("skills", TEXT | TEXTS),
    ("allowed-tools", TEXT | TEXTS),
    ("disallowed-tools", TEXT | TEXTS),
    ("argument-hint", TEXT | TEXTS),
    ("arguments", TEXT | TEXTS),
    ("paths", TEXT | TEXTS),
    ("background", FLAG),
    ("omitClaudeMd", FLAG),
    ("disable-model-invocation", FLAG),
    ("user-invocable", FLAG),
    ("maxTurns", COUNT),
    ("autoCompactWindow", COUNT),
    ("hooks", MAP),
    ("metadata", MAP),
    ("experimental", MAP),
    ("mcpServers", LIST | MAP),
];

/// The value types that `value` can be.
fn types_of(value: &Value) -> u8 {
    match value {
        // YAML 1.2 reads these words as text, but the tools read them as a flag.
        Value::String(text) => match text.to_ascii_lowercase().as_str() {
            "yes" | "no" | "on" | "off" => TEXT | FLAG,
            _ => TEXT,
        },
        Value::Bool(_) => FLAG,
        Value::Number(number) => match number.as_u64() {
            Some(0 | 1) => COUNT | FLAG,
            Some(_) => COUNT,
            None => 0,
        },
        Value::Sequence(items) if items.iter().all(Value::is_string) => LIST | TEXTS,
        Value::Sequence(_) => LIST,
        Value::Mapping(_) => MAP,
        _ => 0,
    }
}

/// Whether `name` is a documented field and `value` has its documented type.
#[inline(never)]
pub(super) fn is_agent_field(name: &str, value: &Value) -> bool {
    FIELDS
        .iter()
        .any(|(field, accepted)| *field == name && accepted & types_of(value) != 0)
}

/// Whether the frontmatter is that of an agent, command or skill file.
///
/// Such a file has a text `description`, a text `when_to_use`, or a documented field
/// with a hyphen in its name. A hyphen can not be part of an MDS variable name, so that
/// field can only be for another tool. Other field names, such as `name` and `model`,
/// are also common variable names, so they do not identify the file. One exception: a
/// text `model` that is the only key, reserved MDS keys apart, is that of a command.
///
/// The kinds of file are not told apart: the same fields can be correct in one kind and
/// have no effect in another, and `name` with `description` fits an agent and a skill.
pub(super) fn is_agent_frontmatter(frontmatter: &Mapping) -> bool {
    let is_reserved = |key: &Value| key.as_str().is_some_and(|name| RESERVED.contains(&name));
    let only_key = frontmatter.keys().filter(|key| !is_reserved(key)).count() == 1;
    frontmatter.iter().any(|(key, value)| {
        key.as_str().is_some_and(|name| {
            (matches!(name, "description" | "when_to_use")
                || name.contains('-')
                || (only_key && name == "model"))
                && is_agent_field(name, value)
        })
    })
}
