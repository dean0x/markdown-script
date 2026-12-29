//! Whether a page decides: a condition or a `@for` list of it reads data.
//!
//! The rule reads the text of each file that the compile parses, not the branches that
//! an evaluation takes. So a short circuit, a branch that is not taken and an empty
//! loop hide nothing. It follows names, not scopes: a loop variable takes the sources
//! of its iterable, and a parameter the sources of the arguments at its position. A
//! name that two files use is one name. Each such step can only add a mark.
//!
//! A define or a block that nothing renders is read too, because the rule does not
//! trace which ones render. Its condition on a data name marks the page. Its condition
//! on its own parameter does not: no call gives the parameter a value.

use std::collections::{HashMap, HashSet};

use crate::ast::{Arg, Condition, Expr, Node};
use crate::evaluator::budget::{MemBudget, Part};
use crate::evaluator::MAX_CALL_DEPTH;
use crate::MdsError;

/// A place that can hold data.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Slot {
    /// The text of a define call. A define can read data through its own scope or
    /// through the caller, so this holds data in each compile that has data.
    AnyDefine,
    Name(Box<str>),
    /// The argument of the call of a name at a position.
    Argument(Box<str>, usize),
    /// The value of the call of a name.
    Call(Box<str>),
}

impl Slot {
    fn name(name: &str) -> Self {
        Self::Name(name.into())
    }

    fn bytes(&self) -> usize {
        size_of::<Self>()
            + match self {
                Self::AnyDefine => 0,
                Self::Name(name) | Self::Argument(name, _) | Self::Call(name) => name.len(),
            }
    }
}

/// What the conditions and the `@for` lists of the parsed files read, and how values
/// move between names.
#[derive(Default)]
pub(crate) struct Conditions {
    /// From a place to each place that takes its value.
    flows: HashMap<Slot, HashSet<Slot>>,
    /// The places that a condition or a `@for` list reads.
    read: HashSet<Slot>,
    /// The names of the data entries, replaced ones too.
    data: HashSet<Box<str>>,
}

impl Conditions {
    /// The name of a data entry.
    pub(crate) fn data_name(&mut self, name: &str, mem: &mut MemBudget) -> Result<(), MdsError> {
        if !self.data.contains(name) {
            mem.charge(Part::Buffers, Some(2 * size_of::<Box<str>>() + name.len()))?;
            self.data.insert(name.into());
        }
        Ok(())
    }

    /// Read the body of one parsed file.
    pub(crate) fn read_body(&mut self, body: &[Node], mem: &mut MemBudget) -> Result<(), MdsError> {
        // The parser bounds the tree, and the walk keeps its own stack. A parameter
        // default is a literal, so it brings no data.
        let mut bodies: Vec<&[Node]> = vec![body];
        while let Some(nodes) = bodies.pop() {
            for node in nodes {
                match node {
                    Node::Interpolation(interpolation) => {
                        self.sources(&interpolation.expr, mem)?;
                    }
                    Node::If(block) => {
                        self.condition(&block.condition, mem)?;
                        bodies.push(&block.then_body);
                        for branch in &block.elseif_branches {
                            self.condition(&branch.condition, mem)?;
                            bodies.push(&branch.body);
                        }
                        bodies.extend(block.else_body.as_deref());
                    }
                    Node::For(block) => {
                        for source in self.sources(&block.iterable, mem)? {
                            // An empty list hides the text of the loop.
                            self.mark(source.clone(), mem)?;
                            if let Some(key) = &block.key_var {
                                self.flow(source.clone(), Slot::name(key), mem)?;
                            }
                            self.flow(source, Slot::name(&block.var), mem)?;
                        }
                        bodies.push(&block.body);
                    }
                    Node::Define(define) => {
                        let call = Slot::Call(define.name.as_str().into());
                        self.flow(Slot::AnyDefine, call, mem)?;
                        for (position, param) in define.params.iter().enumerate() {
                            let argument = Slot::Argument(define.name.as_str().into(), position);
                            self.flow(argument, Slot::name(&param.name), mem)?;
                        }
                        bodies.push(&define.body);
                    }
                    Node::Message(block) => {
                        self.sources(&block.role, mem)?;
                        bodies.push(&block.body);
                    }
                    Node::Block(block) => bodies.push(&block.body),
                    Node::Text(_)
                    | Node::EscapedBrace { .. }
                    | Node::Import(_)
                    | Node::Export(_)
                    | Node::Include(_) => {}
                }
            }
        }
        Ok(())
    }

