//! Formatting for calls: method calls and operators, argument lists, blocks,
//! hashes, arrays, `super` and `yield`.
//!
//! Indents here are levels and alignments are columns (see `doc.rs`); a
//! command call's continuation lines hang under its first argument, at the
//! column the printer reaches it.

use crate::doc::{HARD, SOFT, SPACE};
use crate::format::members::identifier_name;
use crate::format::{assign, strings};

/// Layout context inherited from enclosing nodes; lives on the [`Formatter`](crate::format::Formatter).
#[derive(Default)]
pub struct State {
    /// Set while printing the receiver and arguments of a paren-less command
    /// call, where a brace block must keep its braces: `do`/`end` there would
    /// bind to the command instead. Parentheses and block bodies clear it.
    in_command: bool,
    /// Set while printing the predicate of `if`/`unless`/`while`/`until`,
    /// where a block keeps its braces however it breaks: `do`/`end` there
    /// would read as the keyword's own body. Block bodies clear it.
    in_predicate: bool,
    /// Set while printing the arguments of `return`, whose braceless
    /// keyword hash keeps each key in its source form (`:a => b, c: d`).
    source_keys: bool,
    /// Whether the assocs of the hash being printed use the `key:` form.
    /// A hash uses labels only when every key can be one.
    labels: bool,
    /// Start offsets of statements directly inside a configured compact-chain
    /// block.
    compact_chain_statements: Vec<usize>,
}

fn in_command<R>(
    f: &mut crate::format::Formatter<'_>,
    inside: bool,
    build: impl FnOnce(&mut crate::format::Formatter<'_>) -> R,
) -> R {
    let previous = std::mem::replace(&mut f.calls.in_command, inside);
    let result = build(f);
    f.calls.in_command = previous;
    result
}

/// Prints a conditional's predicate (see [`State::in_predicate`]).
pub fn in_predicate(f: &mut crate::format::Formatter<'_>, build: impl FnOnce(&mut crate::format::Formatter<'_>)) {
    let previous = std::mem::replace(&mut f.calls.in_predicate, true);
    build(f);
    f.calls.in_predicate = previous;
}

/// Prints a parenthesised expression, where blocks are free again even
/// inside a predicate.
pub fn outside_predicate(f: &mut crate::format::Formatter<'_>, build: impl FnOnce(&mut crate::format::Formatter<'_>)) {
    let previous = std::mem::replace(&mut f.calls.in_predicate, false);
    build(f);
    f.calls.in_predicate = previous;
}

/// Prints the arguments of `return` (see [`State::source_keys`]).
pub fn with_source_keys(f: &mut crate::format::Formatter<'_>, build: impl FnOnce(&mut crate::format::Formatter<'_>)) {
    let previous = std::mem::replace(&mut f.calls.source_keys, true);
    build(f);
    f.calls.source_keys = previous;
}

/// A block body starts afresh: neither the enclosing command nor predicate
/// constrains the blocks inside it.
fn in_body<R>(f: &mut crate::format::Formatter<'_>, build: impl FnOnce(&mut crate::format::Formatter<'_>) -> R) -> R {
    let previous = (
        std::mem::replace(&mut f.calls.in_command, false),
        std::mem::replace(&mut f.calls.in_predicate, false),
    );
    let result = build(f);
    (f.calls.in_command, f.calls.in_predicate) = previous;
    result
}

pub fn arguments_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::ArgumentsNode<'_>) {
    argument_list(f, Some(node), None);
}

pub fn array_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::ArrayNode<'_>) {
    let Some(opening) = node.opening_loc() else {
        // Bare `1, 2` on the right of an assignment or `return` prints in the
        // caller's group: once that breaks, the elements go one per line.
        f.comma_separated(node.elements().iter());
        return;
    };
    let opening = f.slice(&opening);
    if opening.starts_with('%') {
        if f.options.percent_arrays == crate::options::PercentArrays::Avoid
            && let Some(words) = bracket_words(f, node, opening)
        {
            bracket_array(f, node, &words);
            return;
        }
        percent_array(f, node, opening);
        return;
    }
    if node.elements().is_empty() {
        empty_container(f, "[", "]", &node.as_node());
        return;
    }
    if f.options.percent_arrays == crate::options::PercentArrays::Prefer
        && let Some(kind) = percent_kind(f, node)
    {
        percent_array(f, node, kind);
        return;
    }
    f.group(|f| {
        f.b.text("[");
        f.indent(|f| {
            f.b.line(SOFT);
            f.comma_separated(node.elements().iter());
            trailing_comma(f);
            dangling_lines(f, &node.as_node());
        });
        f.b.line(SOFT);
        f.b.text("]");
    });
}

/// `[]` or `{}`, which opens across two lines when its line is too wide;
/// own-line comments inside keep it open.
fn empty_container(
    f: &mut crate::format::Formatter<'_>,
    open: &'static str,
    close: &'static str,
    node: &ruby_prism::Node<'_>,
) {
    let comments = f.dangling(node);
    f.group(|f| {
        f.b.text(open);
        if comments.is_empty() {
            f.b.line(SOFT);
        } else {
            f.indent(|f| {
                for comment in &comments {
                    f.b.line(HARD);
                    f.comment(comment);
                }
            });
            f.b.line(HARD);
        }
        f.b.text(close);
    });
}

/// The `%w`/`%i` form a bracketed array collapses to: two or more plain
/// string literals (or bare symbols) whose source text has no whitespace,
/// backslash or square bracket, and no comments among the elements.
fn percent_kind(f: &crate::format::Formatter<'_>, node: &ruby_prism::ArrayNode<'_>) -> Option<&'static str> {
    let elements = node.elements();
    if elements.len() < 2 || elements.iter().any(|e| f.comments.get(&e).is_some()) {
        return None;
    }
    let word = |loc: Option<ruby_prism::Location<'_>>| {
        loc.is_some_and(|loc| {
            let text = f.slice(&loc);
            !text.is_empty() && !text.contains(|c: char| c.is_whitespace() || matches!(c, '\\' | '[' | ']'))
        })
    };
    if elements.iter().all(|e| {
        e.as_string_node().is_some_and(|s| {
            word(Some(s.content_loc())) && s.opening_loc().is_some_and(|o| !f.slice(&o).starts_with("<<"))
        })
    }) {
        return Some("%w");
    }
    if elements.iter().all(|e| {
        e.as_symbol_node()
            .is_some_and(|s| s.opening_loc().is_none_or(|o| f.slice(&o) == ":") && word(Some(s.content_loc())))
    }) {
        return Some("%i");
    }
    None
}

/// Whether an array prints with square brackets: a bracketed source that the
/// policy does not collapse, or a percent literal it spells out. Layout rules
/// that treat a bracketed array specially must ask this, not the source, or
/// the second pass lays the code out differently from the first.
pub(super) fn prints_bracketed(f: &crate::format::Formatter<'_>, node: &ruby_prism::ArrayNode<'_>) -> bool {
    let Some(opening) = node.opening_loc() else {
        return false;
    };
    let opening = f.slice(&opening);
    if opening.starts_with('%') {
        f.options.percent_arrays == crate::options::PercentArrays::Avoid && bracket_words(f, node, opening).is_some()
    } else {
        !(f.options.percent_arrays == crate::options::PercentArrays::Prefer && percent_kind(f, node).is_some())
    }
}

