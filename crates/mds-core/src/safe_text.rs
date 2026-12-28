//! Render data as one line without Markdown block, link or HTML marks.

use crate::MdsError;

fn line_break(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn space_or_end(ch: Option<char>) -> bool {
    ch.is_none_or(|ch| matches!(ch, ' ' | '\t') || line_break(ch))
}

/// The byte offset of a block mark, if one starts the value.
fn block_mark(text: &str) -> Option<usize> {
    let mut chars = text.chars();
    let first = chars.next()?;
    let rest = chars.as_str();
    let run = match first {
        '#' => {
            let extra = rest.bytes().take_while(|&b| b == b'#').take(6).count();
            return (extra < 6 && space_or_end(rest[extra..].chars().next())).then_some(0);
        }
        '0'..='9' => {
            let end = 1 + rest.bytes().take_while(u8::is_ascii_digit).take(9).count();
            let mut tail = text[end..].chars();
            return (end <= 9
                && matches!(tail.next(), Some('.' | ')'))
                && space_or_end(tail.next()))
            .then_some(end);
        }
        '>' | '~' if first == '>' || rest.starts_with("~~") || rest.bytes().all(|b| b == b'~') => {
            return Some(0)
        }
        '-' | '+' | '*' | '.' | ')' if space_or_end(chars.next()) => return Some(0),
        '-' | '*' | '_' | '=' | ':' => text,
        _ => return None,
    };
    (run.bytes().any(|b| matches!(b, b'-' | b'*' | b'_' | b'='))
        && run
            .chars()
            .all(|ch| matches!(ch, '-' | '*' | '_' | '=' | ':' | ' ' | '\t') || line_break(ch)))
    .then_some(0)
}

/// Prove a single template code span from a bounded suffix of the current paragraph.
/// Reject a cut paragraph: an earlier backtick can change which tick opens the span.
pub(crate) fn code_span(before: &str, after: &str) -> bool {
    if !after.starts_with('`') || after.starts_with("``") || !before.ends_with('`') {
        return false;
    }
    let cut = before.len().saturating_sub(1024);
    let mut lines = before.as_bytes()[cut..].rsplit(|&b| b == b'\n').peekable();
    let mut current = true;
    while let Some(line) = lines.next() {
        if line.iter().all(|b| matches!(b, b' ' | b'\t' | b'\r')) {
            return !current && (cut == 0 || lines.peek().is_some());
        }
        let mut odd = false;
        for (i, &b) in line.iter().enumerate() {
            if b == b'<' {
                return false;
            }
            if b == b'`' {
                if i > 0 && matches!(line[i - 1], b'`' | b'\\') {
                    return false;
                }
                odd = !odd;
            }
        }
        if odd != current {
            return false;
        }
        current = false;
    }
    cut == 0
}

/// One safe line. Count and check its length before reserving output, then write
/// with the same scan. Pass empty context and `false` for a line in a notice.
pub(crate) struct SafeText<'a> {
    text: &'a str,
    block: Option<usize>,
    code: bool,
}

impl<'a> SafeText<'a> {
    pub(crate) fn new(text: &'a str, code: bool) -> Self {
        let text = text.trim_start_matches(|ch| matches!(ch, ' ' | '\t') || line_break(ch));
        // Tables split cells before the inline parser can read their code spans.
        let code = code && !text.contains('|');
        Self {
            text,
            block: if code { None } else { block_mark(text) },
            code,
        }
    }

    /// Protect a mark that could complete a link from the preceding output.
    pub(crate) fn protect_link(mut self, before: &str, uncertain_start: bool) -> Self {
        if !self.code
            && self.text.starts_with(['(', ':'])
            && (before
                .strip_suffix(']')
                .is_some_and(|text| !odd_backslashes(text))
                || uncertain_start && before.trim_end().is_empty())
        {
            self.block = Some(0);
        }
        self
    }

    pub(crate) fn prefix_slash(&self, before: &str) -> bool {
        if self.code || !before.ends_with('\\') {
            return false;
        }
        let first = self.text.trim_start_matches('\\');
        let mut chars = first.chars();
        chars.next().is_some_and(|ch| {
            self.escapes(
                self.text.len() - first.len(),
                ch,
                chars.next(),
                '\0',
                &mut AngleWord::default(),
            ) && odd_backslashes(before)
        })
    }

