//! Markdown blocks produced by the built-ins.

use std::borrow::Cow;
use std::io::{self, Write};

use super::{builtin_output_too_large, require_string_at, QuoteTail};
use crate::evaluator::budget::{display_len, render_value, MemBudget, Part};
use crate::limits::MAX_OUTPUT_SIZE;
use crate::safe_text::{line_break, Place, SafeText};
use crate::value::{Value, MAX_VALUE_DEPTH};
use crate::MdsError;

pub(super) fn quote(
    args: &[Value],
    data: Option<QuoteTail>,
    mem: &mut MemBudget,
) -> Result<Value, MdsError> {
    let text = match &args[0] {
        Value::String(text) => Cow::Borrowed(text.as_str()),
        Value::Object(_) => {
            return Err(MdsError::builtin_error(
                "quote() cannot print an object. Use code(value, \"json\").",
            ))
        }
        value => {
            let len = display_len(value)
                .filter(|&n| n <= MAX_OUTPUT_SIZE)
                .ok_or_else(|| builtin_output_too_large("quote"))?;
            mem.charge(Part::Temp, Some(len))?;
            Cow::Owned(render_value(value, len)?)
        }
    };
    let limit = MAX_OUTPUT_SIZE;
    let len = quote_lines(&text, data, limit, None)?;
    mem.charge(Part::Temp, Some(len))?;
    let mut out = String::with_capacity(len);
    quote_lines(&text, data, len, Some(&mut out))?;
    Ok(Value::String(out))
}

fn quote_lines(
    mut text: &str,
    data: Option<QuoteTail>,
    limit: usize,
    mut out: Option<&mut String>,
) -> Result<usize, MdsError> {
    let mut left = limit;
    let mut first = true;
    let place = Place {
        before: "> ",
        start_known: true,
        next: Some(Some('\n')),
        protect_pipe: false,
        ..Place::default()
    };
    for _ in 0..=text.len() {
        let split = text.find(line_break);
        let line = &text[..split.unwrap_or(text.len())];
        left = left
            .checked_sub(if first { 2 } else { 3 })
            .ok_or_else(MdsError::output_size_exceeded)?;
        if let Some(out) = out.as_deref_mut() {
            if !first {
                out.push('\n');
            }
            out.push_str("> ");
        }
        first = false;
        let bytes = if let Some(tail) = data {
            let mut place = Place {
                references: tail.references,
                ..place
            };
            if split.is_none() {
                place.next = tail.next;
                place.protect_pipe = tail.protect_pipe;
            }
            let mut safe = SafeText::new(line, false, place);
            if !matches!(place.next, Some(None | Some('\r' | '\n'))) {
                safe.protect_quote_end();
            }
            safe.render(false, left, out.as_deref_mut())?
        } else {
            if line.len() > left {
                return Err(MdsError::output_size_exceeded());
            }
            if let Some(out) = out.as_deref_mut() {
                out.push_str(line);
            }
            line.len()
        };
        left -= bytes;
        let Some(split) = split else {
            return Ok(limit - left);
        };
        let ch = text[split..]
            .chars()
            .next()
            .ok_or_else(MdsError::internal)?;
        text = &text[split + ch.len_utf8()..];
        if ch == '\r' {
            text = text.strip_prefix('\n').unwrap_or(text);
        }
    }
    Err(MdsError::internal())
}

pub(super) fn code(
    args: &[Value],
    _: Option<QuoteTail>,
    mem: &mut MemBudget,
) -> Result<Value, MdsError> {
    let lang = if args.len() == 2 {
        require_string_at(args, 1, "code", "lang")?
    } else {
        ""
    };
    if !lang
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'+'))
    {
        return Err(MdsError::builtin_error(
            "code() lang can only contain ASCII letters, digits, -, _ or +.",
        ));
    }
    let value = &args[0];
    let mut count = CodeText::default();
    code_text(value, &mut count, mem)?;
    let fence = (count.longest_tick_run + 1).max(3);
    let separator = count.last != Some(b'\n');
    let len = count.len + 2 * fence + lang.len().min(MAX_OUTPUT_SIZE) + 1 + usize::from(separator);
    if len > MAX_OUTPUT_SIZE {
        return Err(builtin_output_too_large("code"));
    }
    mem.charge(Part::Temp, Some(len))?;
    let mut out = CodeText {
        out: Some(Vec::with_capacity(len)),
        ..CodeText::default()
    };
    if let Some(buf) = &mut out.out {
        buf.resize(fence, b'`');
        buf.extend_from_slice(lang.as_bytes());
        buf.push(b'\n');
    }
    code_text(value, &mut out, mem)?;
    let mut buf = out.out.ok_or_else(MdsError::internal)?;
    if separator {
        buf.push(b'\n');
    }
    buf.resize(buf.len() + fence, b'`');
    String::from_utf8(buf)
        .map(Value::String)
        .map_err(|_| MdsError::internal())
}

