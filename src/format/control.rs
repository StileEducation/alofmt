//! Formatting for control flow: conditionals, loops, `case`, `begin`/`rescue`,
//! jumps, boolean operators, parentheses and the odd keywords.
//!
//! A one-statement `if`/`unless`/`while`/`until` is a group whose flat branch
//! is the modifier (or ternary) form and whose broken branch is the block
//! form; comments and multi-line children break the group, so the block form
//! falls out without special cases. The parent decides whether a converted
//! form needs parentheses (`x = (b if a)`) and whether an `if`/`else` may
//! become a ternary at all (never directly inside parentheses); there are no
//! parent pointers, so the analysis walk (see `analysis.rs`) records each
//! node's context through [`ContextWalk`].

use crate::doc::{COMMENT_PRIORITY, HARD, SOFT, SPACE};
use crate::format::calls;

/// Where a node sits relative to its parent.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Context {
    /// An entry of a statement list (a body, the program).
    Statement,
    /// The contents of a `ParenthesesNode`, possibly via its statement list.
    Paren,
    /// Anywhere else: an argument, an operand, an assigned value.
    Expression,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Statements,
    Parentheses,
    /// `x rescue y` expands to a `begin` block, so `x` is a statement.
    RescueModifier,
    Arguments,
    /// A paren-less call with exactly one argument.
    Command,
    Other,
}

pub struct State {
    contexts: rustc_hash::FxHashMap<(usize, usize), Context>,
    assignment_starts: Vec<usize>,
    node_count: usize,
    /// A flip-flop directly under an `if`/`unless` predicate prints `a .. b`;
    /// anywhere else (`while`, `elsif`, inside parentheses) it prints `a..b`.
    spaced_flip_flop: bool,
}

/// The context stack the analysis walk keeps: every node on the path from
/// the root, with the kinds the context rules ask about.
pub(super) struct ContextWalk {
    stack: Vec<(Kind, (usize, usize))>,
    contexts: rustc_hash::FxHashMap<(usize, usize), Context>,
    assignment_starts: Vec<usize>,
    node_count: usize,
}

impl ContextWalk {
    pub(super) fn new() -> Self {
        Self {
            stack: Vec::new(),
            contexts: rustc_hash::FxHashMap::default(),
            assignment_starts: Vec::new(),
            node_count: 0,
        }
    }

    pub(super) fn finish(mut self) -> State {
        self.assignment_starts.sort_unstable();
        self.assignment_starts.dedup();
        State {
            contexts: self.contexts,
            assignment_starts: self.assignment_starts,
            node_count: self.node_count,
            spaced_flip_flop: false,
        }
    }

    /// Enters a statically typed child, which the default visitor reaches
    /// without the enter and leave hooks, unless it is already the top of
    /// the stack; returns whether it was entered.
    pub(super) fn enter_typed(&mut self, node: &ruby_prism::Node<'_>) -> bool {
        let entered = self.stack.last() != Some(&(kind_of(node), span_of(node)));
        if entered {
            self.enter(node);
        }
        entered
    }

    pub(super) fn leave(&mut self) {
        self.stack.pop();
    }

    pub(super) fn enter(&mut self, node: &ruby_prism::Node<'_>) {
        self.node_count += 1;
        if is_assignment(node) {
            self.assignment_starts.push(node.location().start() as usize);
        }
        let kind = kind_of(node);
        let span = span_of(node);
        if matches!(
            node,
            ruby_prism::Node::IfNode { .. }
                | ruby_prism::Node::UnlessNode { .. }
                | ruby_prism::Node::WhileNode { .. }
                | ruby_prism::Node::UntilNode { .. }
        ) {
            let parent = self.stack.last().map(|(k, _)| *k);
            let grandparent = self.stack.len().checked_sub(2).map(|i| self.stack[i].0);
            let context = match (parent, grandparent) {
                (Some(Kind::Parentheses), _) | (Some(Kind::Statements), Some(Kind::Parentheses)) => Context::Paren,
                // The sole argument of a paren-less command breaks inside the
                // parentheses the command then gains: `foo(\n if ... end\n)`.
                (Some(Kind::Arguments), Some(Kind::Command)) => Context::Paren,
                (Some(Kind::Statements | Kind::RescueModifier), _) => Context::Statement,
                _ => Context::Expression,
            };
            self.contexts.insert(span, context);
        }
        self.stack.push((kind, span));
    }
}

fn kind_of(node: &ruby_prism::Node<'_>) -> Kind {
    match node {
        ruby_prism::Node::StatementsNode { .. } => Kind::Statements,
        ruby_prism::Node::ParenthesesNode { .. } => Kind::Parentheses,
        ruby_prism::Node::RescueModifierNode { .. } => Kind::RescueModifier,
        ruby_prism::Node::ArgumentsNode { .. } => Kind::Arguments,
        ruby_prism::Node::CallNode { .. }
            if node.as_call_node().is_some_and(|call| {
                call.opening_loc().is_none()
                    && call
                        .arguments()
                        .is_some_and(|arguments| arguments.arguments().len() == 1)
            }) =>
        {
            Kind::Command
        }
        _ => Kind::Other,
    }
}

