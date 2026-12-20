// Adapted from rattle/compiler/syntax/expand/src/antt_text.rt of
// https://github.com/anthropics/rattle (Copyright 2026 Anthropic PBC,
// Apache-2.0). Modified: the scan was translated from Rattle to Rust and
// works on this crate's token kinds.

//! Finds the AnTT text among the tokens of a macro's rules or arguments, as the
//! expander does (`compiler/syntax/expand/src/antt_text.rt`), so that characters
//! of AnTT such as `≡` or `λ` are not taken for text that is no token.

use crate::syntax_kind::SyntaxKind::{self, *};

/// What the last tokens were.
#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    Other,
    Dollar,
    /// One that a name has to follow, such as `->`.
    Prefix,
    Fn,
    /// A clause's keyword, and its `*` if it has one.
    Keyword,
    /// `for`, in a function's header.
    For,
    Ghost,
    GhostName,
    Prove,
    /// A clause's label, the `:` or `=` of a ghost, or the `!` of a `prove!`.
    Opening,
    Text,
}

/// Goes by the tokens alone, since a rule need not parse.
pub(crate) struct Finder {
    after: After,
    /// How many brackets are open.
    depth: usize,
    /// That of the function's header that it is in. Only there does a word such as
    /// `spec` start a clause.
    header: Option<usize>,
}

impl Finder {
    pub(crate) fn new() -> Finder {
        Finder {
            after: After::Other,
            depth: 0,
            header: None,
        }
    }

    /// Whether a `{` here starts AnTT text.
    pub(crate) fn at_text(&self) -> bool {
        matches!(self.after, After::Keyword | After::Ghost | After::Opening)
    }

    /// Moves past the AnTT text, which is read apart from the tokens.
    pub(crate) fn pass_text(&mut self) {
        self.after = After::Text;
    }

    /// Moves past one token.
    pub(crate) fn pass(&mut self, kind: SyntaxKind, spelling: &str) {
        let after = self.after;
        let is_name = kind == IDENT;
        let is_in_header = self.header == Some(self.depth);

        if after == After::Fn && (is_name || spelling == "$") {
            self.header = Some(self.depth);
        } else if is_in_header && matches!(spelling, ";" | "{" | "}" | ")" | "]") {
            self.header = None;
        }
        match spelling {
            "(" | "[" | "{" => self.depth = self.depth.saturating_add(1),
            ")" | "]" | "}" => self.depth = self.depth.saturating_sub(1),
            _ => {}
        }

        self.after = match spelling {
            "$" => After::Dollar,
            _ if after == After::Dollar && is_name => After::Other,
            "prove" if !matches!(after, After::Keyword | After::Ghost) => After::Prove,
            "!" if after == After::Prove => After::Opening,
            ":" if after == After::GhostName => After::Opening,
            "->" | ":" | "::" | "+" | "&" | "const" | "dyn" | "impl" | "mut" => After::Prefix,
            _ if after == After::Prefix && is_name => After::Other,
            "fn" => After::Fn,
            "ensures" | "requires" => After::Keyword,
            "always" | "canceled" | "panics_only_if" | "spec" | "total_if" if is_in_header => {
                After::Keyword
            }
            "for" if is_in_header => After::For,
            _ if after == After::For && spelling.starts_with('"') => After::Opening,
            "ghost" if after != After::Dollar => After::Ghost,
            "*" if after == After::Keyword => After::Keyword,
            "=" if matches!(after, After::GhostName | After::Text) => After::Opening,
            _ if is_name && after == After::Keyword => After::Opening,
            _ if is_name && after == After::Ghost => After::GhostName,
            _ => After::Other,
        };
    }
}
