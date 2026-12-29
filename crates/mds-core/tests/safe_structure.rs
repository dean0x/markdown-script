use std::collections::HashMap;

use mds::{CompileOptions, VirtualFs};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use serde_json::json;

const HEAD: &str = "---\ndata: {x: ./x.json, y: ./y.json, items: ./items.json}\n---\n";
const SEED: u64 = 0xd4b8_dc2a_7cfe_9f31;
const RANDOM: usize = 1_000;

#[derive(Clone, Copy)]
struct Position {
    name: &'static str,
    body: &'static str,
    extra: &'static [(&'static str, &'static str)],
    input: Input,
}

#[derive(Clone, Copy)]
enum Input {
    File,
    Answer,
    Message,
    Page,
}

const fn file(name: &'static str, body: &'static str) -> Position {
    Position {
        name,
        body,
        extra: &[],
        input: Input::File,
    }
}

const fn modules(
    name: &'static str,
    body: &'static str,
    extra: &'static [(&'static str, &'static str)],
) -> Position {
    Position {
        extra,
        ..file(name, body)
    }
}

impl Position {
    fn prints_pair(self) -> bool {
        self.body.contains("{{y}}") || self.extra.iter().any(|(_, text)| text.contains("{{y}}"))
    }

    fn with(self, x: &str, y: &str) -> String {
        self.render(x, y)
            .unwrap_or_else(|error| panic!("{}: {x:?}: {error}", self.name))
    }

    fn render(self, x: &str, y: &str) -> Result<String, mds::MdsError> {
        let mut files = HashMap::from([
            ("x.json".into(), json!(x).to_string()),
            ("y.json".into(), json!(y).to_string()),
            ("items.json".into(), json!([x]).to_string()),
        ]);
        files.extend(
            self.extra
                .iter()
                .map(|(path, text)| ((*path).into(), format!("{HEAD}{text}"))),
        );
        let mut options = CompileOptions::default();
        let head = match self.input {
            Input::File => HEAD,
            Input::Answer | Input::Message => {
                options = options.with_answers(HashMap::from([("note".into(), x.into())]));
                "---\nask: {note: text}\n---\n"
            }
            Input::Page => {
                files.insert(
                    "note.md".into(),
                    format!("---\ntype: Rule\ntitle: {}\n---\nText.\n", json!(x)),
                );
                "@import \"./note.md\" as note\n"
            }
        };
        files.insert("main.mds".into(), format!("{head}{}", self.body));
        let result = mds::compile_virtual_fs(VirtualFs::new(files), "main.mds", None, options)?;
        Ok(match self.input {
            Input::Message => result.into_messages().unwrap().remove(0).content,
            _ => result.into_markdown().unwrap(),
        })
    }
}

fn parser(text: &str) -> Parser<'_> {
    Parser::new_ext(
        text,
        Options::ENABLE_TABLES
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_GFM
            | Options::ENABLE_WIKILINKS
            | Options::ENABLE_HEADING_ATTRIBUTES
            | Options::ENABLE_DEFINITION_LIST,
    )
}

fn inline_look(event: &Event<'_>) -> bool {
    // The safe line permits italic, bold, struck text and code spans inside a value.
    matches!(
        event,
        Event::Start(Tag::Emphasis | Tag::Strong | Tag::Strikethrough)
            | Event::End(TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough)
            | Event::Code(_)
    )
}

#[derive(Debug, PartialEq)]
struct Structure {
    events: Vec<Event<'static>>,
    definitions: Vec<(String, String, Option<String>)>,
}

fn structure(text: &str) -> Structure {
    let parser = parser(text);
    let mut definitions: Vec<_> = parser
        .reference_definitions()
        .iter()
        .map(|(name, def)| {
            (
                name.to_string(),
                def.dest.to_string(),
                def.title.as_ref().map(ToString::to_string),
            )
        })
        .collect();
    definitions.sort();
    let events = parser
        .filter(|event| !matches!(event, Event::Text(_)) && !inline_look(event))
        .map(Event::into_static)
        .collect();
    Structure {
        events,
        definitions,
    }
}

