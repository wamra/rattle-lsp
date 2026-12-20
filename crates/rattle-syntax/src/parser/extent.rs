// Adapted from rattle/compiler/syntax/src/parser/item_text.rt and the scans of
// rattle/compiler/syntax/specs/ItemText.antt of https://github.com/anthropics/rattle
// (Copyright 2026 Anthropic PBC, Apache-2.0). Modified: translated from Rattle
// to Rust and rewritten to work on a window of source text.

//! Where a function body and an item in a body end, as the compiler's own scans
//! read them (`specs/Tokens.antt`, `specs/ItemText.antt`).
//!
//! The compiler delimits a function's body by counting braces, before it reads
//! what is inside (and an item in a body by `ItemText`, which counts brackets of
//! every kind). The parser here reads the body structurally in one pass, so its
//! end can differ from the compiler's when the text is AnTT with an unbalanced
//! brace in a comment; this module computes the compiler's end so that the
//! difference is reported, and so that AnTT text cannot reach beyond it.

use crate::lexer;
use crate::syntax_kind::{SyntaxKind, SyntaxKind::*};

/// The index past the closer of the bracket that starts at `open`, counting only
/// braces (`only_braces`) or brackets of every kind. Comments, quoted tokens and
/// raw strings count as one unit. `None` if it is never closed within `bytes`.
pub(crate) fn close(bytes: &[u8], open: usize, only_braces: bool) -> Option<usize> {
    let mut depth = 1usize;
    let mut i = open + 1;
    while let Some(&byte) = bytes.get(i) {
        let opens = byte == b'{' || (!only_braces && matches!(byte, b'(' | b'['));
        let closes = byte == b'}' || (!only_braces && matches!(byte, b')' | b']'));
        if opens {
            depth += 1;
            i += 1;
        } else if closes {
            if depth == 1 {
                return Some(i + 1);
            }
            depth -= 1;
            i += 1;
        } else {
            i += lexer::unit_len(bytes, i);
        }
    }
    None
}

/// A token for the item scan: its kind, and where its text is.
#[derive(Clone, Copy)]
struct Piece {
    kind: SyntaxKind,
    start: usize,
    end: usize,
}

/// The tokens of `text[from..to]`, without trivia.
struct Skim<'a> {
    text: &'a str,
    pieces: Vec<Piece>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Modifiers,
    Header,
    Signature,
    Clause,
    BeforeType,
    ToSemicolon,
}