    fn escapes(
        &self,
        i: usize,
        ch: char,
        next: Option<char>,
        prev: char,
        word: &mut AngleWord,
    ) -> bool {
        // A bracket can also form a shortcut reference with a definition
        // elsewhere in the page. Do not leave an opening bracket active.
        self.block == Some(i)
            || matches!(ch, '`' | '|' | '[')
            || (ch == ']' && next.is_none())
            || (ch == '(' && prev == ']')
            || (ch == '<' && word.needs_entity(self.text, i, next))
    }

    /// With no output buffer, count the exact bytes. With a buffer, the caller
    /// must first reserve and charge those bytes.
    pub(crate) fn render(
        &self,
        prefix_slash: bool,
        limit: usize,
        mut out: Option<&mut String>,
    ) -> Result<usize, MdsError> {
        let mut count = 0usize;
        let mut indices = self.text.char_indices().peekable();
        let mut slashes = 0usize;
        let mut prev = '\0';
        let mut first = true;
        let mut word = AngleWord::default();
        while let Some((i, mut ch)) = indices.next() {
            let next = indices.peek().map(|&(_, ch)| ch);
            if line_break(ch) {
                if ch == '\r' && next == Some('\n') {
                    indices.next();
                }
                ch = ' ';
            }
            let escape = !self.code && self.escapes(i, ch, next, prev, &mut word);
            if self.code && ch == '`' {
                ch = '\'';
            }
            prev = ch;
            if !self.code && ch == '\\' {
                slashes += 1;
                continue;
            }
            let entity = escape && ch == '<';
            if escape {
                slashes = slashes * 2 + usize::from(!entity) + usize::from(first && prefix_slash);
            }
            emit(&mut out, &mut count, limit, slashes, Some(ch), entity)?;
            slashes = 0;
            first = false;
        }
        emit(&mut out, &mut count, limit, slashes * 2, None, false)?;
        Ok(count)
    }
}

#[derive(Default)]
struct AngleWord {
    end: usize,
    last_at: Option<usize>,
}

impl AngleWord {
    fn needs_entity(&mut self, text: &str, i: usize, next: Option<char>) -> bool {
        match next {
            None | Some('/' | '!' | '?') => return true,
            Some(ch) if ch.is_ascii_alphabetic() => return true,
            Some(ch) if ch.is_whitespace() => return false,
            _ => (),
        }
        // Remember the last @ in this word. Repeated < signs share the scan.
        if i >= self.end {
            let rest = &text[i + 1..];
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            self.end = i + 1 + end;
            self.last_at = rest[..end].rfind('@').map(|at| i + 1 + at);
        }
        self.last_at.is_some_and(|at| i < at)
    }
}

pub(crate) fn odd_backslashes(text: &str) -> bool {
    text.bytes().rev().take_while(|&b| b == b'\\').count() % 2 != 0
}

fn emit(
    out: &mut Option<&mut String>,
    count: &mut usize,
    limit: usize,
    slashes: usize,
    ch: Option<char>,
    entity: bool,
) -> Result<(), MdsError> {
    const LESS_THAN: &str = "&lt;";
    let bytes = if entity {
        LESS_THAN.len()
    } else {
        ch.map_or(0, char::len_utf8)
    };
    *count = count
        .checked_add(slashes)
        .and_then(|n| n.checked_add(bytes))
        .filter(|&n| n <= limit)
        .ok_or_else(MdsError::output_size_exceeded)?;
    if let Some(out) = out {
        out.extend(std::iter::repeat_n('\\', slashes));
        if entity {
            out.push_str(LESS_THAN);
        } else if let Some(ch) = ch {
            out.push(ch);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::SafeText;

    #[test]
    fn every_line_break_becomes_one_space() {
        let text = SafeText::new(
            "\u{2028}a\rb\nc\r\nd\u{b}e\u{c}f\u{85}g\u{2028}h\u{2029}i",
            false,
        );
        let expected = "a b c d e f g h i";
        let len = text.render(false, expected.len(), None).unwrap();
        let mut output = String::with_capacity(len);
        assert_eq!(text.render(false, len, Some(&mut output)).unwrap(), len);
        assert_eq!(output, expected);
    }

    #[test]
    fn the_count_refuses_a_value_that_only_exceeds_the_limit_after_escape() {
        let text = SafeText::new("|||", false);
        assert_eq!(text.render(false, 6, None).unwrap(), 6);
        assert_eq!(
            text.render(false, 5, None).unwrap_err().serialize().code,
            "mds::resource_limit"
        );
    }
}