pub(super) fn span_of(node: &ruby_prism::Node<'_>) -> (usize, usize) {
    let loc = node.location();
    (loc.start() as usize, loc.end() as usize)
}

impl State {
    pub(super) fn node_count(&self) -> usize {
        self.node_count
    }
}

fn context_of(f: &crate::format::Formatter<'_>, node: &ruby_prism::Node<'_>) -> Context {
    *f.control
        .contexts
        .get(&span_of(node))
        .unwrap_or_else(|| panic!("no context recorded for node at {:?}", span_of(node)))
}

/// Prints a predicate `align` columns in from the keyword's column.
fn predicate(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::Node<'_>, align: usize, spaced_flip_flop: bool) {
    let previous = std::mem::replace(&mut f.control.spaced_flip_flop, spaced_flip_flop);
    calls::in_predicate(f, |f| {
        if align == 0 {
            f.node(node);
        } else {
            f.align(align, |f| f.node(node));
        }
    });
    f.control.spaced_flip_flop = previous;
}

/// The single statement of a body that has no comments of its own, which is
/// what the modifier and ternary forms can carry.
fn single_statement<'pr>(
    f: &crate::format::Formatter<'_>,
    statements: &Option<ruby_prism::StatementsNode<'pr>>,
    parent: &ruby_prism::Node<'_>,
) -> Option<ruby_prism::Node<'pr>> {
    let statements = statements.as_ref()?;
    if statements.body().len() != 1 || f.has_dangling_body(statements) || f.has_dangling(parent) {
        return None;
    }
    statements.body().iter().next()
}

/// A fresh handle on a statement list, which Prism does not let us clone.
fn refetch<'pr>(statements: &Option<ruby_prism::StatementsNode<'pr>>) -> Option<ruby_prism::StatementsNode<'pr>> {
    statements
        .as_ref()
        .map(|s| s.as_node().as_statements_node().expect("kind"))
}

