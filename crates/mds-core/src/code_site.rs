//! Track the root blocks that can consume a generated fence.

use std::borrow::Cow;

use crate::lexer::{scan_fence, Fence};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CodeSite {
    cursor: usize,
    block: Block,
    paragraph: Paragraph,
    list_indent: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Block {
    #[default]
    None,
    Fence(Fence),
    Raw(&'static str),
    Html,
    MaybeHtml,
    Ambiguous,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Paragraph {
    #[default]
    None,
    Text,
    Unclear,
}

impl CodeSite {
    // The output only grows. Scan each byte once between successive calls.
    #[inline(never)]
    pub(crate) fn is_blocked(&mut self, before: &str) -> bool {
        let Some(new) = before.get(self.cursor..) else {
            return true;
        };
        for line in new.split_terminator('\n') {
            let line = if line.contains('\r') {
                Cow::Owned(line.replace('\r', ""))
            } else {
                Cow::Borrowed(line)
            };
            self.scan_line(&line);
        }
        self.cursor = before.len();
        // The blank line before the new fence closes HTML kinds 6 and 7.
        matches!(
            self.block,
            Block::Fence(_) | Block::Raw(_) | Block::Ambiguous
        )
    }

    fn scan_line(&mut self, line: &str) {
        let (indent, text) = indentation(line, 0);
        let fence = || {
            (indent < 4 && text.starts_with(['`', '~']))
                .then(|| scan_fence(text.chars()))
                .flatten()
        };
        match self.block {
            Block::Fence(open) => {
                if fence().is_some_and(|m| m.fence.closes(open, text[m.info_start..].chars())) {
                    self.block = Block::None;
                }
                return;
            }
            Block::Raw(end) => {
                if closes_raw(text, end) {
                    self.block = Block::None;
                }
                return;
            }
            Block::Html | Block::MaybeHtml => {
                if text.is_empty() {
                    self.block = Block::None;
                } else if matches!(self.block, Block::MaybeHtml)
                    && indent < 4
                    && (fence().is_some() || raw_end(text).is_some())
                {
                    self.block = Block::Ambiguous;
                }
                return;
            }
            Block::Ambiguous => return,
            Block::None => {}
        }
        if text.is_empty() {
            self.paragraph = Paragraph::None;
            return;
        }
        // The generated fence has no container prefix. List continuations and
        // explicit quote lines cannot open a root block.
        if self.list_indent != 0 && indent >= self.list_indent {
            self.paragraph = Paragraph::Unclear;
            return;
        }
        let was_list = std::mem::take(&mut self.list_indent) != 0;
        if indent >= 4 {
            return;
        }
        if let Some(m) = fence().filter(|m| m.fence.opens_markdown(&text[m.info_start..])) {
            self.start(Block::Fence(m.fence));
        } else if let Some(end) = raw_end(text) {
            self.start(if closes_raw(text, end) {
                Block::None
            } else {
                Block::Raw(end)
            });
        } else if block_tag(text) {
            self.start(Block::Html);
        } else if self.paragraph != Paragraph::Text && standalone_tag(text) {
            self.start(if self.paragraph == Paragraph::Unclear {
                Block::MaybeHtml
            } else {
                Block::Html
            });
        } else if heading_or_break(text, self.paragraph == Paragraph::Text) {
            self.paragraph = Paragraph::None;
        } else if text.starts_with('>') {
            self.paragraph = Paragraph::Unclear;
        } else if let Some(width) =
            list_indent(text, indent, !was_list && self.paragraph != Paragraph::None)
        {
            self.list_indent = width;
            self.paragraph = Paragraph::Unclear;
        } else if (text.starts_with('[') && text.contains("]:"))
            || (text.contains('|')
                && text
                    .bytes()
                    .all(|b| matches!(b, b' ' | b'\t' | b'-' | b'|' | b':')))
            || text.starts_with(": ")
        {
            self.paragraph = Paragraph::Unclear;
        } else {
            self.paragraph = Paragraph::Text;
        }
    }

    fn start(&mut self, block: Block) {
        self.block = block;
        self.paragraph = Paragraph::None;
    }
}

fn indentation(line: &str, start: usize) -> (usize, &str) {
    let mut column = start;
    let text = line.trim_start_matches(|c| match c {
        ' ' => {
            column += 1;
            true
        }
        '\t' => {
            column += 4 - column % 4;
            true
        }
        _ => false,
    });
    (column, text)
}

fn list_indent(text: &str, indent: usize, interrupt: bool) -> Option<usize> {
    let marker = if text.starts_with(['-', '+', '*']) {
        1
    } else {
        let digits = text.bytes().take(10).take_while(u8::is_ascii_digit).count();
        if !(1..=9).contains(&digits)
            || !text[digits..].starts_with(['.', ')'])
            || interrupt && text[..digits].trim_start_matches('0') != "1"
        {
            return None;
        }
        digits + 1
    };
    let start = indent + marker;
    let (column, tail) = indentation(&text[marker..], start);
    if interrupt && tail.is_empty() || column == start && !tail.is_empty() {
        return None;
    }
    Some(if tail.is_empty() || column - start > 4 {
        start + 1
    } else {
        column
    })
}

fn heading_or_break(text: &str, paragraph: bool) -> bool {
    let hashes = text.bytes().take(7).take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes)
        && (text.len() == hashes || text[hashes..].starts_with([' ', '\t']))
    {
        return true;
    }
    let trimmed = text.trim_end_matches([' ', '\t']);
    if paragraph
        && trimmed.starts_with(['=', '-'])
        && trimmed.bytes().all(|b| b == trimmed.as_bytes()[0])
    {
        return true;
    }
    let mark = text.as_bytes()[0];
    matches!(mark, b'*' | b'-' | b'_')
        && text
            .bytes()
            .filter(|&b| !matches!(b, b' ' | b'\t'))
            .try_fold(0, |n, b| (b == mark).then_some(n + 1))
            .is_some_and(|n| n >= 3)
}

fn raw_end(text: &str) -> Option<&'static str> {
    let tail = text.strip_prefix('<')?;
    for (open, close) in [
        ("pre", "</pre>"),
        ("script", "</script>"),
        ("style", "</style>"),
        ("textarea", "</textarea>"),
    ] {
        if tail
            .get(..open.len())
            .is_some_and(|tag| tag.eq_ignore_ascii_case(open))
            && tail
                .as_bytes()
                .get(open.len())
                .is_none_or(|&b| html_space(char::from(b)) || b == b'>')
        {
            return Some(close);
        }
    }
    match tail.as_bytes() {
        [b'!', b'-', b'-', ..] => Some("-->"),
        [b'?', ..] => Some("?>"),
        [b'!', b'[', b'C', b'D', b'A', b'T', b'A', b'[', ..] => Some("]]>"),
        [b'!', letter, ..] if letter.is_ascii_alphabetic() => Some(">"),
        _ => None,
    }
}

fn closes_raw(text: &str, end: &str) -> bool {
    if end.starts_with('<') {
        text.as_bytes()
            .windows(end.len())
            .any(|part| part.eq_ignore_ascii_case(end.as_bytes()))
    } else {
        text.contains(end)
    }
}

fn block_tag(text: &str) -> bool {
    const TAGS: &[&str] = &[
        "address",
        "article",
        "aside",
        "base",
        "basefont",
        "blockquote",
        "body",
        "caption",
        "center",
        "col",
        "colgroup",
        "dd",
        "details",
        "dialog",
        "dir",
        "div",
        "dl",
        "dt",
        "fieldset",
        "figcaption",
        "figure",
        "footer",
        "form",
        "frame",
        "frameset",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "head",
        "header",
        "hr",
        "html",
        "iframe",
        "legend",
        "li",
        "link",
        "main",
        "menu",
        "menuitem",
        "nav",
        "noframes",
        "ol",
        "optgroup",
        "option",
        "p",
        "param",
        "search",
        "section",
        "summary",
        "table",
        "tbody",
        "td",
        "tfoot",
        "th",
        "thead",
        "title",
        "tr",
        "track",
        "ul",
    ];
    let Some(tag) = text.strip_prefix('<') else {
        return false;
    };
    let tag = tag.strip_prefix('/').unwrap_or(tag);
    let end = tag.bytes().take_while(u8::is_ascii_alphanumeric).count();
    (tag[end..].is_empty()
        || tag[end..].starts_with([' ', '\t', '>'])
        || tag[end..].starts_with("/>"))
        && TAGS
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&tag[..end]))
}