/// One element of a `%w` or `%i` literal spelled for a bracketed array.
enum Word {
    Quoted(char, String),
    Symbol(String),
    QuotedSymbol(char, String),
}

/// The bracketed spelling of a `%w` or `%i` literal, or `None` when the
/// literal interpolates or holds a word neither string delimiter can carry
/// verbatim.
fn bracket_words(
    f: &crate::format::Formatter<'_>,
    node: &ruby_prism::ArrayNode<'_>,
    opening: &str,
) -> Option<Vec<Word>> {
    let kind = opening.get(..2)?;
    if kind != "%w" && kind != "%i" {
        return None;
    }
    node.elements()
        .iter()
        .map(|element| {
            if kind == "%w" {
                let content = f.slice(&element.as_string_node()?.content_loc());
                let quote = strings::word_quote(f, content)?;
                return Some(Word::Quoted(quote, content.to_owned()));
            }
            let value = f.slice(&element.as_symbol_node()?.content_loc());
            if strings::is_bare_symbol(value) {
                return Some(Word::Symbol(value.to_owned()));
            }
            Some(Word::QuotedSymbol(strings::word_quote(f, value)?, value.to_owned()))
        })
        .collect()
}

/// A `%w` or `%i` literal printed as the bracketed array it spells.
fn bracket_array(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::ArrayNode<'_>, words: &[Word]) {
    if words.is_empty() {
        empty_container(f, "[", "]", &node.as_node());
        return;
    }
    f.group(|f| {
        f.b.text("[");
        f.indent(|f| {
            f.b.line(SOFT);
            for (index, word) in words.iter().enumerate() {
                if index > 0 {
                    f.b.text(",");
                    f.b.line(SPACE);
                }
                match word {
                    Word::Quoted(quote, content) => strings::quoted_word(f, *quote, content),
                    Word::Symbol(value) => {
                        f.b.text(":");
                        f.b.text(value.clone());
                    }
                    Word::QuotedSymbol(quote, value) => {
                        f.b.text(":");
                        strings::quoted_word(f, *quote, value);
                    }
                }
            }
            trailing_comma(f);
            dangling_lines(f, &node.as_node());
        });
        f.b.line(SOFT);
        f.b.text("]");
    });
}

/// `%w[]`-style arrays: one word per line when broken, never a comma, and
/// always square brackets whatever the source used.
fn percent_array(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::ArrayNode<'_>, opening: &str) {
    let kind: String = opening.chars().take(2).collect();
    if node.elements().is_empty() {
        f.b.text(format!("{kind}[]"));
        return;
    }
    f.group(|f| {
        f.b.text(format!("{kind}["));
        f.indent(|f| {
            f.b.line(SOFT);
            let mut first = true;
            for element in node.elements().iter() {
                if !first {
                    f.b.line(SPACE);
                }
                first = false;
                match &element {
                    ruby_prism::Node::StringNode { .. } => {
                        f.text_of(&element.as_string_node().expect("kind").content_loc())
                    }
                    ruby_prism::Node::SymbolNode { .. } => {
                        f.text_of(&element.as_symbol_node().expect("kind").content_loc())
                    }
                    ruby_prism::Node::InterpolatedStringNode { .. } => {
                        strings::interpolated_word(f, &element.as_interpolated_string_node().expect("kind").parts())
                    }
                    ruby_prism::Node::InterpolatedSymbolNode { .. } => {
                        strings::interpolated_word(f, &element.as_interpolated_symbol_node().expect("kind").parts())
                    }
                    _ => f.text_of(&element.location()),
                }
            }
        });
        f.b.line(SOFT);
        f.b.text("]");
    });
}

/// `key: value` or `key => value`, whichever the enclosing hash chose (see
/// [`State::labels`]). The pair is one group: a value that does not
/// [`assign::stays_inline`] moves to an indented line when the pair, key
/// included, does not fit. A braced hash value has no group of its own and
/// breaks exactly when the enclosing hash or argument list does.
pub fn assoc_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::AssocNode<'_>) {
    let key = node.key();
    let value = node.value();
    let labels = if f.calls.source_keys {
        node.operator_loc().is_none()
    } else {
        f.calls.labels
    };
    let key = |f: &mut crate::format::Formatter<'_>| match (&key, labels) {
        (ruby_prism::Node::SymbolNode { .. }, true) => {
            strings::symbol_as_label(f, &key.as_symbol_node().expect("kind"))
        }
        (ruby_prism::Node::InterpolatedSymbolNode { .. }, true) => {
            strings::interpolated_symbol_as_label(f, &key.as_interpolated_symbol_node().expect("kind"))
        }
        (ruby_prism::Node::SymbolNode { .. }, false) if node.operator_loc().is_none() => {
            // A `c:` label in a hash that prints rockets becomes `:c =>`.
            strings::symbol_as_rocket_key(f, &key.as_symbol_node().expect("kind"));
            f.b.text(" =>");
        }
        _ => {
            f.node(&key);
            f.b.text(" =>");
        }
    };
    // `k: # c` and own-line comments before the value both move the value
    // down: the key's comment ends its line and the value's precede it.
    let headed = std::mem::take(&mut f.header_break);
    let commented = headed || f.attached_len(&value, crate::format::AttachedSlot::Leading) > 0;
    match &value {
        ruby_prism::Node::ImplicitNode { .. } => key(f),
        ruby_prism::Node::HashNode { .. } if !commented => {
            key(f);
            f.b.text(" ");
            hash_contents(f, &value.as_hash_node().expect("kind"));
        }
        _ if !commented && assign::stays_inline(f, &value) => {
            key(f);
            f.b.text(" ");
            f.node(&value);
        }
        _ => {
            f.header_break = commented;
            f.group(|f| {
                key(f);
                f.indent(|f| {
                    f.b.line(SPACE);
                    f.node(&value);
                });
            });
        }
    }
}

/// Whether every key of a hash can print as a label: bare symbols that are
/// identifiers, and any quoted or interpolated symbol. Splats do not count.
fn all_labels(f: &crate::format::Formatter<'_>, elements: &[ruby_prism::Node<'_>]) -> bool {
    elements
        .iter()
        .all(|element| match element.as_assoc_node().map(|a| a.key()) {
            None => true,
            Some(ruby_prism::Node::SymbolNode { .. }) => strings::symbol_can_be_label(
                f,
                &element
                    .as_assoc_node()
                    .expect("kind")
                    .key()
                    .as_symbol_node()
                    .expect("kind"),
            ),
            Some(ruby_prism::Node::InterpolatedSymbolNode { .. }) => true,
            Some(_) => false,
        })
}

/// Prints hash elements with [`State::labels`] decided for this hash.
fn hash_elements(f: &mut crate::format::Formatter<'_>, elements: Vec<ruby_prism::Node<'_>>) {
    let labels = all_labels(f, &elements);
    let previous = std::mem::replace(&mut f.calls.labels, labels);
    f.comma_separated(elements.into_iter());
    f.calls.labels = previous;
}

pub fn assoc_splat_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::AssocSplatNode<'_>) {
    f.b.text("**");
    if let Some(value) = node.value() {
        f.node(&value);
    }
}

pub fn block_argument_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::BlockArgumentNode<'_>) {
    f.b.text("&");
    if let Some(expression) = node.expression() {
        f.node(&expression);
    }
}

