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

/// The documented value type of a field.
#[derive(Clone, Copy)]
enum FieldType {
    Text,
    TextOrList,
    Flag,
    Count,
    Map,
    ListOrMap,
}

impl FieldType {
    fn accepts(self, value: &Value) -> bool {
        match self {
            FieldType::Text => value.is_string(),
            FieldType::TextOrList => {
                value.is_string()
                    || value
                        .as_sequence()
                        .is_some_and(|items| items.iter().all(Value::is_string))
            }
            FieldType::Flag => match value {
                Value::Bool(_) => true,
                // YAML 1.2 reads these words as text, but the tools read them as flags.
                Value::String(word) => ["yes", "no", "on", "off"]
                    .iter()
                    .any(|flag| word.eq_ignore_ascii_case(flag)),
                Value::Number(number) => matches!(number.as_u64(), Some(0 | 1)),
                _ => false,
            },
            FieldType::Count => value.as_u64().is_some(),
            FieldType::Map => value.is_mapping(),
            FieldType::ListOrMap => value.is_sequence() || value.is_mapping(),
        }
    }
}

/// The type of the documented field `name`, or `None` for any other key.
fn field_type(name: &str) -> Option<FieldType> {
    Some(match name {
        "name" | "description" | "model" | "effort" | "color" | "memory" | "isolation"
        | "permissionMode" | "initialPrompt" | "when_to_use" | "context" | "agent" | "shell"
        | "license" | "compatibility" => FieldType::Text,
        "tools" | "disallowedTools" | "skills" | "allowed-tools" | "disallowed-tools"
        | "argument-hint" | "arguments" | "paths" => FieldType::TextOrList,
        "background" | "omitClaudeMd" | "disable-model-invocation" | "user-invocable" => {
            FieldType::Flag
        }
        "maxTurns" | "autoCompactWindow" => FieldType::Count,
        "hooks" | "metadata" | "experimental" => FieldType::Map,
        "mcpServers" => FieldType::ListOrMap,
        _ => return None,
    })
}

/// Whether `name` is a documented field and `value` has its documented type.
pub(super) fn is_agent_field(name: &str, value: &Value) -> bool {
    field_type(name).is_some_and(|expected| expected.accepts(value))
}

/// Whether the frontmatter is that of an agent, command or skill file.
///
/// Such a file has a text `description`, a text `when_to_use`, or a documented field
/// with a hyphen in its name. A hyphen can not be part of an MDS variable name, so that
/// field can only be for another tool. Other field names, such as `name` and `model`,
/// are also common variable names, so they do not identify the file.
///
/// The kinds of file are not told apart: the same fields can be correct in one kind and
/// have no effect in another, and `name` with `description` fits an agent and a skill.
pub(super) fn is_agent_frontmatter(frontmatter: &Mapping) -> bool {
    frontmatter.iter().any(|(key, value)| {
        key.as_str().is_some_and(|name| {
            (matches!(name, "description" | "when_to_use") || name.contains('-'))
                && is_agent_field(name, value)
        })
    })
}
