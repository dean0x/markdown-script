//! Where a template uses its questions, from its source alone, for a reader that must
//! answer them. Nothing is evaluated, so no value and no answer is in a result.

use std::collections::{BTreeMap, BTreeSet};

use crate::ast::{Arg, Condition, Expr, Node};
use crate::data::decl::{parse_declarations, Source};
use crate::evaluator::budget::MemBudget;
use crate::lexer::Token;
use crate::limits::MAX_NESTING_DEPTH;
use crate::lint::facts::data_entry_offset;
use crate::MdsError;

/// The most uses of one question that are given.
const MAX_USES: usize = 5;
/// The most characters of a line or of a title.
const MAX_LINE_CHARS: usize = 200;
/// The name that errors of the parser give the source.
const FILE: &str = "<source>";

/// The title of a template and the lines that use each question.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AskOutline {
    /// The first heading of the template, as the source has it.
    pub title: Option<String>,
    /// By the name of each question that the template uses.
    pub uses: BTreeMap<String, AskUses>,
}

/// The uses of one question.
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AskUses {
    /// The first uses in the order of their lines: the line number, from 1, and the
    /// text of the line or the name of the data entry.
    pub lines: Vec<(u32, String)>,
    /// How many more uses there are.
    pub more: usize,
}

/// The title of the template `source` and where it uses each question.
///
/// # Errors
/// Returns an error if the source is too large or is no valid template.
pub fn ask_outline(source: &str) -> Result<AskOutline, MdsError> {
    crate::ModuleCache::check_source_size(source)?;
    let tokens = crate::lexer::tokenize(source, FILE)?;
    crate::resolver::charge_scan_tree(&tokens, source.len())?;
    let module = crate::parser::parse_with_ctx(&tokens, FILE, source)?;
    let mut found = Found::new(source);
    let mut mem = MemBudget::default();
    let (header, _) =
        crate::resolver::parse_frontmatter_mapping(module.frontmatter.as_ref(), &mut mem)?;
    if let Some(data) = header.as_ref().and_then(|header| header.get("data")) {
        for entry in parse_declarations(data, FILE, &mut mem)? {
            let Source::Url(request) = &entry.source else {
                continue;
            };
            let line = found.line_of(data_entry_offset(source, &entry.name));
            for path in &request.refs {
                if let Some((crate::ask::NAME, rest)) = path.split_once('.') {
                    let question = rest.split_once('.').map_or(rest, |(name, _)| name);
                    found.add(question, line, format!("data entry `{}`", entry.name));
                }
            }
        }
    }
    found.walk(&module.body, 0)?;
    Ok(AskOutline {
        title: title(&tokens, &found),
        uses: found.into_uses(),
    })
}

/// The uses that the walk of a template found, and the lines of its source.
struct Found<'a> {
    source: &'a str,
    /// The byte offset of each line.
    starts: Vec<usize>,
    /// By question, in the order of the lines.
    uses: BTreeMap<String, BTreeSet<(u32, String)>>,
}

impl<'a> Found<'a> {
    fn new(source: &'a str) -> Self {
        let ends = source.match_indices('\n').map(|(at, _)| at + 1);
        Self {
            source,
            starts: std::iter::once(0).chain(ends).collect(),
            uses: BTreeMap::new(),
        }
    }

    /// The number, from 1, of the line that holds `offset`.
    fn line_of(&self, offset: usize) -> u32 {
        let line = self.starts.partition_point(|start| *start <= offset);
        u32::try_from(line).unwrap_or(u32::MAX)
    }

    /// The line `line` without its end.
    fn line(&self, line: u32) -> &'a str {
        let start = self.starts.get((line as usize).saturating_sub(1));
        let rest = start.and_then(|start| self.source.get(*start..));
        rest.and_then(|rest| rest.lines().next())
            .unwrap_or_default()
    }

    fn add(&mut self, question: &str, line: u32, text: String) {
        let uses = self.uses.entry(question.to_owned()).or_default();
        uses.insert((line, cut(&text)));
    }

    /// Each question of `questions` is used in the line `line`.
    fn at(&mut self, questions: &BTreeSet<&str>, line: u32) {
        for question in questions {
            let text = self.line(line).trim().to_owned();
            self.add(question, line, text);
        }
    }

    /// The uses in the condition at `offset`: its line and the first line of text of
    /// `body` below it.
    fn condition(&mut self, questions: &BTreeSet<&str>, offset: usize, body: &[Node]) {
        if questions.is_empty() {
            return;
        }
        self.at(questions, self.line_of(offset));
        if let Some(line) = self.first_text(body, 0) {
            self.at(questions, line);
        }
    }

    /// The line of the first text of `nodes`.
    fn first_text(&self, nodes: &[Node], depth: usize) -> Option<u32> {
        if depth > MAX_NESTING_DEPTH {
            return None;
        }
        nodes.iter().find_map(|node| match node {
            Node::Text(text) => {
                let at = text.text.find(|c: char| !c.is_whitespace())?;
                let below = text.text[..at].matches('\n').count();
                let below = u32::try_from(below).unwrap_or(u32::MAX);
                Some(self.line_of(text.offset).saturating_add(below))
            }
            Node::Interpolation(interpolation) => Some(self.line_of(interpolation.offset)),
            Node::EscapedBrace { offset } => Some(self.line_of(*offset)),
            Node::If(block) => self.first_text(&block.then_body, depth + 1),
            Node::For(block) => self.first_text(&block.body, depth + 1),
            Node::Message(block) => self.first_text(&block.body, depth + 1),
            Node::Block(block) => self.first_text(&block.body, depth + 1),
            Node::Define(_) | Node::Import(_) | Node::Export(_) | Node::Include(_) => None,
        })
    }

    fn walk(&mut self, nodes: &'a [Node], depth: usize) -> Result<(), MdsError> {
        if depth > MAX_NESTING_DEPTH {
            return Err(MdsError::resource_limit(format!(
                "template nesting exceeds maximum depth of {MAX_NESTING_DEPTH}"
            )));
        }
        for node in nodes {
            let mut questions = BTreeSet::new();
            match node {
                Node::Interpolation(interpolation) => {
                    of_expr(&interpolation.expr, &mut questions);
                    self.at(&questions, self.line_of(interpolation.offset));
                }
                Node::If(block) => {
                    of_condition(&block.condition, &mut questions);
                    self.condition(&questions, block.offset, &block.then_body);
                    self.walk(&block.then_body, depth + 1)?;
                    for branch in &block.elseif_branches {
                        let mut questions = BTreeSet::new();
                        of_condition(&branch.condition, &mut questions);
                        self.condition(&questions, branch.offset, &branch.body);
                        self.walk(&branch.body, depth + 1)?;
                    }
                    if let Some(body) = &block.else_body {
                        self.walk(body, depth + 1)?;
                    }
                }
                Node::For(block) => {
                    of_expr(&block.iterable, &mut questions);
                    self.condition(&questions, block.offset, &block.body);
                    self.walk(&block.body, depth + 1)?;
                }
                Node::Message(block) => {
                    of_expr(&block.role, &mut questions);
                    self.at(&questions, self.line_of(block.offset));
                    self.walk(&block.body, depth + 1)?;
                }
                Node::Define(block) => self.walk(&block.body, depth + 1)?,
                Node::Block(block) => self.walk(&block.body, depth + 1)?,
                Node::Text(_)
                | Node::EscapedBrace { .. }
                | Node::Import(_)
                | Node::Export(_)
                | Node::Include(_) => {}
            }
        }
        Ok(())
    }

    fn into_uses(self) -> BTreeMap<String, AskUses> {
        let uses = self.uses.into_iter().map(|(question, found)| {
            let more = found.len().saturating_sub(MAX_USES);
            let lines = found.into_iter().take(MAX_USES).collect();
            (question, AskUses { lines, more })
        });
        uses.collect()
    }
}