pub fn block_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::BlockNode<'_>) {
    block(f, node, BlockStyle::Braces);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockStyle {
    /// Either delimiter parses the same, so [`FormatOptions::block_delimiters`]
    /// chooses: by default `{ }` when it fits on one line, `do`/`end` otherwise.
    Braces,
    /// `{ }` flat or broken.
    FixedBraces,
    /// `do`/`end` even on one line (a block on `super` with arguments).
    Keywords,
    /// Always broken `do`/`end` (a block on a paren-less command call).
    ForcedDo,
    /// Always broken, with the source's delimiters (a block on a command
    /// whose first argument is parenthesised: `let (:x) { ... }`).
    ForcedSource,
    /// Whatever the source used, flat or broken (a block inside a paren-less
    /// command call, where `do`/`end` would rebind); see [`State::in_command`].
    Source,
    /// Braces, flat or broken (inside a conditional's predicate); see
    /// [`State::in_predicate`].
    Predicate,
}

fn block(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::BlockNode<'_>, style: BlockStyle) {
    let style = match style {
        BlockStyle::Braces if f.calls.in_predicate => BlockStyle::Predicate,
        BlockStyle::Braces if f.calls.in_command => BlockStyle::Source,
        BlockStyle::Braces => match f.options.block_delimiters {
            crate::options::BlockDelimiters::LineCountBased => BlockStyle::Braces,
            crate::options::BlockDelimiters::AlwaysBraces => BlockStyle::FixedBraces,
            crate::options::BlockDelimiters::AlwaysDoEnd => BlockStyle::ForcedDo,
            crate::options::BlockDelimiters::Preserve => BlockStyle::Source,
        },
        style => style,
    };
    let keywords = match style {
        BlockStyle::Keywords => true,
        BlockStyle::Source | BlockStyle::ForcedSource => f.slice(&node.opening_loc()) == "do",
        BlockStyle::Braces | BlockStyle::FixedBraces | BlockStyle::ForcedDo | BlockStyle::Predicate => false,
    };
    let fixed = matches!(
        style,
        BlockStyle::Keywords
            | BlockStyle::FixedBraces
            | BlockStyle::Source
            | BlockStyle::ForcedSource
            | BlockStyle::Predicate
    );
    f.b.text(" ");
    f.group(|f| {
        if matches!(style, BlockStyle::ForcedDo | BlockStyle::ForcedSource) {
            f.b.break_parent();
        }
        match (fixed, keywords) {
            (true, true) => f.b.text("do"),
            (true, false) => f.b.text("{"),
            (false, _) => f.if_break(|f| f.b.text("do"), |f| f.b.text("{")),
        }
        let parameters = node.parameters();
        if let Some(parameters) = &parameters
            && matches!(parameters, ruby_prism::Node::BlockParametersNode { .. })
        {
            f.b.text(" ");
            // `|a, b = {}|` never breaks inside: an empty container
            // default stays `{}` and the call's arguments break instead.
            f.b.push_target();
            f.node(parameters);
            let docs = f.b.pop_target();
            let docs = f.b.flatten(docs);
            f.b.append(docs);
        }
        // A comment on the opener line of an otherwise empty block heads or
        // trails the block node itself; either way it prints after the opener.
        f.trailing_attached(&node.as_node(), crate::format::AttachedSlot::Header);
        f.trailing_attached(&node.as_node(), crate::format::AttachedSlot::Trailing);
        let dangling = f.dangling(&node.as_node());
        match node.body() {
            // A body with `rescue`/`ensure` lays itself out, clauses at the
            // block's own column.
            Some(body) if matches!(body, ruby_prism::Node::BeginNode { .. }) => {
                in_body(f, |f| f.node(&body));
                f.b.line(SPACE);
            }
            Some(body) => {
                f.indent(|f| {
                    f.b.line(SPACE);
                    in_body(f, |f| f.node(&body));
                });
                f.b.line(SPACE);
            }
            None if !dangling.is_empty() => {
                // A block holding only comments prints them as its body.
                f.indent(|f| {
                    f.b.line(HARD);
                    comment_lines(f, &dangling);
                });
                f.b.line(HARD);
            }
            None if parameters.is_some() || keywords => f.b.line(SPACE),
            None => f.b.line(SOFT),
        }
        match (fixed, keywords) {
            (true, true) => f.b.text("end"),
            (true, false) => f.b.text("}"),
            (false, _) => f.if_break(|f| f.b.text("end"), |f| f.b.text("}")),
        }
    });
}

