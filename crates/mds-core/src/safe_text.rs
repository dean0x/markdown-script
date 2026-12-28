//! Render data as one line without Markdown block, link or HTML marks.

use crate::MdsError;

pub(crate) fn line_break(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

pub(crate) fn whitespace(ch: char) -> bool {
    ch.is_whitespace()
}

fn space_or_end(ch: Option<char>) -> bool {
    ch.is_none_or(whitespace)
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
        && run
            .chars()
            .all(|ch| matches!(ch, '-' | '*' | '_' | '=' | ':' | '|') || whitespace(ch)))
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
    pub(crate) heading: bool,
    pub(crate) list_suffix: bool,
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
    image: Option<usize>,
    angle_tail: bool,
    bracket_context: bool,
    attribute: bool,
    protect_definition: bool,
    list_digits: bool,
}

impl<'a> SafeText<'a> {
    pub(crate) fn new(text: &'a str, code: bool, place: Place<'_>) -> Self {
        let text = text.trim_start_matches(whitespace);
        let visible = text.trim_end_matches(whitespace);
        // Two spaces produced by the value must not create a hard break.
        let text = if matches!(place.next, None | Some(Some('\r' | '\n')))
            && text[visible.len()..].chars().take(2).count() == 2
        {
            visible
        } else {
            text
        };
        let pipe = text.contains('|');
        let block = block_mark(visible);
        let needs_before = pipe
            || place.list_suffix
            || text.contains(['[', ']'])
            || block.is_some()
            || text.starts_with(['(', ':', '`'])
            || visible.ends_with('`');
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
            && line.chars().any(|ch| {
                !whitespace(ch)
                    && !matches!(
                        ch,
                        '0'..='9'
                            | '>'
                            | '-'
                            | '+'
                            | '*'
                            | '.'
                            | ')'
                            | '#'
                            | '='
                            | '_'
                            | '~'
                            | ':'
                            | '|'
                    )
            });
        // A define trims leading whitespace before it returns.
        let definition = text.starts_with(':')
            && line.trim_start_matches([' ', '\t', '>']).is_empty()
            && (cut != 0
                || prior.is_some_and(|text| !text.trim_end_matches(whitespace).is_empty()));
        let link = text.starts_with(['(', ':'])
            && (line.strip_suffix(']').is_some_and(|s| !odd_backslashes(s))
                || !start_known && line.trim_end().is_empty());
        let bracket_context = line.ends_with(']')
            || line
                .rmatch_indices(['[', ']'])
                .find(|&(i, _)| !odd_backslashes(&line[..i]))
                .is_some_and(|(_, mark)| mark == "[");
        let brackets_at_start = text.starts_with('[')
            && (text.contains("]:")
                || text.starts_with("[!")
                || (matches!(text.as_bytes().get(..3), Some(b"[ ]" | b"[x]" | b"[X]"))
                    && text[3..]
                        .chars()
                        .next()
                        .or(place.next.flatten())
                        .is_none_or(whitespace)));
        Self {
            text,
            end: if place.next.is_none() {
                visible.len()
            } else {
                text.len()
            },
            block: if code || (!link && line_has_text) {
                None
            } else if link || definition {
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
            image: if matches!(place.next, Some(Some('['))) {
                visible.strip_suffix('!').map(str::len)
            } else {
                None
            },
            angle_tail: place.next.is_none(),
            bracket_context,
            attribute: place.heading && {
                let tail = visible.trim_end_matches('#').trim_end();
                tail.ends_with('}') || tail.rfind('{') > tail.rfind('}')
            },
            protect_definition: bracket_context || !brackets_at_start || place.next.is_none(),
            list_digits: !code
                && place.list_suffix
                && !line_has_text
                && text == visible
                && (1..=9).contains(&text.len())
                && text.bytes().all(|b| b.is_ascii_digit()),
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
            || (ch == ']' && next == Some('[') && self.last_close.is_some_and(|end| end > i))
            || self.close_end == Some(i)
            || self.image == Some(i)
            || (self.bracket_context && matches!(ch, '[' | ']'))
            || (prev == ']' && (ch == '(' || (ch == ':' && self.protect_definition)))
            || (self.attribute && matches!(ch, '{' | '}'))
            || (ch == '<'
                && (i + 1 == self.end || word.needs_entity(self.text, i, next, self.angle_tail)))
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
            let entity = if escape {
                match ch {
                    '<' => "&lt;",
                    '{' => "&#123;",
                    '}' => "&#125;",
                    '[' if self.bracket_context => "&#91;",
                    ']' if self.bracket_context => "&#93;",
                    _ => "",
                }
            } else {
                ""
            };
            if escape {
                slashes = slashes * 2
                    + usize::from(entity.is_empty())
                    + usize::from(first && prefix_slash);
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
        slashes += usize::from(self.list_digits);
        emit(&mut out, &mut count, limit, slashes, None, "")?;
        Ok(count)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeadingTail {
    NotTrailing,
    SameLine,
    Underline,
    UnindentedUnderline,
}

impl HeadingTail {
    pub(crate) fn can_underline(self) -> bool {
        matches!(self, Self::Underline | Self::UnindentedUnderline)
    }
}

pub(crate) fn heading_before(
    before: &str,
    inherited: bool,
    tail: HeadingTail,
    mut start_known: bool,
) -> bool {
    if tail == HeadingTail::NotTrailing {
        return false;
    }
    let start = before.len().saturating_sub(PLACE_BYTES);
    let bytes = &before.as_bytes()[start..];
    let mut may_be_nested = !start_known;
    let line = if let Some(i) = bytes.iter().rposition(|&b| b == b'\n') {
        // A define trims leading blank lines, so those lines do not prove an edge.
        let earlier_text = before
            .get(start..start + i)
            .is_some_and(|s| !s.trim().is_empty());
        if inherited && (start != 0 || !earlier_text) {
            return true;
        }
        start_known |= earlier_text;
        may_be_nested |= earlier_text || start != 0;
        &before[start + i + 1..]
    } else if start != 0 || inherited {
        return true;
    } else {
        before
    };
    // A list can consume indentation that would otherwise make a code block.
    let content = if may_be_nested {
        line.trim_start_matches([' ', '\t'])
    } else {
        line
    };
    if atx_heading(content) {
        return true;
    }
    if !tail.can_underline() || content.starts_with('\t') || content.starts_with("    ") {
        return false;
    }
    // A flush underline cannot stay inside a nonempty list item.
    tail != HeadingTail::UnindentedUnderline
        || !start_known
        || !line
            .split_once([' ', '\t'])
            .is_some_and(|(mark, _)| matches!(mark, "-" | "+" | "*" | "1." | "1)"))
}

fn atx_heading(mut line: &str) -> bool {
    for _ in 0..line.len() {
        let rest = line.trim_start_matches(' ');
        if line.len() - rest.len() > 3 || rest.starts_with('\t') {
            return false;
        }
        if let Some(quote) = rest.strip_prefix('>') {
            line = quote.strip_prefix(' ').unwrap_or(quote);
            continue;
        }
        let Some((mark, tail)) = rest.split_once([' ', '\t']) else {
            return false;
        };
        if (1..=6).contains(&mark.len()) && mark.bytes().all(|b| b == b'#') {
            return true;
        }
        if matches!(mark, "-" | "+" | "*")
            || mark.strip_suffix(['.', ')']).is_some_and(|digits| {
                (1..=9).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
            })
        {
            line = tail;
        } else {
            return false;
        }
    }
    false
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
    open: bool,
}

impl AngleWord {
    fn needs_entity(&mut self, text: &str, i: usize, next: Option<char>, angle_tail: bool) -> bool {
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
            self.open = angle_tail && end == rest.len() && !rest[..end].contains('>');
        }
        self.last_at.is_some_and(|at| i < at)
            || (self.open && next.is_some_and(|ch| ch.is_ascii_digit()))
    }
}

/// A caller's final backslash must not cancel this fragment's initial escape.
pub(crate) fn guard_rendered_escape(before: &str, fragment: &str) -> bool {
    before.ends_with('\\')
        && ((fragment.starts_with("&lt;") || fragment.starts_with("&#"))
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
    entity: &str,
) -> Result<(), MdsError> {
    let bytes = if entity.is_empty() {
        ch.map_or(0, char::len_utf8)
    } else {
        entity.len()
    };
    *count = count
        .checked_add(slashes)
        .and_then(|n| n.checked_add(bytes))
        .filter(|&n| n <= limit)
        .ok_or_else(MdsError::output_size_exceeded)?;
    if let Some(out) = out {
        out.extend(std::iter::repeat_n('\\', slashes));
        if !entity.is_empty() {
            out.push_str(entity);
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
