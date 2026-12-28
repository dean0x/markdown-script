//! Render data as one line without Markdown block, link or HTML marks.

use crate::MdsError;

pub(crate) fn line_break(ch: char) -> bool {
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
        '-' | '*' | '_' | '=' | ':' | '|' => text,
        _ => return None,
    };
    (run.bytes().any(|b| matches!(b, b'-' | b'*' | b'_' | b'='))
        && run.chars().all(|ch| {
            matches!(ch, '-' | '*' | '_' | '=' | ':' | '|' | ' ' | '\t') || line_break(ch)
        }))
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

pub(crate) const PLACE_BYTES: usize = 1024;

pub(crate) fn bounded_prefix(text: &str, max: usize) -> &str {
    let end = max.min(text.len());
    (end.saturating_sub(3)..=end)
        .rev()
        .find_map(|i| text.get(..i))
        .unwrap_or_default()
}

// A delimiter on another line can give a pipe table meaning without a second
// pipe on this line. Accept a superset of the Markdown delimiter grammar.
pub(crate) fn table_delimiter(line: &str) -> bool {
    line.contains('|')
        && line.contains('-')
        && line
            .bytes()
            .all(|b| matches!(b, b'-' | b':' | b'|' | b' ' | b'\t' | b'>' | b'\r'))
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Place<'a> {
    pub(crate) before: &'a str,
    pub(crate) start_known: bool,
    // None is unknown. Some(None) is a known end.
    pub(crate) next: Option<Option<char>>,
    pub(crate) protect_pipe: bool,
}

/// One safe line. Count and check its length before reserving output, then write
/// with the same scan.
pub(crate) struct SafeText<'a> {
    text: &'a str,
    end: usize,
    block: Option<usize>,
    code: bool,
    backticks: bool,
    pipe: bool,
    last_close: Option<usize>,
    open_brackets: bool,
    close_end: Option<usize>,
    slash_end: bool,
}

impl<'a> SafeText<'a> {
    pub(crate) fn new(text: &'a str, code: bool, place: Place<'_>) -> Self {
        let text = text.trim_start_matches(|ch| matches!(ch, ' ' | '\t') || line_break(ch));
        // A define can trim the last spaces before the caller adds more text.
        // Check the exposed edge, but keep all spaces in the output buffer.
        let visible = if place.next.is_none() {
            text.trim_end()
        } else {
            text
        };
        let pipe = text.contains('|');
        let block = block_mark(visible);
        let needs_before =
            pipe || block.is_some() || text.starts_with(['(', ':', '`']) || visible.ends_with('`');
        let (cut, before) = if needs_before {
            let start = place.before.len().saturating_sub(PLACE_BYTES);
            (start..=start.saturating_add(3).min(place.before.len()))
                .find_map(|i| place.before.get(i..).map(|text| (i, text)))
                .unwrap_or((place.before.len(), ""))
        } else {
            (0, "")
        };
        let (prior, line) = before
            .rsplit_once('\n')
            .map_or((None, before), |(prior, line)| (Some(prior), line));
        let start_known = (place.start_known && (prior.is_some() || cut == 0))
            || prior.is_some_and(|prior| !prior.trim().is_empty());
        // Tables split cells before the inline parser can read their code spans.
        let code = code && !pipe;
        let line_has_text = (cut == 0 || prior.is_some())
            && line.bytes().any(|b| {
                !matches!(
                    b,
                    b' ' | b'\t' | b'0'
                        ..=b'9'
                            | b'>'
                            | b'-'
                            | b'+'
                            | b'*'
                            | b'.'
                            | b')'
                            | b'#'
                            | b'='
                            | b'_'
                            | b'~'
                            | b':'
                )
            });
        // A define trims leading whitespace before it returns.
        let link = text.starts_with(['(', ':'])
            && (line.strip_suffix(']').is_some_and(|s| !odd_backslashes(s))
                || !start_known && line.trim_end().is_empty());
        let brackets_at_start = text.starts_with('[')
            && (text.contains("]:")
                || (matches!(text.as_bytes().get(..3), Some(b"[ ]" | b"[x]" | b"[X]"))
                    && text[3..].chars().next().is_some_and(char::is_whitespace)));
        Self {
            text,
            end: visible.len(),
            block: if code || (!link && line_has_text) {
                None
            } else if link {
                Some(0)
            } else {
                block
            },
            code,
            backticks: !code
                && text.contains('`')
                && !plain_ticks(visible, line, start_known, place.next),
            pipe: pipe
                && (!start_known
                    || place.protect_pipe
                    || line.contains('|')
                    || prior.is_some_and(|prior| {
                        prior
                            .rsplit('\n')
                            .take_while(|s| !s.trim().is_empty())
                            .any(table_delimiter)
                    })),
            last_close: text.rfind(']'),
            open_brackets: brackets_at_start,
            close_end: match place.next {
                None | Some(Some('(' | '[' | ':')) => visible.strip_suffix(']').map(str::len),
                _ => None,
            },
            slash_end: !matches!(place.next, Some(Some(ch)) if ch == ' ' || ch.is_alphanumeric()),
        }
    }