fn parenthesized(
    f: &mut crate::format::Formatter<'_>,
    needed: bool,
    inner: impl FnOnce(&mut crate::format::Formatter<'_>),
) {
    if needed {
        f.b.text("(");
    }
    inner(f);
    if needed {
        f.b.text(")");
    }
}

pub(super) fn is_assignment(node: &ruby_prism::Node<'_>) -> bool {
    match node {
        ruby_prism::Node::LocalVariableWriteNode { .. }
        | ruby_prism::Node::LocalVariableOperatorWriteNode { .. }
        | ruby_prism::Node::LocalVariableAndWriteNode { .. }
        | ruby_prism::Node::LocalVariableOrWriteNode { .. }
        | ruby_prism::Node::InstanceVariableWriteNode { .. }
        | ruby_prism::Node::InstanceVariableOperatorWriteNode { .. }
        | ruby_prism::Node::InstanceVariableAndWriteNode { .. }
        | ruby_prism::Node::InstanceVariableOrWriteNode { .. }
        | ruby_prism::Node::ClassVariableWriteNode { .. }
        | ruby_prism::Node::ClassVariableOperatorWriteNode { .. }
        | ruby_prism::Node::ClassVariableAndWriteNode { .. }
        | ruby_prism::Node::ClassVariableOrWriteNode { .. }
        | ruby_prism::Node::GlobalVariableWriteNode { .. }
        | ruby_prism::Node::GlobalVariableOperatorWriteNode { .. }
        | ruby_prism::Node::GlobalVariableAndWriteNode { .. }
        | ruby_prism::Node::GlobalVariableOrWriteNode { .. }
        | ruby_prism::Node::ConstantWriteNode { .. }
        | ruby_prism::Node::ConstantOperatorWriteNode { .. }
        | ruby_prism::Node::ConstantAndWriteNode { .. }
        | ruby_prism::Node::ConstantOrWriteNode { .. }
        | ruby_prism::Node::ConstantPathWriteNode { .. }
        | ruby_prism::Node::ConstantPathOperatorWriteNode { .. }
        | ruby_prism::Node::ConstantPathAndWriteNode { .. }
        | ruby_prism::Node::ConstantPathOrWriteNode { .. }
        | ruby_prism::Node::CallOperatorWriteNode { .. }
        | ruby_prism::Node::CallAndWriteNode { .. }
        | ruby_prism::Node::CallOrWriteNode { .. }
        | ruby_prism::Node::IndexOperatorWriteNode { .. }
        | ruby_prism::Node::IndexAndWriteNode { .. }
        | ruby_prism::Node::IndexOrWriteNode { .. }
        | ruby_prism::Node::MultiWriteNode { .. } => true,
        ruby_prism::Node::CallNode { .. } => {
            let call = node.as_call_node().expect("kind");
            call.is_attribute_write() || call.name().as_slice() == b"[]="
        }
        _ => false,
    }
}

/// An assignment anywhere in a predicate keeps the statement in block form.
fn contains_assignment(f: &crate::format::Formatter<'_>, node: &ruby_prism::Node<'_>) -> bool {
    let location = node.location();
    let first = f
        .control
        .assignment_starts
        .partition_point(|&start| start < location.start() as usize);
    f.control
        .assignment_starts
        .get(first)
        .is_some_and(|&start| start < location.end() as usize)
}

enum CallShape {
    Command,
    Binary,
    Not,
    Other,
}

fn call_shape(f: &crate::format::Formatter<'_>, call: &ruby_prism::CallNode<'_>) -> CallShape {
    let shape = calls::shape(f, call);
    if matches!(shape, calls::Shape::Unary)
        && call
            .message_loc()
            .is_some_and(|location| &f.source[location.start() as usize..location.end() as usize] == b"not")
    {
        return CallShape::Not;
    }
    match shape {
        calls::Shape::Binary => CallShape::Binary,
        _ if calls::is_command(f, call) => CallShape::Command,
        _ => CallShape::Other,
    }
}

/// Whether `if p ... else ... end` may print as `p ? a : b`: the predicate
/// must bind tighter than `?`.
fn ternary_predicate_ok(f: &crate::format::Formatter<'_>, node: &ruby_prism::Node<'_>) -> bool {
    if is_assignment(node) {
        return false;
    }
    match node {
        // Ruby does not parse a bare pattern predicate in `a in b ? c : d`.
        ruby_prism::Node::AndNode { .. }
        | ruby_prism::Node::OrNode { .. }
        | ruby_prism::Node::RescueModifierNode { .. }
        | ruby_prism::Node::MatchPredicateNode { .. }
        | ruby_prism::Node::MatchRequiredNode { .. } => false,
        ruby_prism::Node::CallNode { .. } => {
            matches!(call_shape(f, &node.as_call_node().expect("kind")), CallShape::Other)
        }
        _ => true,
    }
}

/// The expressions that survive as a ternary branch: no keywords, no
/// assignments, no paren-less arguments.
fn ternary_branch_ok(f: &crate::format::Formatter<'_>, node: &ruby_prism::Node<'_>) -> bool {
    if f.contains_heredoc(node) {
        return false;
    }
    match node {
        ruby_prism::Node::CallNode { .. } => {
            let call = node.as_call_node().expect("kind");
            !is_assignment(node) && !matches!(call_shape(f, &call), CallShape::Command)
        }
        ruby_prism::Node::AndNode { .. } => f.slice(&node.as_and_node().expect("kind").operator_loc()) == "&&",
        ruby_prism::Node::OrNode { .. } => f.slice(&node.as_or_node().expect("kind").operator_loc()) == "||",
        ruby_prism::Node::IntegerNode { .. }
        | ruby_prism::Node::FloatNode { .. }
        | ruby_prism::Node::RationalNode { .. }
        | ruby_prism::Node::ImaginaryNode { .. }
        | ruby_prism::Node::StringNode { .. }
        | ruby_prism::Node::InterpolatedStringNode { .. }
        | ruby_prism::Node::XStringNode { .. }
        | ruby_prism::Node::InterpolatedXStringNode { .. }
        | ruby_prism::Node::SymbolNode { .. }
        | ruby_prism::Node::InterpolatedSymbolNode { .. }
        | ruby_prism::Node::RegularExpressionNode { .. }
        | ruby_prism::Node::InterpolatedRegularExpressionNode { .. }
        | ruby_prism::Node::ArrayNode { .. }
        | ruby_prism::Node::HashNode { .. }
        | ruby_prism::Node::RangeNode { .. }
        | ruby_prism::Node::NilNode { .. }
        | ruby_prism::Node::TrueNode { .. }
        | ruby_prism::Node::FalseNode { .. }
        | ruby_prism::Node::SelfNode { .. }
        | ruby_prism::Node::SourceFileNode { .. }
        | ruby_prism::Node::SourceLineNode { .. }
        | ruby_prism::Node::SourceEncodingNode { .. }
        | ruby_prism::Node::LocalVariableReadNode { .. }
        | ruby_prism::Node::InstanceVariableReadNode { .. }
        | ruby_prism::Node::ClassVariableReadNode { .. }
        | ruby_prism::Node::GlobalVariableReadNode { .. }
        | ruby_prism::Node::ConstantReadNode { .. }
        | ruby_prism::Node::ConstantPathNode { .. }
        | ruby_prism::Node::BackReferenceReadNode { .. }
        | ruby_prism::Node::NumberedReferenceReadNode { .. }
        | ruby_prism::Node::ItLocalVariableReadNode { .. }
        | ruby_prism::Node::ParenthesesNode { .. } => true,
        _ => false,
    }
}

/// A branch that keeps a too-wide ternary a ternary, broken after `?` and
/// `:`, instead of expanding it to `if`/`else`: a bare nested ternary, an
/// assignment or a lambda.
fn ternary_only(node: &ruby_prism::Node<'_>) -> bool {
    match node {
        ruby_prism::Node::IfNode { .. } => node.as_if_node().expect("kind").if_keyword_loc().is_none(),
        ruby_prism::Node::LambdaNode { .. } => true,
        _ => is_assignment(node),
    }
}

/// A ternary branch; `not x` needs its parentheses there.
fn ternary_branch(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::Node<'_>) {
    if let Some(call) = node.as_call_node()
        && matches!(call_shape(f, &call), CallShape::Not)
        && call.opening_loc().is_none()
    {
        f.b.text("not(");
        f.node(&call.receiver().expect("not has a receiver"));
        f.b.text(")");
        return;
    }
    f.node(node);
}

/// Whether `if p; s; end` may print as `s if p`. A conditional written as
/// a modifier stays one whatever its body; a block form keeps a body that is
/// itself a conditional.
fn modifier_ok(
    f: &crate::format::Formatter<'_>,
    form: SourceForm,
    predicate: &ruby_prism::Node<'_>,
    statement: &ruby_prism::Node<'_>,
) -> bool {
    (form == SourceForm::Modifier
        || !matches!(
            statement,
            ruby_prism::Node::IfNode { .. } | ruby_prism::Node::UnlessNode { .. }
        ))
        && !contains_assignment(f, predicate)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceForm {
    Block,
    Modifier,
    Ternary,
}

/// Everything shared by `if` and `unless`.
struct Conditional<'pr> {
    node: ruby_prism::Node<'pr>,
    keyword: &'static str,
    predicate: ruby_prism::Node<'pr>,
    statements: Option<ruby_prism::StatementsNode<'pr>>,
    /// An `ElseNode`, or the `elsif` `IfNode`.
    subsequent: Option<ruby_prism::Node<'pr>>,
    form: SourceForm,
}

const IF_ALIGN: usize = "if ".len();
const UNLESS_ALIGN: usize = "unless ".len();
const ELSIF_ALIGN: usize = "elsif ".len();

pub fn if_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::IfNode<'_>) {
    if let Some(loc) = node.if_keyword_loc()
        && f.slice(&loc) == "elsif"
    {
        elsif_clause(f, node);
        return;
    }
    let form = if node.if_keyword_loc().is_none() {
        SourceForm::Ternary
    } else if node.end_keyword_loc().is_none() {
        SourceForm::Modifier
    } else {
        SourceForm::Block
    };
    conditional(
        f,
        Conditional {
            node: node.as_node(),
            keyword: "if",
            predicate: node.predicate(),
            statements: node.statements(),
            subsequent: node.subsequent(),
            form,
        },
    );
}

