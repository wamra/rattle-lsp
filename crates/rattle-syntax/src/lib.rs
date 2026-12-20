//! Lexer and tolerant, lossless parser for Rattle (`.rt`) source.
//!
//! The design follows rust-analyzer: a lossless `rowan` tree that keeps every
//! byte (whitespace and comments included), and a parser that never fails. On
//! any input it terminates, reports [`SyntaxError`]s, and recovers at item and
//! statement boundaries so that one broken function does not spoil the rest of
//! the file.
//!
//! ```
//! let parse = rattle_syntax::parse("fn main() { let x = 1; }");
//! assert!(parse.errors().is_empty());
//! assert_eq!(parse.syntax().text().to_string(), "fn main() { let x = 1; }");
//! ```
//!
//! The grammar comes from the compiler's own specification
//! (`rattle/compiler/syntax/specs` upstream). Two choices are worth knowing:
//!
//! - The text of contract clauses (`requires { .. }`, `ensures name { .. }`,
//!   `ghost x: { .. }`, `prove! { .. }`, `ghost { .. };`) is AnTT, not Rattle.
//!   It is kept as tokens inside a `CONTRACT_BODY` node; where it ends follows
//!   AnTT's rules for comments, strings and escaped names.
//! - A pattern that is a single name is an `IDENT_PAT` with a `NAME`, since only
//!   name resolution can tell a binding from a constant or a unit variant.

pub mod ast;
mod lexer;
mod parser;
mod syntax_kind;

pub use lexer::{is_word_byte, lex, Token};
pub use rowan::{TextRange, TextSize};
pub use syntax_kind::{RattleLanguage, SyntaxElement, SyntaxKind, SyntaxNode, SyntaxToken};

use rowan::GreenNode;

/// A syntax error and where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntaxError {
    /// What is wrong.
    pub message: String,
    /// The offending text; empty at the end of the input.
    pub range: TextRange,
}

impl SyntaxError {
    pub(crate) fn new(message: impl Into<String>, range: TextRange) -> Self {
        SyntaxError {
            message: message.into(),
            range,
        }
    }
}

impl std::fmt::Display for SyntaxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.range, self.message)
    }
}

/// The result of parsing: a tree that holds all of the input, and the errors found.
#[derive(Clone, Debug)]
pub struct Parse {
    green: GreenNode,
    errors: Vec<SyntaxError>,
}

impl Parse {
    /// The root of the tree (a `SOURCE_FILE`). Its text is the input, byte for byte.
    pub fn syntax(&self) -> SyntaxNode {
        SyntaxNode::new_root(self.green.clone())
    }

    /// The syntax errors, ordered by position.
    pub fn errors(&self) -> &[SyntaxError] {
        &self.errors
    }

    /// The root as a typed node.
    pub fn tree(&self) -> ast::SourceFile {
        <ast::SourceFile as ast::AstNode>::cast(self.syntax()).unwrap_or_else(|| {
            // The root is always a `SOURCE_FILE`; this keeps the API total.
            ast::SourceFile::empty()
        })
    }
}

/// Parses `text`. Never fails and never panics; the tree always spans all of `text`.
///
/// Texts of 4 GiB or more are not supported (offsets are 32 bits); such a text
/// is returned as one error node.
pub fn parse(text: &str) -> Parse {
    if u32::try_from(text.len()).is_err() {
        return Parse {
            green: GreenNode::new(SyntaxKind::SOURCE_FILE.into(), std::iter::empty()),
            errors: vec![SyntaxError::new(
                "the file is too large (4 GiB or more)",
                TextRange::empty(TextSize::from(0)),
            )],
        };
    }
    let (green, errors) = parser::parse_file(text);
    Parse { green, errors }
}

/// An indented dump of a tree, one node or token per line, for tests:
/// `FN@0..12`, `  IDENT@3..4 "f"`.
pub fn debug_tree(node: &SyntaxNode) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    let mut depth = 0usize;
    for event in node.preorder_with_tokens() {
        match event {
            rowan::WalkEvent::Enter(element) => {
                let indent = "  ".repeat(depth);
                match &element {
                    rowan::NodeOrToken::Node(n) => {
                        let _ = writeln!(out, "{indent}{:?}@{:?}", n.kind(), n.text_range());
                    }
                    rowan::NodeOrToken::Token(t) => {
                        let _ = writeln!(
                            out,
                            "{indent}{:?}@{:?} {:?}",
                            t.kind(),
                            t.text_range(),
                            t.text()
                        );
                    }
                }
                depth += 1;
            }
            rowan::WalkEvent::Leave(_) => depth = depth.saturating_sub(1),
        }
    }
    out
}

#[cfg(test)]
mod tests;