    /// Whether a condition or a `@for` list reads a place that holds data.
    pub(crate) fn read_data(&self) -> bool {
        if self.data.is_empty() {
            return false;
        }
        // An imported prompt binds `prompt`, and it can hold data.
        let mut waiting: Vec<Slot> = self
            .data
            .iter()
            .map(|name| Slot::Name(name.clone()))
            .chain([Slot::AnyDefine, Slot::name("prompt")])
            .collect();
        let mut seen: HashSet<Slot> = waiting.iter().cloned().collect();
        // Each place is taken once.
        while let Some(slot) = waiting.pop() {
            if self.read.contains(&slot) {
                return true;
            }
            for next in self.flows.get(&slot).into_iter().flatten() {
                if seen.insert(next.clone()) {
                    waiting.push(next.clone());
                }
            }
        }
        false
    }

    fn flow(&mut self, from: Slot, to: Slot, mem: &mut MemBudget) -> Result<(), MdsError> {
        let bytes = 2 * (from.bytes() + to.bytes());
        if self.flows.entry(from).or_default().insert(to) {
            mem.charge(Part::Buffers, Some(bytes))?;
        }
        Ok(())
    }

    fn condition(&mut self, condition: &Condition, mem: &mut MemBudget) -> Result<(), MdsError> {
        // `&&` and `||` hold no deeper lists than one of each.
        let mut conditions = vec![condition];
        while let Some(condition) = conditions.pop() {
            let operands = match condition {
                Condition::Truthy(expr) | Condition::Not(expr) => [Some(expr), None],
                Condition::Eq(lhs, rhs)
                | Condition::NotEq(lhs, rhs)
                | Condition::Order(_, lhs, rhs) => [Some(lhs), Some(rhs)],
                Condition::And(operands) | Condition::Or(operands) => {
                    conditions.extend(operands);
                    continue;
                }
            };
            for expr in operands.into_iter().flatten() {
                for source in self.sources(expr, mem)? {
                    self.mark(source, mem)?;
                }
            }
        }
        Ok(())
    }

    /// Record that a condition or a `@for` list reads `source`.
    fn mark(&mut self, source: Slot, mem: &mut MemBudget) -> Result<(), MdsError> {
        let bytes = 2 * source.bytes();
        if self.read.insert(source) {
            mem.charge(Part::Buffers, Some(bytes))?;
        }
        Ok(())
    }

    /// The places that the value of `expr` comes from. Each call in it also records
    /// where its arguments go.
    fn sources(&mut self, expr: &Expr, mem: &mut MemBudget) -> Result<Vec<Slot>, MdsError> {
        let mut sources = Vec::new();
        let mut exprs = vec![expr];
        while let Some(expr) = exprs.pop() {
            match expr {
                Expr::Var(name) | Expr::MemberAccess { object: name, .. } => {
                    sources.push(Slot::name(name));
                }
                Expr::Call { name, args } | Expr::QualifiedCall { name, args, .. } => {
                    self.call(name, args, 0, &mut sources, mem)?;
                }
                Expr::Calc(first, rest) => {
                    exprs.push(first);
                    exprs.extend(rest.iter().map(|(_, operand)| operand));
                }
                Expr::StringLiteral(_)
                | Expr::NumberLiteral(_)
                | Expr::BooleanLiteral(_)
                | Expr::NullLiteral => {}
            }
        }
        Ok(sources)
    }

    /// Add the sources of the call of `name` to `sources`: its value and each argument,
    /// which a built-in or a define can give back.
    fn call(
        &mut self,
        name: &str,
        args: &[Arg],
        depth: usize,
        sources: &mut Vec<Slot>,
        mem: &mut MemBudget,
    ) -> Result<(), MdsError> {
        if depth > MAX_CALL_DEPTH {
            return Err(MdsError::recursion(format!(
                "argument expression depth exceeds {MAX_CALL_DEPTH}"
            )));
        }
        sources.push(Slot::Call(name.into()));
        for (position, arg) in args.iter().enumerate() {
            let start = sources.len();
            match arg {
                Arg::Var(name) | Arg::MemberAccess { object: name, .. } => {
                    sources.push(Slot::name(name));
                }
                Arg::Call { name, args } => self.call(name, args, depth + 1, sources, mem)?,
                Arg::StringLiteral(_)
                | Arg::NumberLiteral(_)
                | Arg::BooleanLiteral(_)
                | Arg::NullLiteral => {}
            }
            for source in &sources[start..] {
                let argument = Slot::Argument(name.into(), position);
                self.flow(source.clone(), argument, mem)?;
            }
        }
        Ok(())
    }
}