impl<'a> Skim<'a> {
    fn new(text: &'a str, from: usize, to: usize) -> Skim<'a> {
        let pieces = lexer::lex_range(text, from, to)
            .into_iter()
            .filter(|t| !t.kind.is_trivia())
            .map(|t| Piece {
                kind: t.kind,
                start: usize::from(t.range.start()),
                end: usize::from(t.range.end()),
            })
            .collect();
        Skim { text, pieces }
    }

    /// The kind of the `i`th token; `EOF` past the end.
    fn kind(&self, i: usize) -> SyntaxKind {
        self.pieces.get(i).map_or(EOF, |p| p.kind)
    }

    fn word(&self, i: usize) -> &str {
        self.pieces
            .get(i)
            .and_then(|p| self.text.get(p.start..p.end))
            .unwrap_or("")
    }

    fn quoted(&self, i: usize) -> bool {
        matches!(self.kind(i), STRING | CHAR)
    }

    /// The index past the token at `i`, or past the bracket group that starts there.
    fn after_tree(&self, i: usize) -> usize {
        if matches!(self.kind(i), L_PAREN | L_BRACK | L_CURLY) {
            let mut depth = 0usize;
            let mut j = i;
            while j < self.pieces.len() {
                match self.kind(j) {
                    L_PAREN | L_BRACK | L_CURLY => depth += 1,
                    R_PAREN | R_BRACK | R_CURLY => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            return j + 1;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
        }
        i + 1
    }

    fn at_clause(&self, i: usize) -> bool {
        match self.kind(i) {
            REQUIRES_KW | ENSURES_KW | GHOST_KW => true,
            FOR_KW => self.quoted(i + 1),
            IDENT => {
                matches!(
                    self.word(i),
                    "always" | "canceled" | "panics_only_if" | "spec" | "total_if"
                ) && matches!(self.kind(i + 1), L_CURLY | IDENT)
            }
            _ => false,
        }
    }

    fn ends_in_semicolon(&self, i: usize) -> bool {
        match self.kind(i) {
            USE_KW | TYPE_KW | STATIC_KW => true,
            CONST_KW => matches!(self.kind(i + 1), IDENT | UNDERSCORE),
            _ => false,
        }
    }

    fn at_function(&self, i: usize) -> bool {
        self.kind(i) == FN_KW && self.kind(i + 1) == IDENT
    }

    fn precedes_type(&self, i: usize) -> bool {
        matches!(
            self.kind(i),
            ARROW | COLON_COLON | AMP | AMP_AMP | MUT_KW | CONST_KW
        )
    }

    fn next_part(&self, part: Part, i: usize) -> Part {
        match part {
            Part::Modifiers => {
                if self.ends_in_semicolon(i) {
                    Part::ToSemicolon
                } else if self.at_function(i) {
                    Part::Signature
                } else if matches!(self.kind(i), IDENT | IMPL_KW | EXTERN_KW) {
                    Part::Header
                } else {
                    Part::Modifiers
                }
            }
            Part::Header => {
                if self.at_function(i) {
                    Part::Signature
                } else {
                    Part::Header
                }
            }
            Part::Signature => {
                if self.at_clause(i) {
                    Part::Clause
                } else if self.precedes_type(i) {
                    Part::BeforeType
                } else {
                    Part::Signature
                }
            }
            Part::BeforeType => {
                if self.precedes_type(i) || self.kind(i) == LIFETIME {
                    Part::BeforeType
                } else {
                    Part::Signature
                }
            }
            Part::Clause => {
                if self.kind(i) == L_CURLY {
                    Part::Signature
                } else {
                    Part::Clause
                }
            }
            Part::ToSemicolon => Part::ToSemicolon,
        }
    }

    /// Braces end a header's item, unless they are a const argument.
    fn at_header_end(&self, i: usize) -> bool {
        if self.kind(i) == SEMI {
            return true;
        }
        if self.kind(i) != L_CURLY {
            return false;
        }
        let after = self.after_tree(i);
        let starts_gt = matches!(self.kind(after), GT | SHR | GE | SHR_EQ);
        !(starts_gt || self.kind(after) == COMMA)
    }

    fn at_last_tree(&self, part: Part, i: usize) -> bool {
        match part {
            Part::Header | Part::Signature => self.at_header_end(i),
            _ => self.kind(i) == SEMI,
        }
    }

    /// The index past the item that starts at `i`; `Err(true)` if the text ends
    /// first, `Err(false)` if a `}` comes first.
    fn after_item(&self, mut i: usize) -> Result<usize, bool> {
        let mut part = Part::Modifiers;
        loop {
            match self.kind(i) {
                R_CURLY => return Err(false),
                EOF => return Err(true),
                _ => {}
            }
            if self.at_last_tree(part, i) {
                return Ok(self.after_tree(i));
            }
            part = self.next_part(part, i);
            i = self.after_tree(i);
        }
    }
}

/// Where the item that starts at byte `start` ends within `text[..limit]`, as the
/// compiler skips an item in a body. `None` if no `;` or braces end it.
///
/// Only as much text is read as the item needs, so that a body with many items is
/// not read again for each of them.
pub(crate) fn item_end(text: &str, start: usize, limit: usize) -> Option<usize> {
    let mut window = 2048usize;
    loop {
        let to = start.saturating_add(window).min(limit);
        let whole = to >= limit;
        let skim = Skim::new(text, start, to);
        match skim.after_item(0) {
            // A tree that touches the end of the window may be cut short.
            Ok(after) if whole || after < skim.pieces.len() => {
                return after
                    .checked_sub(1)
                    .and_then(|last| skim.pieces.get(last))
                    .map(|p| p.end);
            }
            Err(false) => return None,
            Err(true) if whole => return None,
            _ => window = window.saturating_mul(4),
        }
    }
}