/// The question of the path `object.fields`, when it is one of `ask`.
fn of_path<'a>(object: &str, fields: &'a [String], into: &mut BTreeSet<&'a str>) {
    if object == crate::ask::NAME {
        into.extend(fields.first().map(String::as_str));
    }
}

fn of_expr<'a>(expr: &'a Expr, into: &mut BTreeSet<&'a str>) {
    match expr {
        Expr::MemberAccess { object, fields } => of_path(object, fields, into),
        Expr::Call { args, .. } | Expr::QualifiedCall { args, .. } => of_args(args, into),
        Expr::Calc(first, rest) => {
            of_expr(first, into);
            for (_, operand) in rest {
                of_expr(operand, into);
            }
        }
        Expr::Var(_)
        | Expr::StringLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::BooleanLiteral(_)
        | Expr::NullLiteral => {}
    }
}

/// The parser limits how deep calls and conditions nest.
fn of_args<'a>(args: &'a [Arg], into: &mut BTreeSet<&'a str>) {
    for arg in args {
        match arg {
            Arg::MemberAccess { object, fields } => of_path(object, fields, into),
            Arg::Call { args, .. } => of_args(args, into),
            Arg::StringLiteral(_)
            | Arg::NumberLiteral(_)
            | Arg::BooleanLiteral(_)
            | Arg::NullLiteral
            | Arg::Var(_) => {}
        }
    }
}

fn of_condition<'a>(condition: &'a Condition, into: &mut BTreeSet<&'a str>) {
    match condition {
        Condition::Truthy(expr) | Condition::Not(expr) => of_expr(expr, into),
        Condition::Eq(left, right)
        | Condition::NotEq(left, right)
        | Condition::Order(_, left, right) => {
            of_expr(left, into);
            of_expr(right, into);
        }
        Condition::And(all) | Condition::Or(all) => {
            for one in all {
                of_condition(one, into);
            }
        }
    }
}

/// `text` with at most [`MAX_LINE_CHARS`] characters, and `...` when it was longer.
fn cut(text: &str) -> String {
    match text.char_indices().nth(MAX_LINE_CHARS) {
        None => text.to_owned(),
        Some((at, _)) => format!("{}...", &text[..at]),
    }
}

/// The text of a line that is a heading of Markdown.
fn heading(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(' ');
    if line.len() - rest.len() > 3 {
        return None;
    }
    let after = rest.trim_start_matches('#');
    let marks = rest.len() - after.len();
    if !(1..=6).contains(&marks) || !(after.is_empty() || after.starts_with([' ', '\t'])) {
        return None;
    }
    // A closing row of `#` is no part of the text.
    let text = after.trim();
    let open = text.trim_end_matches('#');
    let text = if open.is_empty() || open.ends_with([' ', '\t']) {
        open.trim_end()
    } else {
        text
    };
    (!text.is_empty()).then_some(text)
}

/// The first heading of the text of a template; code is no text.
fn title(tokens: &[Token], found: &Found<'_>) -> Option<String> {
    tokens.iter().find_map(|token| {
        let Token::Text(text, offset) = token else {
            return None;
        };
        let end = offset.saturating_add(text.len());
        let mut line = found.line_of(*offset);
        // Each pass takes the next line, and the text ends.
        while let Some(start) = found.starts.get((line as usize).saturating_sub(1)) {
            if *start >= end {
                break;
            }
            if *start >= *offset {
                if let Some(title) = heading(found.line(line)) {
                    return Some(cut(title));
                }
            }
            line += 1;
        }
        None
    })
}