pub fn unless_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::UnlessNode<'_>) {
    let form = if node.end_keyword_loc().is_none() {
        SourceForm::Modifier
    } else {
        SourceForm::Block
    };
    conditional(
        f,
        Conditional {
            node: node.as_node(),
            keyword: "unless",
            predicate: node.predicate(),
            statements: node.statements(),
            subsequent: node.else_clause().map(|e| e.as_node()),
            form,
        },
    );
}

fn conditional(f: &mut crate::format::Formatter<'_>, c: Conditional<'_>) {
    let context = context_of(f, &c.node);
    let needs_parens = context == Context::Expression;
    let statement = single_statement(f, &c.statements, &c.node);
    let else_clause = c.subsequent.as_ref().and_then(ruby_prism::Node::as_else_node);
    let else_statement = else_clause
        .as_ref()
        .and_then(|e| single_statement(f, &e.statements(), &e.as_node()));

    if c.form == SourceForm::Ternary {
        // Only its own layout can be too wide: the branches are expressions.
        let (statement, else_statement) = (
            statement.expect("ternary has a branch"),
            else_statement.expect("ternary has an else branch"),
        );
        if ternary_only(&statement) || ternary_only(&else_statement) {
            f.group(|f| {
                predicate(f, &c.predicate, 0, true);
                f.b.text(" ?");
                f.indent(|f| {
                    f.b.line(SPACE);
                    ternary_branch(f, &statement);
                    f.b.text(" :");
                    f.b.line(SPACE);
                    ternary_branch(f, &else_statement);
                });
            });
            return;
        }
        f.group(|f| {
            f.if_break(
                |f| {
                    if needs_parens {
                        f.b.text("(");
                        f.indent(|f| {
                            f.b.line(SPACE);
                            block_form(f, &c, Some(&statement), Some(&else_statement));
                        });
                        f.b.line(SPACE);
                        f.b.text(")");
                    } else {
                        block_form(f, &c, Some(&statement), Some(&else_statement));
                    }
                },
                |f| ternary(f, &c, &statement, &else_statement, false),
            );
        });
        return;
    }

    match (&c.subsequent, &statement) {
        // A modifier whose statement assigns anywhere stays one whatever its
        // width: the statement lays out its own breaks and the predicate follows.
        (None, Some(statement)) if c.form == SourceForm::Modifier && contains_assignment(f, statement) => {
            modifier_form(f, c.keyword, statement, &c.predicate, needs_parens, true);
        }
        (None, Some(statement)) if modifier_ok(f, c.form, &c.predicate, statement) => {
            f.group(|f| {
                f.if_break(
                    |f| block_form(f, &c, Some(statement), None),
                    |f| modifier_form(f, c.keyword, statement, &c.predicate, needs_parens, true),
                );
            });
        }
        (Some(_), Some(statement))
            if else_clause
                .as_ref()
                .is_some_and(|e| !f.has_header_comments(&e.as_node()))
                && context != Context::Paren
                && else_statement
                    .as_ref()
                    .is_some_and(|e| ternary_branch_ok(f, statement) && ternary_branch_ok(f, e))
                && ternary_predicate_ok(f, &c.predicate) =>
        {
            let else_statement = else_statement.as_ref().expect("checked above");
            f.group(|f| {
                f.if_break(
                    |f| block_form(f, &c, Some(statement), Some(else_statement)),
                    |f| ternary(f, &c, statement, else_statement, needs_parens),
                );
            });
        }
        _ => block_form(f, &c, None, None),
    }
}