fn standalone_tag(text: &str) -> bool {
    let Some(tail) = text.trim_end_matches([' ', '\t']).strip_prefix('<') else {
        return false;
    };
    let (closing, tail) = tail.strip_prefix('/').map_or((false, tail), |s| (true, s));
    if !tail.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
        return false;
    }
    let name = tail
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'-')
        .count();
    let mut tail = &tail[name..];
    for _ in 0..tail.len() {
        let rest = tail.trim_start_matches(html_space);
        if rest == ">" || !closing && rest == "/>" {
            return true;
        }
        if closing || rest.len() == tail.len() {
            return false;
        }
        let Some(next) = attribute_end(rest) else {
            return false;
        };
        tail = next;
    }
    false
}

fn html_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\x0b' | '\x0c')
}

fn attribute_end(text: &str) -> Option<&str> {
    let start = |b: u8| b.is_ascii_alphabetic() || matches!(b, b'_' | b':');
    if !start(*text.as_bytes().first()?) {
        return None;
    }
    let len = text
        .bytes()
        .take_while(|&b| start(b) || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
        .count();
    let tail = &text[len..];
    let Some(value) = tail.trim_start_matches(html_space).strip_prefix('=') else {
        return Some(tail);
    };
    let value = value.trim_start_matches(html_space);
    if let quote @ (b'\'' | b'"') = *value.as_bytes().first()? {
        return Some(&value[2 + value[1..].find(char::from(quote))?..]);
    }
    let len = value
        .bytes()
        .take_while(|&b| {
            !matches!(
                b,
                b' ' | b'\t' | b'\x0c' | b'"' | b'\'' | b'=' | b'<' | b'>' | b'`'
            )
        })
        .count();
    (len != 0).then_some(&value[len..])
}