pub fn call_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) {
    match shape(f, node) {
        Shape::Unary => unary(f, node),
        Shape::Binary => binary(f, node),
        Shape::Index => index(f, node, None),
        Shape::IndexWrite => {
            let value = node
                .arguments()
                .expect("index write has a value")
                .arguments()
                .last()
                .expect("index write has a value");
            if f.has_header_comments(&node.as_node()) {
                // `x[1] = # c` keeps the brackets flat and moves the value down.
                f.header_break = false;
                index(f, node, Some(&value));
                f.b.text(" =");
                f.indent(|f| {
                    f.b.line(SPACE);
                    f.node(&value);
                });
            } else {
                index(f, node, Some(&value));
                f.b.text(" = ");
                // A bare `a, b` value keeps its elements together.
                f.group(|f| f.node(&value));
            }
        }
        Shape::AttributeWrite => attribute_write(f, node),
        Shape::Method => method_call(f, node),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shape {
    Unary,
    Binary,
    Index,
    IndexWrite,
    AttributeWrite,
    Method,
}

pub(super) fn shape(f: &crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) -> Shape {
    let name = node.name().as_slice();
    let argument_count = node.arguments().map_or(0, |a| a.arguments().len());
    if node.receiver().is_some() && node.call_operator_loc().is_none() {
        if name == b"[]" {
            return Shape::Index;
        }
        if name == b"[]=" {
            return Shape::IndexWrite;
        }
        let message = node
            .message_loc()
            .map(|location| &f.source[location.start() as usize..location.end() as usize]);
        if argument_count == 0
            && node.block().is_none()
            && message.is_some_and(|message| [b"!".as_slice(), b"not", b"-", b"+", b"~"].contains(&message))
        {
            return Shape::Unary;
        }
        if argument_count == 1 && node.opening_loc().is_none() && node.block().is_none() && is_operator(name) {
            return Shape::Binary;
        }
    }
    if node.is_attribute_write() {
        return Shape::AttributeWrite;
    }
    Shape::Method
}

fn is_operator(name: &[u8]) -> bool {
    name.first()
        .is_some_and(|byte| byte.is_ascii() && !byte.is_ascii_alphanumeric() && *byte != b'_' && *byte != b'[')
}

fn unary(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) {
    let receiver = node.receiver().expect("unary call has a receiver");
    let message = node.message_loc().expect("unary call has a message");
    f.text_of(&message);
    match node.opening_loc() {
        Some(_) => {
            f.b.text("(");
            f.node(&receiver);
            f.b.text(")");
        }
        None => {
            if f.slice(&message) == "not" {
                f.b.text(" ");
            }
            f.node(&receiver);
        }
    }
}

/// `a + b` breaks after the operator with the right operand indented; `**`
/// binds tightly enough to print without spaces.
fn binary(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) {
    let receiver = node.receiver().expect("binary call has a receiver");
    let operator = f.slice(&node.message_loc().expect("binary call has a message"));
    let argument = node
        .arguments()
        .expect("binary call has an argument")
        .arguments()
        .first()
        .expect("binary call has an argument");
    let power = operator == "**";
    let left_is_binary = receiver
        .as_call_node()
        .is_some_and(|call| matches!(shape(f, &call), Shape::Binary));
    if operator == "<<" && !left_is_binary {
        // Appending never breaks after `<<`; the operands break inside
        // themselves instead.
        f.node(&receiver);
        f.b.text(" << ");
        f.node(&argument);
        return;
    }
    f.group(|f| {
        f.node(&receiver);
        if !power {
            f.b.text(" ");
        }
        f.b.text_ref(operator);
        f.group(|f| {
            f.indent(|f| {
                f.b.line(if power { SOFT } else { SPACE });
                f.node(&argument);
            })
        });
    });
}

/// `recv.name = value`; a multi-value `recv.name = a, b` arrives as one bare
/// array argument.
fn attribute_write(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) {
    let arguments = node.arguments().expect("attribute write has a value").arguments();
    let value = arguments.iter().last().expect("attribute write has a value");
    let message = node.message_loc().expect("attribute write has a message");
    let name_end = message.end() as usize
        - usize::from(f.source[message.start() as usize..message.end() as usize].ends_with(b"="));
    assign::assignment(
        f,
        |f| {
            f.node(&node.receiver().expect("attribute write has a receiver"));
            call_operator(f, node);
            f.b.source(message.start() as usize, name_end);
        },
        "=",
        &value,
    );
}

/// Own-line comments printed one per line at the current indent.
fn comment_lines(f: &mut crate::format::Formatter<'_>, comments: &[crate::comments::Comment]) {
    for (i, comment) in comments.iter().enumerate() {
        if i > 0 {
            f.b.line(HARD);
        }
        f.comment(comment);
    }
}

/// Own-line comments dangling after the last element of a container, each
/// on its own line; they force the container open.
fn dangling_lines(f: &mut crate::format::Formatter<'_>, owner: &ruby_prism::Node<'_>) {
    let len = f.dangling_len(owner);
    if len > 0 {
        f.b.line(HARD);
        for index in 0..len {
            if index > 0 {
                f.b.line(HARD);
            }
            let comment = f.dangling_comment(owner, index);
            f.comment(&comment);
        }
    }
}

/// Prints a node through a custom layout, keeping the comments attached to
/// it (and, when `dangling` is set, the own-line comments dangling on it,
/// which lead a chain member). Local stand-in for `Formatter::with_comments`.
fn with_comments(
    f: &mut crate::format::Formatter<'_>,
    node: &ruby_prism::Node<'_>,
    dangling: bool,
    build: impl FnOnce(&mut crate::format::Formatter<'_>),
) {
    for index in 0..f.attached_len(node, crate::format::AttachedSlot::Leading) {
        let comment = f.attached_comment(node, crate::format::AttachedSlot::Leading, index);
        f.comment(&comment);
        f.b.line(HARD);
    }
    if dangling {
        print_leading_dangling(f, node);
    }
    build(f);
    print_chain_trailing(f, node);
}

/// Own-line comments dangling on a call that sit before its name: those
/// after it belong to its argument list (see [`paren_args`]).
fn print_leading_dangling(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::Node<'_>) {
    let name_start = node
        .as_call_node()
        .and_then(|c| c.message_loc())
        .map_or(usize::MAX, |l| l.start() as usize);
    for index in 0..f.dangling_len(node) {
        let comment = f.dangling_comment(node, index);
        if comment.start < name_start {
            f.comment(&comment);
            f.b.line(HARD);
        }
    }
}

/// The last member of a chain is the node the caller printed through
/// `f.node`, which already emits its leading and trailing comments; only
/// the own-line comments dangling on it remain.
fn with_dangling_only(
    f: &mut crate::format::Formatter<'_>,
    node: &ruby_prism::Node<'_>,
    build: impl FnOnce(&mut crate::format::Formatter<'_>),
) {
    print_leading_dangling(f, node);
    build(f);
}

fn print_chain_trailing(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::Node<'_>) {
    // A same-line comment counts towards the member's width, so wide ones
    // break the member's arguments or block; the chain breaks regardless.
    let len = f.attached_len(node, crate::format::AttachedSlot::Trailing);
    for index in 0..len {
        let comment = f.attached_comment(node, crate::format::AttachedSlot::Trailing, index);
        if !comment.own_line {
            f.b.text(" ");
            f.comment(&comment);
            f.b.break_parent();
        }
    }
    for index in 0..len {
        let comment = f.attached_comment(node, crate::format::AttachedSlot::Trailing, index);
        if comment.own_line {
            f.trailing_comments(std::slice::from_ref(&comment));
        }
    }
}

fn call_operator(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) {
    if let Some(operator) = node.call_operator_loc() {
        let text = if f.slice(&operator) == "&." { "&." } else { "." };
        f.b.text(text);
    }
}

/// A member of a dot chain: `.name`, `.name(args)` or `.name { block }`.
/// Command-style arguments, index and attribute writes end a chain instead.
/// Under a `redundant_self` policy, so does a literal `self` receiver:
/// `self.a.b.c` counts the same as `a.b.c`, whichever spelling the source
/// has.
fn is_chain_member(f: &crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) -> bool {
    node.receiver().is_some()
        && node.call_operator_loc().is_some()
        && node.message_loc().is_some()
        && !node.is_attribute_write()
        && !(node.arguments().is_some() && !parenthesised(f, node))
        && !(f.options.redundant_self != crate::options::RedundantSelf::Preserve
            && matches!(node.receiver(), Some(ruby_prism::Node::SelfNode { .. })))
}

fn method_call(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) {
    if is_chain_member(f, node) {
        let mut inner: Vec<ruby_prism::CallNode<'_>> = Vec::new();
        let mut receiver = node.receiver();
        while let Some(call) = receiver
            .as_ref()
            .and_then(ruby_prism::Node::as_call_node)
            .filter(|call| is_chain_member(f, call))
        {
            receiver = call.receiver();
            inner.push(call);
        }
        let members: Vec<&ruby_prism::CallNode<'_>> = inner.iter().rev().chain(std::iter::once(node)).collect();
        let weight = members.len() + members.iter().filter(|m| has_block(m)).count();
        let threshold = if f
            .calls
            .compact_chain_statements
            .contains(&(node.location().start() as usize))
        {
            f.options.compact_chain_break_threshold
        } else {
            f.options.chain_break_threshold
        };
        if weight >= threshold {
            chain(f, &members);
            return;
        }
        // A trailing comment on the receiver ends its line; the `.call`s
        // after it take indented lines of their own.
        let receiver = node.receiver().expect("chain member has a receiver");
        if has_trailing_comments(f, &receiver) {
            f.group(|f| {
                f.node(&receiver);
                // Only the break is indented: the arguments align with the
                // receiver's line.
                f.indent(|f| f.b.line(SOFT));
                with_dangling_only(f, &node.as_node(), |f| chain_member(f, node, MemberLayout::Full));
            });
            return;
        }
    }
    let (block_node, block_argument) = split_block(node.block());
    let arguments = node.arguments();
    let parenthesised = parenthesised(f, node);
    let command = !parenthesised && (arguments.is_some() || block_argument.is_some());
    let sole_conditional = node.opening_loc().is_none()
        && block_argument.is_none()
        && arguments.as_ref().is_some_and(|a| {
            a.arguments().len() == 1
                && matches!(
                    a.arguments().first(),
                    Some(ruby_prism::Node::IfNode { .. } | ruby_prism::Node::UnlessNode { .. })
                )
        });
    if sole_conditional {
        // `foo a ? b : c` gains parentheses when the ternary has to break
        // into its keyword form, which prints there without its own. Under
        // the parentheses policy it has them flat too.
        let argument = arguments
            .as_ref()
            .and_then(|a| a.arguments().first())
            .expect("checked above");
        f.group(|f| {
            receiver_and_name(f, node);
            if parenthesised {
                f.b.text("(");
            } else {
                f.if_break(|f| f.b.text("("), |f| f.b.text(" "));
            }
            f.indent(|f| {
                f.b.line(SOFT);
                in_command(f, !parenthesised, |f| f.node(&argument));
            });
            f.b.line(SOFT);
            if parenthesised {
                f.b.text(")");
            } else {
                f.if_break(|f| f.b.text(")"), |_| {});
            }
        });
    } else if command && node.opening_loc().is_some() {
        // Parentheses dropped by `omit_parentheses` come back when the call
        // breaks, as `yield a, b` does: a multiline command call would
        // capture any `do` block among its arguments.
        f.group(|f| {
            receiver_and_name(f, node);
            wrapped_arguments(
                f,
                None,
                arguments.as_ref(),
                block_argument.as_ref(),
                Parens::Optional,
                true,
            );
        });
    } else if command {
        // The receiver shares the arguments' group: a receiver forced onto
        // several lines breaks the argument list with it.
        f.group(|f| {
            in_command(f, true, |f| {
                let prefix = |f: &mut crate::format::Formatter<'_>| {
                    receiver_and_name(f, node);
                    f.b.text(" ");
                };
                // Continuation lines align under the first argument, wherever
                // the prefix leaves it. With a receiver, an argument more
                // than `max_command_alignment` columns past the start of the
                // call keeps the call's indentation instead.
                if unaligned_command(f, node)
                    || f.options.max_command_alignment == 0
                    || consistent_sole_argument(f, arguments.as_ref(), block_argument.as_ref())
                {
                    prefix(f);
                    argument_list(f, arguments.as_ref(), block_argument.as_ref());
                } else {
                    let limit = if node.receiver().is_some() {
                        f.options.max_command_alignment
                    } else {
                        usize::MAX
                    };
                    command_args(f, prefix, arguments.as_ref(), block_argument.as_ref(), limit);
                }
            })
        });
    } else {
        receiver_and_name(f, node);
        if parenthesised {
            paren_args(f, &node.as_node(), arguments.as_ref(), block_argument.as_ref());
        }
    }
    if let Some(block_node) = block_node {
        let compact_chain_statements = if f
            .options
            .compact_chain_blocks
            .iter()
            .any(|name| node.name().as_slice() == name.as_bytes())
        {
            statement_starts(block_node.body())
        } else {
            Vec::new()
        };
        let previous = std::mem::replace(&mut f.calls.compact_chain_statements, compact_chain_statements);
        let style = match (command, arguments.as_ref().map(|a| a.arguments().first())) {
            (true, Some(Some(ruby_prism::Node::ParenthesesNode { .. }))) => BlockStyle::ForcedSource,
            (true, _) => BlockStyle::ForcedDo,
            (false, _) => BlockStyle::Braces,
        };
        block(f, &block_node, style);
        f.calls.compact_chain_statements = previous;
    }
}

fn statement_starts(body: Option<ruby_prism::Node<'_>>) -> Vec<usize> {
    body.and_then(|b| {
        b.as_statements_node()
            .map(|s| s.body().iter().map(|n| n.location().start() as usize).collect())
    })
    .unwrap_or_default()
}

/// Under [`crate::DelimitedArgumentAlignment::Consistent`], a command whose
/// sole argument opens a bracket breaks that bracket at the enclosing indent
/// instead of the argument column, so the closing delimiter lines up with the
/// start of the command.
fn consistent_sole_argument(
    f: &crate::format::Formatter<'_>,
    arguments: Option<&ruby_prism::ArgumentsNode<'_>>,
    block_argument: Option<&ruby_prism::Node<'_>>,
) -> bool {
    if f.options.delimited_argument_alignment == crate::options::DelimitedArgumentAlignment::Aligned
        || block_argument.is_some()
    {
        return false;
    }
    let Some(arguments) = arguments else {
        return false;
    };
    if arguments.arguments().len() != 1 {
        return false;
    }
    match arguments.arguments().first() {
        Some(ruby_prism::Node::ArrayNode { .. }) => arguments
            .arguments()
            .first()
            .and_then(|a| a.as_array_node())
            .is_some_and(|a| a.opening_loc().is_some()),
        Some(ruby_prism::Node::HashNode { .. } | ruby_prism::Node::LambdaNode { .. }) => true,
        Some(ruby_prism::Node::CallNode { .. }) => arguments
            .arguments()
            .first()
            .and_then(|a| a.as_call_node())
            .is_some_and(|c| parenthesised(f, &c) && c.arguments().is_some()),
        _ => false,
    }
}

/// Command calls whose continuation lines sit at the enclosing indent rather
/// than under the first argument: calls configured by name, `private def ...`,
/// and calls on a receiver that is itself a command call with a `do` block.
fn unaligned_command(f: &crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) -> bool {
    if node
        .arguments()
        .is_some_and(|a| matches!(a.arguments().first(), Some(ruby_prism::Node::DefNode { .. })))
    {
        return true;
    }
    let Some(receiver) = node.receiver() else {
        return false;
    };
    if f.options
        .unaligned_command_calls
        .iter()
        .any(|name| node.name().as_slice() == name.as_bytes())
    {
        return true;
    }
    let Some(receiver) = receiver.as_call_node() else {
        return false;
    };
    matches!(shape(f, &receiver), Shape::Method)
        && !parenthesised(f, &receiver)
        && receiver.arguments().is_some()
        && has_block(&receiver)
}

/// A call's `block` is either a real block or a `&blk` argument.
fn split_block<'pr>(
    block: Option<ruby_prism::Node<'pr>>,
) -> (Option<ruby_prism::BlockNode<'pr>>, Option<ruby_prism::Node<'pr>>) {
    match block {
        Some(node) => match node.as_block_node() {
            Some(block_node) => (Some(block_node), None),
            None => (None, Some(node)),
        },
        None => (None, None),
    }
}

fn has_trailing_comments(f: &crate::format::Formatter<'_>, node: &ruby_prism::Node<'_>) -> bool {
    f.has_trailing_comments(node)
}

fn has_block(node: &ruby_prism::CallNode<'_>) -> bool {
    node.block()
        .is_some_and(|b| matches!(b, ruby_prism::Node::BlockNode { .. }))
}

fn receiver_and_name(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) {
    match node.receiver() {
        Some(receiver) if omits_self(f, node, &receiver) => {}
        Some(receiver) => {
            f.node(&receiver);
            call_operator(f, node);
        }
        None if requires_self(f, node) => f.b.text("self."),
        None => {}
    }
    if let Some(message) = node.message_loc() {
        f.text_of(&message);
    }
}

/// Whether the arguments of a call are printed in parentheses: as written,
/// or as the parentheses policies decide. Operators, index and attribute
/// writes keep the source's spelling.
pub(super) fn parenthesised(f: &crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) -> bool {
    let written = node.opening_loc().is_some();
    if !matches!(shape(f, node), Shape::Method) {
        return written;
    }
    let name = node.name().as_slice();
    // Spelled bare, the name would read as a constant, a local variable or
    // the `.()` shorthand.
    let bare_reads_differently = !identifier_name(name) || node.message_loc().is_none() || f.members.is_shadowed(node);
    let has_arguments =
        node.arguments().is_some() || matches!(node.block(), Some(ruby_prism::Node::BlockArgumentNode { .. }));
    if has_arguments {
        let exempt = Exempt {
            require: policy_exempt(f, node),
            omit: bare_reads_differently || allowed_method(f, name),
        };
        return arguments_parenthesised(
            f,
            &node.as_node(),
            written,
            exempt,
            node.arguments().as_ref(),
            node.block(),
        );
    }
    match (written, f.options.method_call_without_args_parentheses) {
        (true, crate::options::MethodCallParentheses::OmitParentheses) => {
            bare_reads_differently || allowed_method(f, name) || f.has_dangling(&node.as_node())
        }
        (true, _) => true,
        (false, crate::options::MethodCallParentheses::RequireParentheses) => {
            !policy_exempt(f, node) && node.block().is_none() && f.members.is_member_call(node)
        }
        (false, _) => false,
    }
}

/// The owner-specific reasons to leave an argument list as written, one
/// per policy value: a call in macro position is exempt from `require`; a
/// call whose bare name would read differently is exempt from `omit`.
struct Exempt {
    require: bool,
    omit: bool,
}

/// Whether the arguments of a call, `super` or `yield` are printed in
/// parentheses under `method_call_with_args_parentheses`. Written
/// parentheses go only in tail position, with no block on the owner or
/// among its arguments, no comment inside them, and no argument that needs
/// them (see [`arguments_need_parentheses`]).
fn arguments_parenthesised(
    f: &crate::format::Formatter<'_>,
    owner: &ruby_prism::Node<'_>,
    written: bool,
    exempt: Exempt,
    arguments: Option<&ruby_prism::ArgumentsNode<'_>>,
    block: Option<ruby_prism::Node<'_>>,
) -> bool {
    match (written, f.options.method_call_with_args_parentheses) {
        (true, crate::options::MethodCallParentheses::OmitParentheses) => {
            let (block_node, block_argument) = split_block(block);
            exempt.omit
                || block_node.is_some()
                || f.has_dangling(owner)
                || !f.members.in_tail_position(owner)
                || f.members.arguments_contain_block(owner)
                || arguments_need_parentheses(f, arguments, block_argument.as_ref())
        }
        (true, _) => true,
        (false, crate::options::MethodCallParentheses::RequireParentheses) => !exempt.require,
        (false, _) => false,
    }
}

/// Arguments that only parse as intended inside parentheses: a first
/// argument starting with a token Ruby also reads as an operator or a block
/// (`-1`, `*a`, `&b`, `[1]`, `(x)`, `/re/`, `%w[]`, `?c`, `::A`, `{ }`), an
/// argument that is itself a keyword expression, assignment, `and`/`or`,
/// or `...`, and a value-omitted label (`foo a, b:` would take the next
/// line as the value).
fn arguments_need_parentheses(
    f: &crate::format::Formatter<'_>,
    arguments: Option<&ruby_prism::ArgumentsNode<'_>>,
    block_argument: Option<&ruby_prism::Node<'_>>,
) -> bool {
    let first_start = arguments
        .and_then(|a| a.arguments().first())
        .map(|argument| argument.location().start() as usize)
        .or_else(|| block_argument.map(|argument| argument.location().start() as usize));
    let Some(first_start) = first_start else {
        return true;
    };
    let source = &f.source[first_start..];
    if source.starts_with(b"::") || source.first().is_some_and(|byte| b"-+*&[(/%?{".contains(byte)) {
        return true;
    }
    arguments.iter().flat_map(|a| a.arguments().iter()).any(|argument| {
        crate::format::control::is_assignment(&argument)
            || matches!(
                argument,
                ruby_prism::Node::IfNode { .. }
                    | ruby_prism::Node::UnlessNode { .. }
                    | ruby_prism::Node::WhileNode { .. }
                    | ruby_prism::Node::UntilNode { .. }
                    | ruby_prism::Node::CaseNode { .. }
                    | ruby_prism::Node::CaseMatchNode { .. }
                    | ruby_prism::Node::AndNode { .. }
                    | ruby_prism::Node::OrNode { .. }
                    | ruby_prism::Node::RescueModifierNode { .. }
                    | ruby_prism::Node::MatchPredicateNode { .. }
                    | ruby_prism::Node::MatchRequiredNode { .. }
                    | ruby_prism::Node::ForwardingArgumentsNode { .. }
            )
            || argument
                .as_call_node()
                .is_some_and(|call| call.message_loc().is_some_and(|m| f.slice(&m) == "not"))
            || argument.as_keyword_hash_node().is_some_and(|hash| {
                hash.elements().iter().any(|element| {
                    element
                        .as_assoc_node()
                        .is_some_and(|assoc| matches!(assoc.value(), ruby_prism::Node::ImplicitNode { .. }))
                })
            })
    })
}

/// Whether a call prints its receiver: one it has, unless it is a `self.`
/// dropped by `omit_self`.
pub(super) fn prints_receiver(f: &crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) -> bool {
    node.receiver().is_some_and(|receiver| !omits_self(f, node, &receiver))
}

/// Whether a receiverless call is printed with a `self.` receiver.
fn requires_self(f: &crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) -> bool {
    f.options.redundant_self == crate::options::RedundantSelf::RequireSelf
        && matches!(shape(f, node), Shape::Method)
        && !policy_exempt(f, node)
        && f.members.is_member_call(node)
}

/// Whether a written `self.` receiver is dropped: the bare name must still
/// read as the same call, and no comment may be attached to the `self`.
fn omits_self(
    f: &crate::format::Formatter<'_>,
    node: &ruby_prism::CallNode<'_>,
    receiver: &ruby_prism::Node<'_>,
) -> bool {
    let name = node.name().as_slice();
    f.options.redundant_self == crate::options::RedundantSelf::OmitSelf
        && matches!(receiver, ruby_prism::Node::SelfNode { .. })
        && node
            .call_operator_loc()
            .is_some_and(|operator| f.slice(&operator) == ".")
        && node.message_loc().is_some()
        && matches!(shape(f, node), Shape::Method)
        && !node.is_attribute_write()
        && identifier_name(name)
        && !RUBY_KEYWORDS.contains(&name)
        && !allowed_method(f, name)
        && !f.members.is_shadowed(node)
        && f.comments.get(receiver).is_none()
}

/// Names that are a method call only after a dot: `self.class`, `self.then`.
const RUBY_KEYWORDS: [&[u8]; 41] = [
    b"__ENCODING__",
    b"__FILE__",
    b"__LINE__",
    b"BEGIN",
    b"END",
    b"alias",
    b"and",
    b"begin",
    b"break",
    b"case",
    b"class",
    b"def",
    b"defined?",
    b"do",
    b"else",
    b"elsif",
    b"end",
    b"ensure",
    b"false",
    b"for",
    b"if",
    b"in",
    b"module",
    b"next",
    b"nil",
    b"not",
    b"or",
    b"redo",
    b"rescue",
    b"retry",
    b"return",
    b"self",
    b"super",
    b"then",
    b"true",
    b"undef",
    b"unless",
    b"until",
    b"when",
    b"while",
    b"yield",
];

/// A call exempt from the policies: a configured allowed method, or a call
/// in macro position.
fn policy_exempt(f: &crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) -> bool {
    allowed_method(f, node.name().as_slice()) || f.members.in_macro_position(node)
}

fn allowed_method(f: &crate::format::Formatter<'_>, name: &[u8]) -> bool {
    f.options
        .allowed_methods
        .iter()
        .any(|allowed| allowed.as_bytes() == name)
}

/// Three or more chained calls (a block counts as one more) print with every
/// `.call` on its own indented line once they no longer fit. When the only
/// arguments in the chain belong to its last call, the dots stay together and
/// those arguments break first.
fn chain(f: &mut crate::format::Formatter<'_>, members: &[&ruby_prism::CallNode<'_>]) {
    let head = members
        .first()
        .expect("chain has members")
        .receiver()
        .expect("chain member has a receiver");
    f.node(&head);
    let last_index = members.len() - 1;
    let inner = members.iter().enumerate().any(|(i, m)| {
        let last = i == last_index;
        (has_block(m) && !last) || (parenthesised(f, m) && (!last || has_block(m)))
    });
    let last = members.last().expect("chain has members");
    let member_with_comments =
        |f: &mut crate::format::Formatter<'_>, member: &ruby_prism::CallNode<'_>, layout: MemberLayout| {
            if std::ptr::eq(member, *last) {
                with_dangling_only(f, &member.as_node(), |f| chain_member(f, member, layout));
            } else {
                with_comments(f, &member.as_node(), true, |f| chain_member(f, member, layout));
            }
        };
    // A bracketed array, hash or backtick head keeps the first `.call(args)`
    // on its line; that member's block alone sits inside the chain's indent,
    // so its body indents one level deeper than the `.call`s after it.
    let literal = literal_head(f, &head);
    let members_after_head = if literal { &members[1..] } else { members };
    // The head member shares the group with the dots: its arguments
    // breaking puts every later `.call` on its own line.
    let with_head_member = |f: &mut crate::format::Formatter<'_>,
                            layout: MemberLayout,
                            rest: &dyn Fn(&mut crate::format::Formatter<'_>)| {
        f.group(|f| {
            if literal {
                member_with_comments(f, members[0], layout);
            }
            rest(f);
        });
    };
    if inner {
        let first_block = if literal {
            split_block(members[0].block()).0
        } else {
            None
        };
        with_head_member(f, MemberLayout::Arguments, &|f| {
            f.indent(|f| {
                if let Some(block_node) = &first_block {
                    block(f, block_node, BlockStyle::Braces);
                }
                for member in members_after_head {
                    f.b.line(SOFT);
                    member_with_comments(f, member, MemberLayout::Full);
                }
            })
        });
        return;
    }
    let dots = |f: &mut crate::format::Formatter<'_>| {
        with_head_member(f, MemberLayout::Name, &|f| {
            f.indent(|f| {
                for member in members_after_head {
                    f.b.line(SOFT);
                    member_with_comments(f, member, MemberLayout::Name);
                }
            })
        });
    };
    let (block_node, block_argument) = split_block(last.block());
    if parenthesised(f, last) {
        f.group(|f| {
            dots(f);
            paren_args(f, &last.as_node(), last.arguments().as_ref(), block_argument.as_ref());
        });
    } else {
        dots(f);
    }
    if let Some(block_node) = block_node {
        block(f, &block_node, BlockStyle::Braces);
    }
}