/// `s if p`.
fn modifier_form(
    f: &mut crate::format::Formatter<'_>,
    keyword: &'static str,
    statement: &ruby_prism::Node<'_>,
    predicate_node: &ruby_prism::Node<'_>,
    needs_parens: bool,
    spaced_flip_flop: bool,
) {
    parenthesized(f, needs_parens, |f| {
        f.node(statement);
        f.b.text(" ");
        f.b.text(keyword);
        f.b.text(" ");
        predicate(f, predicate_node, 0, spaced_flip_flop);
    });
}

/// `p ? a : b`, with the branches swapped for `unless`.
fn ternary(
    f: &mut crate::format::Formatter<'_>,
    c: &Conditional<'_>,
    statement: &ruby_prism::Node<'_>,
    else_statement: &ruby_prism::Node<'_>,
    needs_parens: bool,
) {
    let (first, second) = if c.keyword == "unless" {
        (else_statement, statement)
    } else {
        (statement, else_statement)
    };
    parenthesized(f, needs_parens, |f| {
        predicate(f, &c.predicate, 0, true);
        f.b.text(" ? ");
        ternary_branch(f, first);
        f.b.text(" : ");
        ternary_branch(f, second);
    });
}

/// The keyword form. With `statement` (and `else_statement`) given, the
/// bodies are those single statements and the newlines are soft, so the
/// enclosing group can still choose the flat form; otherwise the real bodies
/// print with forced newlines.
fn block_form(
    f: &mut crate::format::Formatter<'_>,
    c: &Conditional<'_>,
    statement: Option<&ruby_prism::Node<'_>>,
    else_statement: Option<&ruby_prism::Node<'_>>,
) {
    let soft = statement.is_some();
    let line = if soft { SPACE } else { HARD };
    let align = if c.keyword == "unless" { UNLESS_ALIGN } else { IF_ALIGN };
    f.b.text(c.keyword);
    f.b.text(" ");
    predicate(f, &c.predicate, align, true);
    match statement {
        Some(statement) => f.indent(|f| {
            f.b.line(SPACE);
            f.node(statement);
        }),
        None => f.body_of(refetch(&c.statements), &c.node),
    }
    if let Some(subsequent) = &c.subsequent {
        f.b.line(line);
        match else_statement {
            Some(else_statement) => {
                f.b.text("else");
                f.indent(|f| {
                    f.b.line(SPACE);
                    f.node(else_statement);
                });
            }
            None => f.node(subsequent),
        }
    }
    f.b.line(line);
    f.b.text("end");
}

fn elsif_clause(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::IfNode<'_>) {
    f.b.text("elsif ");
    // An `elsif` predicate is free to use `do`/`end`: nothing else can claim it.
    let previous = std::mem::replace(&mut f.control.spaced_flip_flop, false);
    f.align(ELSIF_ALIGN, |f| f.node(&node.predicate()));
    f.control.spaced_flip_flop = previous;
    f.body_of(node.statements(), &node.as_node());
    if let Some(subsequent) = node.subsequent() {
        f.b.line(HARD);
        f.node(&subsequent);
    }
}

pub fn else_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::ElseNode<'_>) {
    f.b.text("else");
    f.body_of(node.statements(), &node.as_node());
}

pub fn while_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::WhileNode<'_>) {
    let form = loop_form(node.is_begin_modifier(), node.end_keyword_loc().is_some());
    loop_node(f, &node.as_node(), "while", &node.predicate(), &node.statements(), form);
}

pub fn until_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::UntilNode<'_>) {
    let form = loop_form(node.is_begin_modifier(), node.end_keyword_loc().is_some());
    loop_node(f, &node.as_node(), "until", &node.predicate(), &node.statements(), form);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoopForm {
    Block,
    Modifier,
    /// `begin ... end while p`.
    BeginModifier,
}

fn loop_form(begin_modifier: bool, closed: bool) -> LoopForm {
    if begin_modifier {
        LoopForm::BeginModifier
    } else if closed {
        LoopForm::Block
    } else {
        LoopForm::Modifier
    }
}

const LOOP_ALIGN: usize = "while ".len();

fn loop_node(
    f: &mut crate::format::Formatter<'_>,
    node: &ruby_prism::Node<'_>,
    keyword: &'static str,
    predicate_node: &ruby_prism::Node<'_>,
    statements: &Option<ruby_prism::StatementsNode<'_>>,
    form: LoopForm,
) {
    if form == LoopForm::BeginModifier {
        // `begin ... end while p` runs the body first and always keeps its shape.
        let statements = statements.as_ref().expect("begin modifier has a body");
        let body: Vec<ruby_prism::Node<'_>> = statements.body().iter().collect();
        let [begin] = body.as_slice() else {
            panic!("begin modifier body is not a single begin block")
        };
        f.node(begin);
        f.b.text(" ");
        f.b.text(keyword);
        f.b.text(" ");
        predicate(f, predicate_node, 0, false);
        return;
    }
    let block = |f: &mut crate::format::Formatter<'_>, statement: Option<&ruby_prism::Node<'_>>| {
        f.b.text(keyword);
        f.b.text(" ");
        predicate(f, predicate_node, LOOP_ALIGN, false);
        match statement {
            Some(statement) => {
                f.indent(|f| {
                    f.b.line(SPACE);
                    f.node(statement);
                });
                f.b.line(SPACE);
            }
            None => {
                f.body_of(refetch(statements), node);
                f.b.line(HARD);
            }
        }
        f.b.text("end");
    };
    match single_statement(f, statements, node) {
        Some(statement) if form == LoopForm::Modifier && contains_assignment(f, &statement) => {
            let needs_parens = context_of(f, node) == Context::Expression;
            modifier_form(f, keyword, &statement, predicate_node, needs_parens, false);
        }
        Some(statement) if !contains_assignment(f, predicate_node) => {
            let needs_parens = context_of(f, node) == Context::Expression;
            f.group(|f| {
                f.if_break(
                    |f| block(f, Some(&statement)),
                    |f| modifier_form(f, keyword, &statement, predicate_node, needs_parens, false),
                );
            });
        }
        _ => block(f, None),
    }
}