fn code_text(value: &Value, out: &mut CodeText, mem: &mut MemBudget) -> Result<(), MdsError> {
    let result = match value {
        Value::Array(_) | Value::Object(_) => return json(out, value, 0, mem),
        Value::String(text) => out.write_all(text.as_bytes()),
        value => write!(out, "{value}"),
    };
    result.map_err(code_write_error)
}

#[derive(Default)]
struct CodeText {
    out: Option<Vec<u8>>,
    len: usize,
    tick_run: usize,
    longest_tick_run: usize,
    last: Option<u8>,
}

impl Write for CodeText {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.len = self
            .len
            .checked_add(bytes.len())
            .filter(|&n| n <= MAX_OUTPUT_SIZE)
            .ok_or(io::ErrorKind::WriteZero)?;
        if let Some(out) = &mut self.out {
            if bytes.len() > out.capacity() - out.len() {
                return Err(io::ErrorKind::WriteZero.into());
            }
            out.extend_from_slice(bytes);
        } else {
            // Markdown output drops CR bytes. Count runs and the final line
            // as they will appear after that step, but reserve the raw bytes.
            for &b in bytes {
                if b == b'\r' {
                    continue;
                }
                self.last = Some(b);
                self.tick_run = if b == b'`' { self.tick_run + 1 } else { 0 };
                self.longest_tick_run = self.longest_tick_run.max(self.tick_run);
            }
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn code_write_error(_: io::Error) -> MdsError {
    builtin_output_too_large("code")
}

// Let serde_json escape strings. Use the same number text as interpolation.
fn json(
    out: &mut CodeText,
    value: &Value,
    depth: usize,
    mem: &mut MemBudget,
) -> Result<(), MdsError> {
    if depth > MAX_VALUE_DEPTH {
        return Err(MdsError::compile_memory_exceeded());
    }
    let put = |out: &mut CodeText, text: &[u8]| out.write_all(text).map_err(code_write_error);
    let line = |out: &mut CodeText, comma: bool, depth| {
        write!(
            out,
            "{}\n{:width$}",
            if comma { "," } else { "" },
            "",
            width = 2 * depth
        )
        .map_err(code_write_error)
    };
    match value {
        Value::Array(values) => {
            put(out, b"[")?;
            for (i, value) in values.iter().enumerate() {
                line(out, i != 0, depth + 1)?;
                json(out, value, depth + 1, mem)?;
            }
            if !values.is_empty() {
                line(out, false, depth)?;
            }
            put(out, b"]")
        }
        Value::Object(values) => {
            put(out, b"{")?;
            let mark = mem.mark();
            let result = (|| {
                if out.out.is_some() {
                    // Keep the same charge as for a list of key-value pairs.
                    mem.charge(
                        Part::Temp,
                        values.len().checked_mul(size_of::<(&String, &Value)>()),
                    )?;
                    let mut keys: Vec<_> = values.keys().collect();
                    keys.sort_unstable();
                    object_fields(
                        out,
                        keys.into_iter().map(|key| (key, &values[key])),
                        depth,
                        mem,
                    )?;
                } else {
                    object_fields(out, values.iter(), depth, mem)?;
                }
                if !values.is_empty() {
                    line(out, false, depth)?;
                }
                put(out, b"}")
            })();
            mem.release_to(mark);
            result
        }
        Value::String(text) => json_string(out, text),
        Value::Date(day) => write!(out, "\"{day}\"").map_err(code_write_error),
        Value::Null => put(out, b"null"),
        Value::Number(n) if !n.is_finite() => Err(MdsError::builtin_error(
            "code() cannot print a non-finite JSON number.",
        )),
        value => write!(out, "{value}").map_err(code_write_error),
    }
}

fn object_fields<'a>(
    out: &mut CodeText,
    entries: impl Iterator<Item = (&'a String, &'a Value)>,
    depth: usize,
    mem: &mut MemBudget,
) -> Result<(), MdsError> {
    for (i, (key, value)) in entries.enumerate() {
        write!(
            out,
            "{}\n{:width$}",
            if i != 0 { "," } else { "" },
            "",
            width = 2 * (depth + 1)
        )
        .map_err(code_write_error)?;
        json_string(out, key)?;
        out.write_all(b": ").map_err(code_write_error)?;
        json(out, value, depth + 1, mem)?;
    }
    Ok(())
}

fn json_string(out: &mut CodeText, text: &str) -> Result<(), MdsError> {
    serde_json::to_writer(out, text).map_err(|_| builtin_output_too_large("code"))
}