fn literal_head(f: &crate::format::Formatter<'_>, head: &ruby_prism::Node<'_>) -> bool {
    match head {
        ruby_prism::Node::HashNode { .. }
        | ruby_prism::Node::XStringNode { .. }
        | ruby_prism::Node::InterpolatedXStringNode { .. } => true,
        ruby_prism::Node::ArrayNode { .. } => prints_bracketed(f, &head.as_array_node().expect("kind")),
        _ => false,
    }
}

/// How much of a chain member prints in place; the rest is the caller's.
#[derive(Clone, Copy)]
enum MemberLayout {
    /// `.name` only.
    Name,
    /// `.name(args)`, the block left to the caller.
    Arguments,
    /// `.name(args) { block }`.
    Full,
}

fn chain_member(f: &mut crate::format::Formatter<'_>, member: &ruby_prism::CallNode<'_>, layout: MemberLayout) {
    call_operator(f, member);
    f.text_of(&member.message_loc().expect("chain member has a message"));
    if matches!(layout, MemberLayout::Name) {
        return;
    }
    let (block_node, block_argument) = split_block(member.block());
    if parenthesised(f, member) {
        paren_args(
            f,
            &member.as_node(),
            member.arguments().as_ref(),
            block_argument.as_ref(),
        );
    }
    if let (MemberLayout::Full, Some(block_node)) = (layout, block_node) {
        block(f, &block_node, BlockStyle::Braces);
    }
}