pub fn for_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::ForNode<'_>) {
    f.b.text("for ");
    // `for a, b in c`: the targets fill the line and break without indent.
    f.group(|f| f.node(&node.index()));
    f.b.text(" in ");
    f.node(&node.collection());
    f.body_of(node.statements(), &node.as_node());
    f.b.line(HARD);
    f.b.text("end");
}

/// Own-line comments a clause-bearing node holds between its clauses, in
/// source order, split by the clause they precede.
fn comments_before(
    dangling: &[crate::comments::Comment],
    offset: usize,
    printed: &mut usize,
) -> Vec<crate::comments::Comment> {
    let mut out = Vec::new();
    while *printed < dangling.len() && dangling[*printed].start < offset {
        out.push(dangling[*printed]);
        *printed += 1;
    }
    out
}

/// Comments after a clause's body, indented like it; a blank line in the
/// source before any of them survives, as it would inside the body.
fn indented_comments(
    f: &mut crate::format::Formatter<'_>,
    comments: &[crate::comments::Comment],
    mut previous_end: usize,
) {
    if comments.is_empty() {
        return;
    }
    f.indent(|f| {
        for comment in comments {
            f.b.line(HARD);
            if f.line_of(comment.start) - f.line_of(previous_end) > 1 {
                f.b.line(HARD);
            }
            f.comment(comment);
            previous_end = comment.end;
        }
    });
}

pub fn case_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::CaseNode<'_>) {
    f.b.text("case");
    if let Some(predicate) = node.predicate() {
        f.b.text(" ");
        f.node(&predicate);
    }
    let dangling = f.dangling(&node.as_node());
    let mut printed = 0;
    let mut previous_end = None;
    let clauses: Vec<ruby_prism::Node<'_>> = node
        .conditions()
        .iter()
        .chain(node.else_clause().map(|e| e.as_node()))
        .collect();
    for clause in &clauses {
        let comments = comments_before(&dangling, clause.location().start() as usize, &mut printed);
        match previous_end {
            // Before the first `when` there is no body to belong to.
            None => {
                for comment in &comments {
                    f.b.line(HARD);
                    f.comment(comment);
                }
            }
            Some(previous_end) => indented_comments(f, &comments, previous_end),
        }
        previous_end = Some(clause.location().end() as usize);
        f.b.line(HARD);
        f.node(clause);
    }
    if let Some(previous_end) = previous_end {
        indented_comments(f, &dangling[printed..], previous_end);
    }
    f.b.line(HARD);
    f.b.text("end");
}

const WHEN_ALIGN: usize = "when ".len();

/// `when a, b, c`: as many conditions per line as fit, except that a comment
/// trailing the last one puts every condition on its own line.
pub fn when_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::WhenNode<'_>) {
    f.b.text("when ");
    let conditions: Vec<ruby_prism::Node<'_>> = node.conditions().iter().collect();
    let (last, rest) = conditions.split_last().expect("when has a condition");
    f.group(|f| {
        f.align(WHEN_ALIGN, |f| {
            f.b.push_target();
            f.node(last);
            let last_docs = f.b.pop_target();
            let commented = f.b.any(
                last_docs,
                |d| matches!(d, crate::doc::Doc::LineSuffix { priority, .. } if *priority == COMMENT_PRIORITY),
            );
            for condition in rest {
                f.node(condition);
                f.b.text(",");
                if commented {
                    f.b.line(HARD);
                } else {
                    f.group(|f| f.b.line(SPACE));
                }
            }
            f.b.append(last_docs);
        });
    });
    f.body_of(node.statements(), &node.as_node());
}

