use std::collections::HashMap;

use mds::{CompileOptions, VirtualFs};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use serde_json::json;

const HEAD: &str = "---\ndata: {x: ./x.json, y: ./y.json, items: ./items.json}\n---\n";
const SEED: u64 = 0xd4b8_dc2a_7cfe_9f31;
const RANDOM: usize = 128;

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
const POSITIONS: &[Position] = &[
    file("line start", "{{x}} tail"),
    file("line middle", "Text {{x}} tail"),
    file("line end", "Text {{x}}"),
    file("value alone", "{{x}}"),
    file("adjacent values", "{{x}}{{y}}"),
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
    "(path)",
    ": text",
    "!",
    "1",
    "a  ",
    "{#name .class}",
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
fn shrink(at: Position, value: &str, expected: &Structure) -> String {
    let mut value: Vec<char> = value.chars().collect();
    for _ in 0..value.len() {
        let next = (0..value.len()).find(|&i| {
            let candidate: String = value[..i].iter().chain(&value[i + 1..]).collect();
            let has_text = candidate.chars().any(|ch| !ch.is_whitespace());
            has_text
                && !refused_by_data_file(&candidate)
                && structure(&at.with(&candidate, "x")) != *expected
        });
        let Some(i) = next else { break };
        value.remove(i);
    }
    value.into_iter().collect()
}

fn assert_control(at: Position) {
    assert!(
        at.with("control word", "control word")
            .contains("control word"),
        "{}: input did not reach the output",
        at.name
    );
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

fn random_value(state: &mut u64) -> String {
    fn next(state: &mut u64) -> usize {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        (*state >> 32) as usize
    }
    let alphabet: Vec<char> =
        "!#-+*.):=_~|`<>&[](){}\\a0 \t\r\n\u{a0}\u{2003}\u{3000}\u{feff}\u{85}"
            .chars()
            .collect();
    let mut value: String = (0..1 + next(state) % 24)
        .map(|_| alphabet[next(state) % alphabet.len()])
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

#[test]
fn data_keeps_the_shape_of_the_page() {
    let mut bad = 0;
    let mut printed = 0;
    for &at in POSITIONS {
        assert_control(at);
        let expected = structure(&at.with("x", "x"));
        for &value in VALUES {
            if matches!(at.input, Input::Answer | Input::Message)
                && value
                    .chars()
                    .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}' | '\u{feff}'))
            {
                continue;
            }
            if refused_by_data_file(value) {
                if matches!(at.input, Input::File) {
                    assert_data_refusal(at, value);
                }
                continue;
            }
            if structure(&at.with(value, "x")) != expected {
                if printed < 145 {
                    check(at, &expected, value, "x", "corpus");
                    printed += 1;
                }
                bad += 1;
            }
        }
        if !matches!(at.input, Input::File) {
            continue;
        }
        let mut state = SEED;
        for _ in 0..RANDOM {
            let value = random_value(&mut state);
            if refused_by_data_file(&value) {
                assert_data_refusal(at, &value);
                continue;
            }
            if structure(&at.with(&value, "x")) != expected {
                if printed < 145 {
                    let small = shrink(at, &value, &expected);
                    check(
                        at,
                        &expected,
                        &small,
                        "x",
                        &format!("seed {SEED:#x}, original {value:?}"),
                    );
                    printed += 1;
                }
                bad += 1;
            }
        }
    }
    assert_eq!(bad, 0, "corpus or random inputs changed the structure");
}