/// `(a, b)`, one argument per line with a trailing comma when broken. Ruby
/// forbids the comma after a block pass or `...`.
fn paren_args(
    f: &mut crate::format::Formatter<'_>,
    owner: &ruby_prism::Node<'_>,
    arguments: Option<&ruby_prism::ArgumentsNode<'_>>,
    block_argument: Option<&ruby_prism::Node<'_>>,
) {
    if arguments.is_none() && block_argument.is_none() {
        f.b.text("()");
        return;
    }
    f.group(|f| wrapped_arguments(f, Some(owner), arguments, block_argument, Parens::Fixed, true));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Parens {
    /// `(a, b)` flat and broken alike.
    Fixed,
    /// ` a, b` flat; `(\n  a,\n  b\n)` broken, so a `do` block among the
    /// arguments never lands in a multiline command call.
    Optional,
}

/// An argument list inside its parentheses, one argument per line when
/// broken, with a trailing comma after the last when `trailing` allows one.
/// Own-line comments after the last argument dangle on `owner`; a caller
/// that passes none has checked there are none. The caller supplies the
/// group and has printed the name.
fn wrapped_arguments(
    f: &mut crate::format::Formatter<'_>,
    owner: Option<&ruby_prism::Node<'_>>,
    arguments: Option<&ruby_prism::ArgumentsNode<'_>>,
    block_argument: Option<&ruby_prism::Node<'_>>,
    parens: Parens,
    trailing: bool,
) {
    match parens {
        Parens::Fixed => f.b.text("("),
        Parens::Optional => f.if_break(|f| f.b.text("("), |f| f.b.text(" ")),
    }
    f.indent(|f| {
        f.b.line(SOFT);
        in_command(f, parens == Parens::Optional, |f| {
            argument_list(f, arguments, block_argument)
        });
        if trailing && block_argument.is_none() && arguments.is_some_and(|a| allows_trailing_comma(f, a)) {
            trailing_comma(f);
        }
        if let Some(owner) = owner {
            let opening = owner
                .as_call_node()
                .and_then(|c| c.opening_loc())
                .map_or(0, |l| l.start() as usize);
            let comments: Vec<crate::comments::Comment> =
                f.dangling(owner).into_iter().filter(|c| c.start > opening).collect();
            if !comments.is_empty() {
                f.b.line(HARD);
                comment_lines(f, &comments);
            }
        }
    });
    f.b.line(SOFT);
    match parens {
        Parens::Fixed => f.b.text(")"),
        Parens::Optional => f.if_break(|f| f.b.text(")"), |_| {}),
    }
}

/// Omits a trailing comma after `...` or a command call (`foo(bar baz)`).
fn allows_trailing_comma(f: &crate::format::Formatter<'_>, arguments: &ruby_prism::ArgumentsNode<'_>) -> bool {
    match arguments.arguments().last() {
        Some(ruby_prism::Node::ForwardingArgumentsNode { .. }) => false,
        Some(ruby_prism::Node::CallNode { .. }) => {
            let call = arguments
                .arguments()
                .last()
                .and_then(|n| n.as_call_node())
                .expect("kind");
            !is_command(f, &call)
        }
        _ => true,
    }
}

/// A method call whose arguments (or block pass) have no parentheses.
pub(super) fn is_command(f: &crate::format::Formatter<'_>, node: &ruby_prism::CallNode<'_>) -> bool {
    matches!(shape(f, node), Shape::Method)
        && !parenthesised(f, node)
        && (node.arguments().is_some() || matches!(node.block(), Some(ruby_prism::Node::BlockArgumentNode { .. })))
}

/// `recv[args]`. The receiver shares the group, so a receiver that had to
/// break leaves the brackets broken too.
fn index(
    f: &mut crate::format::Formatter<'_>,
    node: &ruby_prism::CallNode<'_>,
    exclude: Option<&ruby_prism::Node<'_>>,
) {
    let exclude_offset = exclude.map(|n| n.location().start());
    let arguments = node.arguments();
    let indexes: Vec<ruby_prism::Node<'_>> = arguments
        .iter()
        .flat_map(|a| a.arguments().iter())
        .filter(|n| Some(n.location().start()) != exclude_offset)
        .collect();
    f.group(|f| {
        f.node(&node.receiver().expect("index call has a receiver"));
        if indexes.is_empty() {
            f.b.text("[]");
            return;
        }
        f.b.text("[");
        f.indent(|f| {
            f.b.line(SOFT);
            in_command(f, false, |f| f.comma_separated(indexes.into_iter()));
        });
        f.b.line(SOFT);
        f.b.text("]");
    });
}

/// `prefix`, then arguments without parentheses: `foo a, b` continues under
/// the first argument, at most `limit` columns past the start of `prefix`.
/// The caller supplies the group.
fn command_args(
    f: &mut crate::format::Formatter<'_>,
    prefix: impl FnOnce(&mut crate::format::Formatter<'_>),
    arguments: Option<&ruby_prism::ArgumentsNode<'_>>,
    block_argument: Option<&ruby_prism::Node<'_>>,
    limit: usize,
) {
    f.hang(limit, prefix, |f| argument_list(f, arguments, block_argument));
}

fn argument_list(
    f: &mut crate::format::Formatter<'_>,
    arguments: Option<&ruby_prism::ArgumentsNode<'_>>,
    block_argument: Option<&ruby_prism::Node<'_>>,
) {
    let positional = arguments.map_or(0, |a| a.arguments().len());
    if let Some(arguments) = arguments {
        // An own-line comment before the first argument leads the list.
        with_comments(f, &arguments.as_node(), false, |f| {
            f.comma_separated(arguments.arguments().iter())
        });
    }
    if let Some(block_argument) = block_argument {
        if positional > 0 {
            f.b.text(",");
            f.b.line(SPACE);
        }
        f.node(block_argument);
    }
}

fn trailing_comma(f: &mut crate::format::Formatter<'_>) {
    if f.options.trailing_commas {
        f.if_break(|f| f.b.text(","), |_| {});
    }
}

pub fn forwarding_arguments_node(
    f: &mut crate::format::Formatter<'_>,
    _node: &ruby_prism::ForwardingArgumentsNode<'_>,
) {
    f.b.text("...");
}

pub fn forwarding_super_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::ForwardingSuperNode<'_>) {
    f.b.text("super");
    if let Some(block_node) = node.block() {
        block(f, &block_node, BlockStyle::Braces);
    }
}

pub fn hash_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::HashNode<'_>) {
    if node.elements().is_empty() {
        empty_container(f, "{", "}", &node.as_node());
        return;
    }
    f.group(|f| hash_contents(f, node));
}