/// `begin`/`rescue`/`else`/`ensure`/`end`. Without the `begin` keyword this
/// is a block or method body: the statements print indented and the clause
/// keywords at the caller's column, and the caller prints `end`.
pub fn begin_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::BeginNode<'_>) {
    let explicit = node.begin_keyword_loc().is_some();
    let dangling = f.dangling(&node.as_node());
    let mut printed = 0;
    let rescue = node.rescue_clause();
    let else_clause = node.else_clause();
    let ensure = node.ensure_clause();
    let end_offset = node
        .end_keyword_loc()
        .map_or(node.location().end() as usize, |l| l.start() as usize);
    let first_clause = [
        rescue.as_ref().map(|r| r.location().start() as usize),
        else_clause.as_ref().map(|e| e.location().start() as usize),
        ensure.as_ref().map(|e| e.location().start() as usize),
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or(end_offset);

    if explicit {
        f.b.text("begin");
    }
    let body_comments = comments_before(&dangling, first_clause, &mut printed);
    let body_end = node
        .statements()
        .map_or(node.location().start() as usize, |s| s.location().end() as usize);
    match node.statements() {
        Some(statements) => {
            f.body(Some(statements));
            indented_comments(f, &body_comments, body_end);
        }
        None if !body_comments.is_empty() => indented_comments(f, &body_comments, body_end),
        None if !explicit => f.indent(|f| f.b.line(HARD)),
        None => {}
    }
    let mut previous_end = body_end;
    if let Some(rescue) = &rescue {
        f.b.line(HARD);
        f.node(&rescue.as_node());
        previous_end = rescue.location().end() as usize;
        let next = else_clause
            .as_ref()
            .map(|e| e.location().start() as usize)
            .or(ensure.as_ref().map(|e| e.location().start() as usize))
            .unwrap_or(end_offset);
        indented_comments(f, &comments_before(&dangling, next, &mut printed), previous_end);
    }
    if let Some(else_clause) = &else_clause {
        f.b.line(HARD);
        f.node(&else_clause.as_node());
        previous_end = else_clause.location().end() as usize;
        let next = ensure.as_ref().map_or(end_offset, |e| e.location().start() as usize);
        indented_comments(f, &comments_before(&dangling, next, &mut printed), previous_end);
    }
    if let Some(ensure) = &ensure {
        f.b.line(HARD);
        f.node(&ensure.as_node());
        previous_end = ensure.location().end() as usize;
    }
    indented_comments(f, &dangling[printed..], previous_end);
    if explicit {
        f.b.line(HARD);
        f.b.text("end");
    }
}

const RESCUE_ALIGN: usize = "rescue ".len();

pub fn rescue_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::RescueNode<'_>) {
    f.b.text("rescue");
    let exceptions: Vec<ruby_prism::Node<'_>> = node.exceptions().iter().collect();
    let reference = node.reference();
    if exceptions.is_empty() && reference.is_none() && f.options.explicit_standard_error {
        f.b.text(" StandardError");
    }
    if let Some((last, rest)) = exceptions.split_last() {
        // A comment trailing the last exception stays on the keyword line
        // instead of breaking the list, so it is printed outside the group.
        f.b.push_target();
        f.node(last);
        let docs = f.b.pop_target();
        let (comments, last_docs) = f.b.partition(
            docs,
            |d| matches!(d, crate::doc::Doc::LineSuffix { priority, .. } if *priority == COMMENT_PRIORITY),
        );
        f.b.text(" ");
        f.group(|f| {
            f.align(RESCUE_ALIGN, |f| {
                for exception in rest {
                    f.node(exception);
                    f.b.text(",");
                    f.b.line(SPACE);
                }
                f.b.append(last_docs);
            });
        });
        f.b.append(comments);
    }
    if let Some(reference) = reference {
        f.b.text(" => ");
        f.node(&reference);
    }
    f.body_of(node.statements(), &node.as_node());
    if let Some(subsequent) = node.subsequent() {
        f.b.line(HARD);
        f.node(&subsequent.as_node());
    }
}

pub fn ensure_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::EnsureNode<'_>) {
    f.b.text("ensure");
    f.body_of(node.statements(), &node.as_node());
}

/// `x rescue y` always expands to the block form.
pub fn rescue_modifier_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::RescueModifierNode<'_>) {
    f.b.text("begin");
    f.indent(|f| {
        f.b.line(HARD);
        f.node(&node.expression());
    });
    f.b.line(HARD);
    f.b.text("rescue");
    if f.options.explicit_standard_error {
        f.b.text(" StandardError");
    }
    f.indent(|f| {
        f.b.line(HARD);
        f.node(&node.rescue_expression());
    });
    f.b.line(HARD);
    f.b.text("end");
}

pub fn return_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::ReturnNode<'_>) {
    jump(f, "return", node.arguments());
}

pub fn break_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::BreakNode<'_>) {
    jump(f, "break", node.arguments());
}

pub fn next_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::NextNode<'_>) {
    jump(f, "next", node.arguments());
}

/// `return a` gains parentheses when it breaks; `return a, b` (or a literal
/// array of several elements) becomes a bracketed list without a trailing
/// comma.
fn jump(f: &mut crate::format::Formatter<'_>, keyword: &'static str, arguments: Option<ruby_prism::ArgumentsNode<'_>>) {
    f.b.text(keyword);
    let Some(arguments) = arguments else {
        return;
    };
    let arguments: Vec<ruby_prism::Node<'_>> = arguments.arguments().iter().collect();
    calls::with_source_keys(f, |f| jump_arguments(f, &arguments));
}