    pub(crate) fn protect_quote_end(&mut self) {
        // A define can trim the trailing whitespace before the quote is printed.
        self.close_end = self.text.trim_end().strip_suffix(']').map(str::len);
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
        self.block == Some(i)
            || (ch == '`' && self.backticks)
            || (ch == '|' && self.pipe)
            || (ch == '['
                && (self.open_brackets
                    || next == Some('[')
                    || prev == ']'
                    || self.last_close.is_none_or(|end| end < i)))
            || self.close_end == Some(i)
            || (ch == '(' && prev == ']')
            || (ch == '<' && (i + 1 == self.end || word.needs_entity(self.text, i, next)))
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
            } else if i == self.end {
                slashes *= 2;
            }
            emit(&mut out, &mut count, limit, slashes, Some(ch), entity)?;
            slashes = 0;
            first = false;
        }
        if self.slash_end {
            slashes *= 2;
        }
        emit(&mut out, &mut count, limit, slashes, None, false)?;
        Ok(count)
    }
}

fn plain_ticks(text: &str, before: &str, start_known: bool, next: Option<Option<char>>) -> bool {
    if (text.starts_with('`') || text.ends_with('`'))
        && (!start_known || before.ends_with(['`', '\\']) || matches!(next, None | Some(Some('`'))))
    {
        return false;
    }
    let mut n = 0;
    for (i, _) in text.match_indices('`') {
        if i != 0 && matches!(text.as_bytes()[i - 1], b'`' | b'\\') {
            return false;
        }
        n += 1;
    }
    n % 2 == 0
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

/// A caller's final backslash must not cancel this fragment's initial escape.
pub(crate) fn guard_rendered_escape(before: &str, fragment: &str) -> bool {
    before.ends_with('\\')
        && (fragment.starts_with("&lt;")
            || fragment.starts_with('\\')
                && fragment
                    .trim_start_matches('\\')
                    .starts_with(|ch: char| ch.is_ascii_punctuation()))
        && odd_backslashes(before)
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
            Default::default(),
        );
        let expected = "a b c d e f g h i";
        let len = text.render(false, expected.len(), None).unwrap();
        let mut output = String::with_capacity(len);
        assert_eq!(text.render(false, len, Some(&mut output)).unwrap(), len);
        assert_eq!(output, expected);
    }

    #[test]
    fn the_count_refuses_a_value_that_only_exceeds_the_limit_after_escape() {
        let text = SafeText::new("|||", false, Default::default());
        assert_eq!(text.render(false, 6, None).unwrap(), 6);
        assert_eq!(
            text.render(false, 5, None).unwrap_err().serialize().code,
            "mds::resource_limit"
        );
    }
}