/// `{ a: 1 }` without a group of its own, so the caller decides when it
/// breaks.
fn hash_contents(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::HashNode<'_>) {
    if node.elements().is_empty() {
        // An empty hash value opens across lines with its parent: `{\n}`.
        f.b.text("{");
        if !f.has_dangling(&node.as_node()) {
            f.b.line(SOFT);
        } else {
            f.indent(|f| dangling_lines(f, &node.as_node()));
            f.b.line(HARD);
        }
        f.b.text("}");
        return;
    }
    f.b.text("{");
    f.indent(|f| {
        f.b.line(SPACE);
        hash_elements(f, node.elements().iter().collect());
        trailing_comma(f);
        dangling_lines(f, &node.as_node());
    });
    f.b.line(SPACE);
    f.b.text("}");
}

pub fn keyword_hash_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::KeywordHashNode<'_>) {
    hash_elements(f, node.elements().iter().collect());
}

pub fn splat_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::SplatNode<'_>) {
    f.b.text("*");
    if let Some(expression) = node.expression() {
        f.node(&expression);
    }
}

pub fn super_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::SuperNode<'_>) {
    f.b.text("super");
    let (block_node, block_argument) = split_block(node.block());
    let arguments = node.arguments();
    let written = node.lparen_loc().is_some();
    let has_arguments = arguments.is_some() || block_argument.is_some();
    // Bare `super` forwards the caller's arguments and `super()` passes
    // none: only a `super` with arguments follows the policy.
    let parenthesised = if has_arguments {
        arguments_parenthesised(
            f,
            &node.as_node(),
            written,
            keyword_exempt(f, b"super"),
            arguments.as_ref(),
            node.block(),
        )
    } else {
        written
    };
    if parenthesised {
        paren_args(f, &node.as_node(), arguments.as_ref(), block_argument.as_ref());
    } else if written {
        f.group(|f| {
            wrapped_arguments(
                f,
                None,
                arguments.as_ref(),
                block_argument.as_ref(),
                Parens::Optional,
                true,
            )
        });
    } else if has_arguments {
        f.group(|f| {
            command_args(
                f,
                |f| f.b.text(" "),
                arguments.as_ref(),
                block_argument.as_ref(),
                usize::MAX,
            );
        });
    }
    if let Some(block_node) = block_node {
        let style = if parenthesised || arguments.is_some() {
            BlockStyle::Keywords
        } else {
            BlockStyle::Braces
        };
        block(f, &block_node, style);
    }
}

/// `yield a, b` gains parentheses when it breaks, or under the parentheses
/// policy; `yield(a, b)` keeps them. Neither takes a trailing comma.
pub fn yield_node(f: &mut crate::format::Formatter<'_>, node: &ruby_prism::YieldNode<'_>) {
    f.b.text("yield");
    let Some(arguments) = node.arguments() else {
        if node.lparen_loc().is_some() {
            f.b.text("()");
        }
        return;
    };
    let parenthesised = arguments_parenthesised(
        f,
        &node.as_node(),
        node.lparen_loc().is_some(),
        keyword_exempt(f, b"yield"),
        Some(&arguments),
        None,
    );
    let parens = if parenthesised { Parens::Fixed } else { Parens::Optional };
    f.group(|f| wrapped_arguments(f, None, Some(&arguments), None, parens, false));
}

/// `super` and `yield` are exempt from both policy values only by name.
fn keyword_exempt(f: &crate::format::Formatter<'_>, keyword: &[u8]) -> Exempt {
    let allowed = allowed_method(f, keyword);
    Exempt {
        require: allowed,
        omit: allowed,
    }
}