fn jump_arguments(f: &mut crate::format::Formatter<'_>, arguments: &[ruby_prism::Node<'_>]) {
    let bracketed = |f: &mut crate::format::Formatter<'_>, elements: &[ruby_prism::Node<'_>]| {
        f.group(|f| {
            f.if_break(|f| f.b.text(" ["), |f| f.b.text(" "));
            f.indent(|f| {
                f.b.line(SOFT);
                let mut first = true;
                for element in elements {
                    if !first {
                        f.b.text(",");
                        f.b.line(SPACE);
                    }
                    first = false;
                    f.node(element);
                }
            });
            f.b.line(SOFT);
            f.if_break(|f| f.b.text("]"), |_| {});
        });
    };
    match arguments {
        [single] if matches!(single, ruby_prism::Node::ParenthesesNode { .. }) => f.node(single),
        [single]
            if single
                .as_array_node()
                .is_some_and(|a| crate::format::calls::prints_bracketed(f, &a)) =>
        {
            let elements: Vec<ruby_prism::Node<'_>> = single.as_array_node().expect("kind").elements().iter().collect();
            if elements.len() >= 2 {
                bracketed(f, &elements);
            } else {
                f.b.text(" ");
                f.node(single);
            }
        }
        [single] => f.group(|f| {
            f.if_break(|f| f.b.text("("), |f| f.b.text(" "));
            f.indent(|f| {
                f.b.line(SOFT);
                f.node(single);
            });
            f.b.line(SOFT);
            f.if_break(|f| f.b.text(")"), |_| {});
        }),
        many => bracketed(f, many),
    }
}

pub fn redo_node(f: &mut crate::format::Formatter<'_>, _node: &ruby_prism::RedoNode<'_>) {
    f.b.text("redo");
}

pub fn retry_node(f: &mut crate::format::Formatter<'_>, _node: &ruby_prism::RetryNode<'_>) {
    f.b.text("retry");
}

/// `a && b`: the right operand breaks onto an indented line by itself, with
/// no group around the pair, so a chain fills each line before breaking.
fn boolean(
    f: &mut crate::format::Formatter<'_>,
    left: &ruby_prism::Node<'_>,
    operator: &ruby_prism::Location<'_>,
    right: &ruby_prism::Node<'_>,
) {
    f.node(left);
    f.b.text(" ");
    f.text_of(operator);
    f.group(|f| {
        f.indent(|f| {
            f.b.line(SPACE);
            f.node(right);
        })
    });
}

pub fn and_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::AndNode<'_>) {
    boolean(f, &node.left(), &node.operator_loc(), &node.right());
}

pub fn or_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::OrNode<'_>) {
    boolean(f, &node.left(), &node.operator_loc(), &node.right());
}

pub fn parentheses_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::ParenthesesNode<'_>) {
    let previous = std::mem::replace(&mut f.control.spaced_flip_flop, false);
    calls::outside_predicate(f, |f| parentheses_contents(f, node));
    f.control.spaced_flip_flop = previous;
}

fn parentheses_contents(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::ParenthesesNode<'_>) {
    match node.body() {
        None => {
            let dangling = f.dangling(&node.as_node());
            if dangling.is_empty() {
                f.b.text("()");
            } else {
                // Empty parentheses keep a blank line after body comments.
                f.b.text("(");
                f.indent(|f| {
                    for comment in &dangling {
                        f.b.line(HARD);
                        f.comment(comment);
                    }
                    f.b.line(HARD);
                });
                f.b.line(HARD);
                f.b.text(")");
            }
        }
        Some(body) => f.group(|f| {
            f.b.text("(");
            f.indent(|f| {
                f.b.line(SOFT);
                f.node(&body);
            });
            f.b.line(SOFT);
            f.b.text(")");
        }),
    }
}

pub fn flip_flop_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::FlipFlopNode<'_>) {
    let spaced = f.control.spaced_flip_flop;
    if let Some(left) = node.left() {
        f.node(&left);
        if spaced {
            f.b.text(" ");
        }
    }
    f.text_of(&node.operator_loc());
    if let Some(right) = node.right() {
        if spaced {
            f.b.text(" ");
        }
        f.node(&right);
    }
}

pub fn defined_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::DefinedNode<'_>) {
    f.b.text("defined?(");
    f.group(|f| {
        f.indent(|f| {
            f.b.line(SOFT);
            f.node(&node.value());
        });
        f.b.line(SOFT);
    });
    f.b.text(")");
}

fn execution_hook(
    f: &mut crate::format::Formatter<'_>,
    keyword: &'static str,
    statements: Option<ruby_prism::StatementsNode<'_>>,
    node: &ruby_prism::Node<'_>,
) {
    f.b.text(keyword);
    f.b.text(" {");
    f.group(|f| {
        f.indent(|f| {
            f.b.line(SPACE);
            match statements {
                Some(statements) => {
                    f.statements(&statements);
                }
                None => {
                    let dangling = f.dangling(node);
                    let mut first = true;
                    for comment in &dangling {
                        if !first {
                            f.b.line(HARD);
                        }
                        first = false;
                        f.comment(comment);
                    }
                    if !dangling.is_empty() {
                        f.b.break_parent();
                    }
                }
            }
        });
        f.b.line(SPACE);
        f.b.text("}");
    });
}

pub fn pre_execution_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::PreExecutionNode<'_>) {
    execution_hook(f, "BEGIN", node.statements(), &node.as_node());
}

pub fn post_execution_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::PostExecutionNode<'_>) {
    execution_hook(f, "END", node.statements(), &node.as_node());
}