fn code_site(text: &str, at: usize) -> bool {
    let mut events = parser(text).into_offset_iter();
    events.any(|(event, span)| matches!(event, Event::Start(Tag::CodeBlock(_))) && span.start == at)
        && matches!(events.next(), Some((Event::Text(text), _)) if text.as_ref() == "x\n")
        && matches!(events.next(), Some((Event::End(TagEnd::CodeBlock), _)))
}

#[test]
fn code_placement_matches_markdown() {
    let mut cases: Vec<String> = [
        "<script>\n",
        "<pre\n",
        "<style >\n",
        "<textarea class=x>\n",
        "<pre/>\n",
        "<PRE>\n</pre>\n",
        "<scripture> in text\n",
        "<!--\n",
        "<!-- done -->\n",
        "<?php\n",
        "<?php ?>\n",
        "<!A\n",
        "<!a\n",
        "<!DOCTYPE html>\n",
        "<!5\n",
        "<![CDATA[\n",
        "<![CDATA[done]]>\n",
        "<![cdata[\n",
        "<div>\n```\n",
        "<DIV class=x>\n\n",
        "<diversion> in text\n```\n",
        "<custom attr='a b'>\n```\n",
        "</custom>\n\n",
        "<custom/>\n```\n",
        "<custom attr=>\n```\n",
        "<custom> inline\n```\n",
        "Text\n<custom>\n```\n",
        "# Heading\n<custom>\n```\n",
        "Text\n---\n<custom>\n```\n",
        "<https://example.org>: text\n```\n<?php\n```\n",
        "<person@example.org>\n```\n<?php\n```\n",
        "```bad`info\n<?php\n",
        "````\nx\n```\n",
        "~~~\nx\n~~~ text\n",
        "- list\n  ```\n  <?php\n  ```\n",
        "1. list\n   ~~~\n   <?php\n   ~~~\n",
        "- ```\n  <?php\n  ```\n",
        "- list\n  ```\n  <?php\n",
        "- list\n  <pre>\n",
        "> ```\n> <?php\n> ```\n",
        "> ~~~\n> <?php\n",
        "> <pre>\n",
        "- list\n  > ```\n  > <?php\n  > ```\n",
        "> - item\n>   <pre>\n",
        "- list\n  ```\n\n  <?php\n",
        "- list\n  <pre>\n\n",
        "Paragraph\n    <pre>\n",
        "```\nclosed\n```\n<custom>\n```\n",
        "```\n> ```\n",
        "```\n    ```\n",
        "<custom a b=c d=\"a > b\" e:x='x'>  \n```\n",
        "<custom attr=`x`>\n```\n",
        "</custom attr=x>\n```\n",
        "<search> text\n```\n",
        "<pre\x0c>\n",
        "<custom\x0bfoo>\n```\n",
        "[key]: /path\n<pre>\n",
        "| a |\n| - |\n| b |\n<custom>\n```\n",
        "- list\n```\n<?php\n```\n",
        "A paragraph\n2. Not a list\n   <pre>\n",
        "A paragraph\n- item\n  <pre>\n",
        "- list\n- - -\n  <pre>\n",
        "- list\n  - another\n\n  <pre>\n",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    for mark in ["```", "~~~"] {
        for indent in ["", " ", "  ", "   ", "    ", "\t"] {
            let open = format!("{indent}{mark}php\n{indent}<?php\n");
            cases.push(format!("{open}{indent}{mark}\n"));
            cases.push(open);
        }
    }
    let mut state = SEED;
    for _ in 0..RANDOM {
        let mut prefix = String::new();
        for _ in 0..16 {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            prefix.push(b" \n\n<>!?`~abc/\t"[(state >> 32) as usize % 14] as char);
        }
        prefix.push('\n');
        cases.push(prefix);
    }

    let mut failures = Vec::new();
    for prefix in cases {
        let before = if prefix.ends_with("\n\n") {
            prefix.clone()
        } else {
            format!("{prefix}\n")
        };
        let suffix = "\nAfter\n";
        let plain = format!("{before}```\nx\n```\n{suffix}");
        let can_print = code_site(&plain, before.len());
        let vars = HashMap::from([("prefix".into(), mds::Value::String(prefix.clone()))]);
        match mds::compile_str_with("{{prefix}}{{code('x')}}\n\nAfter\n", None, Some(vars)) {
            Ok(result) => {
                let output = result.into_markdown().unwrap();
                if !can_print
                    || !code_site(&output, before.len())
                    || structure(&plain) != structure(&output)
                {
                    failures.push(format!("wrong pass: {prefix:?} gives {output:?}"));
                } else {
                    let mut without_code = structure(&output);
                    let at = without_code
                        .events
                        .iter()
                        .rposition(|event| matches!(event, Event::Start(Tag::CodeBlock(_))))
                        .unwrap();
                    without_code.events.drain(at..=at + 1);
                    let mut rest = structure(&before);
                    rest.events.extend(structure(suffix).events);
                    assert_eq!(without_code, rest, "{prefix:?}");
                }
            }
            Err(error) if can_print || !error.to_string().contains("outside of raw HTML") => {
                failures.push(format!("wrong refusal: {prefix:?}: {error}"));
            }
            Err(_) => {}
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn code_refuses_an_uncertain_standalone_tag_before_a_fence() {
    for first in ["> Quote", "- Item", "[key]: /path", "| a |\n| - |"] {
        let prefix = format!("{first}\n<custom>\n~~~\n~~~\n\n");
        let plain = format!("{prefix}```\nx\n```\n");
        assert!(code_site(&plain, prefix.len()), "{prefix:?}");
        let vars = HashMap::from([("prefix".into(), mds::Value::String(prefix))]);
        let error = mds::compile_str_with("{{prefix}}{{code('x')}}", None, Some(vars)).unwrap_err();
        assert!(error.to_string().contains("outside of raw HTML"));
    }
    let prefix = "> Quote\n\n<custom>\n~~~\n~~~\n\n";
    let vars = HashMap::from([("prefix".into(), mds::Value::String(prefix.into()))]);
    let output = mds::compile_str_with("{{prefix}}{{code('x')}}", None, Some(vars))
        .unwrap()
        .into_markdown()
        .unwrap();
    assert!(code_site(&output, prefix.len()));
}

#[test]
fn permitted_inline_looks_have_controls() {
    for (value, expected) in [
        ("a *b* c", "Emphasis"),
        ("a **b** c", "Strong"),
        ("a ~~b~~ c", "Strikethrough"),
        ("a `b` c", "Code"),
    ] {
        let at = file("inline look", "Text {{x}} end");
        let output = at.with(value, "x");
        assert!(
            parser(&output)
                .filter(inline_look)
                .any(|event| format!("{event:?}").contains(expected)),
            "{value:?}: {output:?}"
        );
        assert_eq!(structure(&output), structure(&at.with("x", "x")));
    }
}

const DEFINE: Position = file("define body", "@define f(p):\n{{p}}\n@end\n{{f(x)}}");
const MESSAGE: Position = Position {
    input: Input::Message,
    ..file("message answer", "@message user:\n{{ask.note}}\n@end")
};
const TASK: Position = file("task box", "- {{x}} text");
const ALERT: Position = file("alert box", "> {{x}}\n> text");
const IF: Position = file("if before table syntax", "@if x:\n{{x}}\n@end\n---|---");
const INCLUDE: Position = modules(
    "include with final line break",
    "@import \"./part.mds\" as part\n@include part\n---|---",
    &[("part.mds", "{{x}}\n")],
);
const INCLUDE_NO_LF: Position = modules(
    "include without final line break",
    "@import \"./part.mds\" as part\n@include part\n(path)",
    &[("part.mds", "{{x}}")],
);
const ADJACENT_INCLUDES: Position = modules(
    "adjacent includes",
    "@import \"./part.mds\" as a\n@import \"./other.mds\" as b\n@include a\n@include b",
    &[("part.mds", "{{x}}"), ("other.mds", "{{y}}")],
);
const EXTENDS_START: Position = modules(
    "base before block",
    "@extends \"./base.mds\"",
    &[("base.mds", "{{x}}({{y}})\n@block body:\nText.\n@end\n")],
);
const EXTENDS_BODY: Position = modules(
    "base block body",
    "@extends \"./base.mds\"",
    &[("base.mds", "Start.\n\n@block body:\n{{x}}\n@end\n---|---\n")],
);
const EXTENDS_END: Position = modules(
    "base after block",
    "@extends \"./base.mds\"",
    &[("base.mds", "@block body:\nText.\n@end\n\n{{x}}({{y}})")],
);
const DELIMITER: Position = file("table delimiter cells", "| A | B |\n| {{x}} | {{y}} |");
const HEADINGS: &[Position] = &[
    file("heading one value", "# Name {{x}}"),
    file("heading with a literal opening brace", "# Name {prefix {{x}}"),
    file("heading adjacent values", "# Name {{x}}{{y}}"),
    file("heading define", "@define f(a):\n{{a}}\n@end\n# Name {{f(x)}}"),
    file("heading define pair", "@define f(a,b):\n{{a}}{{b}}\n@end\n# Name {{f(x,y)}}"),
    file("heading nested define", "@define inner(a):\n{{a}}\n@end\n@define outer(a):\n{{inner(a)}}\n@end\n# Name {{outer(x)}}"),
    file("setext direct", "Title {{x}}\n==="),
    file("heading trimmed define", "@define f(a):\n\n{{a}}\n@end\n# Name {{f(x)}}"),
    file("heading closing marks", "# Name {{x}} ###"),
    file("setext adjacent values", "Title {{x}}{{y}}\n---"),
    file("setext define", "@define f(a):\n{{a}}\n@end\nTitle {{f(x)}}\n==="),
    file("setext after branch", "@if x:\nTitle {{x}}\n@end\n==="),
    modules("setext dash after include", "@import \"./part.mds\" as part\n@include part\n---", &[("part.mds", "Title {{x}}\n")]),
    modules("setext after imported prompt", "@import {prompt} from \"./part.mds\"\n{{prompt}}===", &[("part.mds", "Title {{x}}\n")]),
    modules("setext after include", "@import \"./part.mds\" as part\n@include part\n===", &[("part.mds", "Title {{x}}\n")]),
    modules("setext after base block", "@extends \"./base.mds\"", &[("base.mds", "@block title:\nTitle {{x}}\n@end\n===")]),
    Position { input: Input::Message, ..file("heading in message", "@message user:\n# Name {{ask.note}}\n@end") },
];

const POSITIONS: &[Position] = &[
    file("line start", "{{x}} tail"),
    file("line middle", "Text {{x}} tail"),
    file("line end", "Text {{x}}"),
    file("value alone", "{{x}}"),
    file("adjacent values", "{{x}}{{y}}"),
    file("values around a space", "{{x}} {{y}}"),
    file("ordered list", "1. {{x}} tail"),
    file("heading", "# Text {{x}}"),
    file("existing table", "| A | B |\n|---|---|\n| {{x}} | B |"),
    file("link label", "[text {{x}}](path)"),
    file("before underline", "{{x}}\n==="),
    file("after ruler", "---\n\n{{x}}"),
    file("before ruler", "{{x}}\n---"),
    file("before table syntax", "{{x}}\n---|---"),
    file("after table syntax", "a | b\n---|---\n{{x}}"),
    file("before link destination", "{{x}}(path)"),
    file("after parentheses", "(path){{x}}"),
    file("before definition text", "{{x}}\n: text"),
    file("after definition text", "Term\n: text {{x}}"),
    file("before reference", "{{x}}[ref]\n\n[ref]: path"),
    file("after reference", "[ref]{{x}}\n\n[ref]: path"),
    file("near reference definition", "{{x}}\n\n[ref]: path"),
    file("for body", "@for item in items:\n{{item}}\n@end\n---|---"),
    file(
        "repeated value",
        "@for pass in split(\"a,b\", \",\"):\n{{x}}\n@end",
    ),
    file(
        "repeated pair",
        "@for pass in split(\"a,b\", \",\"):\n{{x}}{{y}}\n@end",
    ),
    file("after list number", "{{x}}. Item"),
    file("before image target", "{{x}}[label](path)"),
    file("before line break", "Text {{x}}\nNext"),
    file(
        "template backslash",
        "@define slash():\n\\\n@end\n{{slash()}}{{x}}",
    ),
    file("template code span", "`{{x}}`"),
    Position {
        input: Input::Answer,
        ..file("answer", "{{ask.note}}")
    },
    Position {
        input: Input::Page,
        ..file("page field", "{{note.meta.title}}")
    },
    DEFINE,
    file(
        "held define result",
        "@define inner():\n{{x}}\n@end\n@define outer(p):\n{{p}}\n@end\n{{outer(inner())}}",
    ),
    modules(
        "imported prompt",
        "@import { prompt } from \"./part.mds\"\n{{prompt}}",
        &[("part.mds", "# Status\n\n{{x}}\n")],
    ),
    MESSAGE,
    TASK,
    ALERT,
    IF,
    INCLUDE,
    INCLUDE_NO_LF,
    ADJACENT_INCLUDES,
    EXTENDS_START,
    EXTENDS_BODY,
    EXTENDS_END,
    DELIMITER,
];

const VALUES: &[&str] = &[
    "# New",
    "###### New",
    "---",
    "***",
    "_ _ _",
    "===",
    ":-:",
    "--|--",
    "~~~info",
    "```info",
    "- Item",
    "+ Item",
    "* Item",
    "123456789. Item",
    "1) Item",
    ". Item",
    ") Item",
    "> quote",
    "[ref]: path",
    "[ref]",
    "[open",
    "[label](path)",
    "[label][ref]",
    "![alt](path)",
    "[[page]]",
    "[^note]",
    "[^note]: text",
    "[x]",
    "[X]",
    "[ ]",
    "[x] done",
    "[!NOTE]",
    "[!CAUTION]",
    "a | b",
    "|",
    "<em>text</em>",
    "<1@example.org>",
    "<5",
    "@example.org>",
    "(path)",
    ": text",
    "!",
    "1",
    "a  ",
    "{#name .class}",
    "{data-note=sample}",
    "{{}",
    "first {#id",
    " .class}",
    "x {#name}",
    "a `b` c",
    "*a*",
    "**a**",
    "~~a~~",
    "a\n\n# New\r\nb",
    "a\u{85}b\u{2028}c\u{2029}d",
    "\u{a0}# New",
    "\u{2003}# New",
    "\u{3000}# New",
    "\u{feff}# New",
    "\u{85}# New",
    "===\u{a0}",
    r"\<em>",
    r"\",
    r"a\",
    r"\[ref]",
    "[a] tail",
    "<tag>",
];

// Return the shortest mismatch found by removing characters one at a time.
fn shrink(at: Position, x: &str, y: &str, expected: &Structure) -> (String, String) {
    let mut values = [x.to_owned(), y.to_owned()];
    for _ in 0..x.chars().count() + y.chars().count() {
        let next = (0..if at.prints_pair() { 2 } else { 1 }).find_map(|i| {
            let value = &values[i];
            value.char_indices().find_map(|(start, ch)| {
                let mut candidate = value.clone();
                candidate.drain(start..start + ch.len_utf8());
                if candidate.trim().is_empty() || refused_by_data_file(&candidate) {
                    return None;
                }
                let (x, y) = if i == 0 {
                    (&candidate, &values[1])
                } else {
                    (&values[0], &candidate)
                };
                (structure(&at.with(x, y)) != *expected).then_some((i, candidate))
            })
        });
        let Some((i, candidate)) = next else { break };
        values[i] = candidate;
    }
    let [x, y] = values;
    (x, y)
}

fn assert_control(at: Position) {
    let output = at.with("first word", "second word");
    assert!(
        output.contains("first word"),
        "{}: first input did not reach the output",
        at.name
    );
    if at.prints_pair() {
        assert!(
            output.contains("second word"),
            "{}: second input did not reach the output",
            at.name
        );
    }
}

fn difference(want: &Structure, got: &Structure) -> String {
    if want.definitions != got.definitions {
        return format!(
            "definitions: {:?} -> {:?}",
            want.definitions, got.definitions
        );
    }
    let first = want
        .events
        .iter()
        .zip(&got.events)
        .position(|(a, b)| a != b)
        .unwrap_or_else(|| want.events.len().min(got.events.len()));
    format!(
        "event {first}: {:?} -> {:?}",
        want.events.get(first),
        got.events.get(first)
    )
}

fn check(at: Position, expected: &Structure, x: &str, y: &str, label: &str) -> bool {
    let got = structure(&at.with(x, y));
    if got == *expected {
        return true;
    }
    eprintln!(
        "RED {} / {label} / {x:?}, {y:?}: {}",
        at.name,
        difference(expected, &got)
    );
    false
}

#[test]
fn data_keeps_the_shape_of_named_boundaries() {
    let mut bad = 0;
    for (at, x, y) in [
        (EXTENDS_START, "[label]", "path"),
        (EXTENDS_END, "[label]", "path"),
        (EXTENDS_BODY, "a | b", "x"),
        (INCLUDE, "a | b", "x"),
        (INCLUDE_NO_LF, "[label]", "x"),
        (ADJACENT_INCLUDES, "[label]", "(path)"),
        (DEFINE, "\u{a0}# New", "x"),
        (MESSAGE, "\u{a0}# New", "x"),
        (DEFINE, "\u{3000}# New", "x"),
        (MESSAGE, "\u{3000}# New", "x"),
        (IF, "a | b", "x"),
        (TASK, "[x]", "x"),
        (ALERT, "[!NOTE]", "x"),
        (DELIMITER, "---", "---"),
        (
            file("quote call alert", "{{quote(x)}}"),
            "[!CAUTION]\ntext",
            "x\ntext",
        ),
        (
            file("split mail address", "{{x}}{{y}}"),
            "<5",
            "@example.org>",
        ),
        (
            file(
                "space before heading in define",
                "@define f(a,b):\n{{a}}{{b}}\n@end\n{{f(x,y)}}",
            ),
            "\u{a0}",
            "# New",
        ),
        (
            file("space after heading underline", "Title\n{{x}}"),
            "===\u{a0}",
            "x",
        ),
    ] {
        assert_control(at);
        let control = if at.name == "quote call alert" {
            "x\nx"
        } else {
            "x"
        };
        bad += usize::from(!check(
            at,
            &structure(&at.with(control, "x")),
            x,
            y,
            "named",
        ));
    }
    assert_eq!(bad, 0, "named inputs changed the structure");
}

fn random_value(state: &mut u64, input: Input) -> String {
    fn next(state: &mut u64) -> usize {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        (*state >> 32) as usize
    }
    let alphabet: Vec<char> =
        "!#-+*.):=_~|`<>&[](){}\\abcxyz\"@0 \t\r\n\u{a0}\u{2003}\u{3000}\u{feff}\u{85}"
            .chars()
            .collect();
    let mut value: String = (0..1 + next(state) % 24)
        .map(|_| alphabet[next(state) % alphabet.len()])
        .map(|ch| match ch {
            '\t' | '\n' if matches!(input, Input::Answer | Input::Message) => 'x',
            '\r' | '\u{feff}' | '\u{85}' => '\u{a0}',
            _ => ch,
        })
        .collect();
    if value.chars().all(char::is_whitespace) {
        value.push('a');
    }
    value
}

// Some generated marks cannot enter a JSON data binding.
fn refused_by_data_file(value: &str) -> bool {
    value.contains(['\u{85}', '\u{2028}', '\u{2029}', '\u{feff}'])
        || value.split("\r\n").any(|piece| piece.contains('\r'))
}

fn assert_data_refusal(at: Position, value: &str) {
    let error = at.render(value, "x").unwrap_err().serialize();
    assert_eq!(error.code, "mds::data", "{}: {value:?}", at.name);
    assert!(error.message.contains("forbidden character"));
}

fn refused(at: Position, value: &str) -> bool {
    (matches!(at.input, Input::Answer | Input::Message) && value.contains(['\t', '\n']))
        || refused_by_data_file(value)
}

#[test]
fn data_keeps_the_shape_of_the_page() {
    let mut bad = 0;
    for &at in POSITIONS.iter().chain(HEADINGS) {
        assert_control(at);
        let pair = at.prints_pair();
        let ys = if pair { VALUES } else { &["x"] };
        let expected = structure(&at.with("x", "x"));
        let mut printed = 0;
        for &x in VALUES {
            if refused(at, x) {
                if matches!(at.input, Input::File) {
                    assert_data_refusal(at, x);
                }
                continue;
            }
            for &y in ys.iter().filter(|y| !refused(at, y)) {
                // A shortcut may use the definition that the template wrote.
                let shortcut = (at.name == "near reference definition" && x == "[ref]")
                    .then(|| structure("[ref]\n\n[ref]: path"));
                let expected = shortcut.as_ref().unwrap_or(&expected);
                if structure(&at.with(x, y)) != *expected {
                    if printed < 12 {
                        check(at, expected, x, y, "corpus");
                        printed += 1;
                    }
                    bad += 1;
                }
            }
        }
        let mut state = SEED;
        let mut printed = 0;
        for _ in 0..RANDOM {
            let x = random_value(&mut state, at.input);
            let y = if pair {
                random_value(&mut state, at.input)
            } else {
                String::from("x")
            };
            if structure(&at.with(&x, &y)) != expected {
                if printed < 6 {
                    let (small_x, small_y) = shrink(at, &x, &y, &expected);
                    check(
                        at,
                        &expected,
                        &small_x,
                        &small_y,
                        &format!("seed {SEED:#x}, original ({x:?}, {y:?})"),
                    );
                    printed += 1;
                }
                bad += 1;
            }
        }
    }
    assert_eq!(bad, 0, "corpus or random inputs changed the structure");
}

#[test]
fn data_labels_can_refer_only_to_template_definitions() {
    let at = file(
        "template definitions",
        "Read {{x}}\n\n[ref]: path\n\n[^note]: Note text.",
    );
    let plain = structure(&at.with("x", "x"));
    assert_eq!(plain.definitions, [("ref".into(), "path".into(), None)]);
    let link = structure(&at.with("[ref]", "x"));
    assert!(link.events.iter().any(|event| matches!(event,
        Event::Start(Tag::Link { dest_url, .. }) if dest_url.as_ref() == "path")));
    let footnote = structure(&at.with("[^note]", "x"));
    assert!(footnote.events.iter().any(|event| matches!(event,
        Event::FootnoteReference(label) if label.as_ref() == "note")));
    assert_eq!(link.definitions, plain.definitions);
    assert_eq!(footnote.definitions, plain.definitions);
    let at = file(
        "data cannot supply a definition",
        "{{x}}\n\nRead [ref].\n\n[ref]: path",
    );
    let plain = structure(&at.with("x", "x"));
    let output = at.with("[ref]: other", "x");
    assert!(output.contains("other"));
    assert_eq!(structure(&output), plain);
}

#[test]
fn loop_boundaries_keep_heading_attributes_author_only() {
    for (body, control) in [
        (
            "@for pass in split(\"a,b\", \",\"):\n===\nTitle {{x}}\n@end",
            "===\nTitle text {#author}\n===\nTitle text\n",
        ),
        (
            "@for pass in split(\"a,b\", \",\"):\n---\nTitle {{x}}\n@end",
            "---\nTitle text {#author}\n---\nTitle text\n",
        ),
        (
            "@for pass in split(\"===,===\", \",\"):\n{{pass}}\nTitle {{x}}\n@end",
            "===\nTitle text {#author}\n===\nTitle text\n",
        ),
        (
            "@for a in split(\"item,\", \",\"):\n- {{a}}\n\nText {{x}}\n@end",
            "- item\n\nText text {#author}\n- \n\nText text\n",
        ),
        (
            "@for pass in split(\"a,b\", \",\"):\n- Label {{x}}\n  ===\n@end",
            "- Label text {#author}\n  ===\n- Label text\n  ===\n",
        ),
        (
            "@for pass in split(\"a,b\", \",\"):\n- Item\n\n    Text {{x}}\n    ===\n@end",
            "- Item\n\n    Text text {#author}\n    ===\n- Item\n\n    Text text\n    ===\n",
        ),
    ] {
        assert!(
            parser(control).any(|event| matches!(event,
            Event::Start(Tag::Heading { id: Some(id), .. }) if id.as_ref() == "author")),
            "{control}"
        );
        let at = file("loop heading", body);
        let output = at.with("text {#data}", "x");
        assert_eq!(output.matches("text ").count(), 2, "{output}");
        assert_eq!(
            structure(&output),
            structure(&at.with("text", "x")),
            "{body}"
        );
    }
}

#[test]
fn a_heading_close_brace_from_the_template_does_not_complete_a_data_attribute() {
    let at = file(
        "heading before an author close brace",
        "# Name {{x}}{{y}} tail{{trim(\"}\")}}",
    );
    assert!(
        parser("# Name {#author words tail}\n").any(|event| matches!(event,
        Event::Start(Tag::Heading { id: Some(id), .. }) if id.as_ref() == "author"))
    );
    let output = at.with("{#data ", "words");
    assert!(output.contains("words tail}"), "{output}");
    assert_eq!(structure(&output), structure(&at.with("text ", "words")));
}

#[test]
fn a_define_list_mark_can_join_the_callers_heading() {
    let at = file(
        "list mark in a define",
        "@define f():\n- {{x}}\n@end\nTitle {{f()}}\n===",
    );
    assert!(
        parser("Title - text {#author}\n===\n").any(|event| matches!(event,
        Event::Start(Tag::Heading { id: Some(id), .. }) if id.as_ref() == "author"))
    );
    let output = at.with("text {#data}", "x");
    assert!(output.contains("Title - text "), "{output}");
    assert_eq!(structure(&output), structure(&at.with("text", "x")));
}

#[test]
fn headings_do_not_take_attributes_from_data() {
    let mut bad = 0;
    // A quote deliberately preserves line breaks, unlike the random one-line cases.
    let quotes = [
        file("setext quote", "{{quote(x)}}\n> ==="),
        file("heading quote", "# Name {{quote(x)}}"),
        file(
            "setext between loop passes",
            "@for pass in split(\"a,b\", \",\"):\n---\nTitle {{x}}\n@end",
        ),
    ];
    for &at in HEADINGS.iter().chain(&quotes) {
        assert_control(at);
        let plain = structure(&at.with("x", "x"));
        assert!(plain
            .events
            .iter()
            .any(|event| matches!(event, Event::Start(Tag::Heading { .. }))));
        let (x, y) = if at.prints_pair() {
            ("first {#id", " .class}")
        } else {
            ("{data-note=sample}", "x")
        };
        bad += usize::from(!check(at, &plain, x, y, "heading attribute"));
    }
    assert_eq!(bad, 0, "data changed heading attributes");
}

#[test]
fn an_unknown_tail_can_leave_an_image_mark_before_a_template_link() {
    let at = modules(
        "include before link",
        "@import \"./part.mds\" as part\n@include part\n[label](path)",
        &[("part.mds", "{{x}}")],
    );
    let plain = structure(&at.with("x", "x"));
    assert!(plain.events.iter().any(|event| matches!(event,
        Event::Start(Tag::Link { dest_url, .. }) if dest_url.as_ref() == "path")));
    let data = structure(&at.with("!", "x"));
    assert!(data.events.iter().any(|event| matches!(event,
        Event::Start(Tag::Image { dest_url, .. }) if dest_url.as_ref() == "path")));
}
