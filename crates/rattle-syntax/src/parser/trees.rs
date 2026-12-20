// `antt_end` is adapted from rattle/compiler/syntax/specs/AnttText.antt and
// rattle/compiler/syntax/src/antt_text.rt of https://github.com/anthropics/rattle
// (Copyright 2026 Anthropic PBC, Apache-2.0). Modified: translated from Rattle
// to Rust. The rest of this file follows the grammar specifications.

//! Token trees, attributes, contract clauses and AnTT text.

use super::macro_text::Finder;
use super::to_size;
use super::types::PathMode;
use super::Parser;
use crate::lexer;
use crate::syntax_kind::SyntaxKind::*;
use rowan::TextRange;

/// Brackets nest as nodes only this deep; deeper ones are plain tokens.
const MAX_TREE_DEPTH: usize = 256;

impl Parser<'_> {
    /// A balanced `( .. )`, `[ .. ]` or `{ .. }` as a `TOKEN_TREE`, with nested
    /// trees as nodes. Any closer closes the innermost opener, as the compiler's
    /// own scan does. A macro reads the tokens inside, so text that is no token is
    /// reported (a `$` and a `~` are tokens to a macro, and AnTT text is not read as
    /// tokens at all); how they fit together is not checked.
    pub(crate) fn token_tree(&mut self) {
        if !matches!(self.cur(), L_PAREN | L_BRACK | L_CURLY) {
            self.error("expected `(`, `[` or `{`");
            return;
        }
        self.open_node(TOKEN_TREE);
        let mut finder = Finder::new();
        // The tokens that start before this offset are AnTT text.
        let mut text_end = 0usize;
        let mut open = 0usize;
        let mut flat = 0usize;
        loop {
            let Some(tok) = self.toks.get(self.pos).copied() else {
                self.error("unclosed delimiter");
                break;
            };
            let spelling = self.text.get(tok.start..tok.end).unwrap_or("");
            let inside_text = tok.start < text_end;
            if !inside_text {
                if tok.kind == L_CURLY && finder.at_text() {
                    let all = self.text.as_bytes();
                    let bounded = all.get(..self.limit()).unwrap_or(all);
                    text_end = antt_end(bounded, tok.start).unwrap_or(0);
                    finder.pass_text();
                } else {
                    finder.pass(tok.kind, spelling);
                }
            }
            match tok.kind {
                L_PAREN | L_BRACK | L_CURLY => {
                    if open == 0 {
                        // The tree's own opener.
                        open = 1;
                    } else if open >= MAX_TREE_DEPTH {
                        flat += 1;
                    } else {
                        self.open_node(TOKEN_TREE);
                        open += 1;
                    }
                    self.bump();
                }
                R_PAREN | R_BRACK | R_CURLY => {
                    self.bump();
                    if flat > 0 {
                        flat -= 1;
                    } else {
                        self.close_node();
                        open -= 1;
                        if open == 0 {
                            return;
                        }
                    }
                }
                _ => {
                    if !inside_text && !matches!(spelling, "$" | "~") {
                        self.token_error();
                    }
                    self.bump();
                }
            }
        }
        for _ in 0..open {
            self.close_node();
        }
    }

    /// Reports the current token if it is text that is no token.
    fn token_error(&mut self) {
        let Some(tok) = self.toks.get(self.pos).copied() else {
            return;
        };
        if let Some(message) = tok.msg {
            self.error_at(
                TextRange::new(to_size(tok.start), to_size(tok.end)),
                message,
            );
        }
    }

    /// The group after the `!` of a macro call.
    pub(crate) fn macro_group(&mut self) {
        self.token_tree();
    }

    // ---- attributes ----

    /// Hints: the attributes that say nothing of what a program means, such as
    /// `#[allow(unused)]`. Where no other attribute may stand (before a statement, a
    /// match arm, a parameter, a field of a literal or of a pattern, a closure), the
    /// grammar reads these and no others (`specs/Hints.antt`). A hint that is
    /// followed by a quoted token is not one, since that token may be a prefix
    /// that the lexer does not know (`#[allow(a)] 'x' => ..`).
    pub(crate) fn hints(&mut self, is_closure: bool) {
        while self.at(POUND) && self.hint_end(is_closure).is_some() {
            self.attr();
        }
    }

    /// The index, relative to the current token, past the hint that starts here.
    fn hint_end(&self, is_closure: bool) -> Option<usize> {
        let bracket = if self.nth(1) == BANG { 2 } else { 1 };
        if self.nth(bracket) != L_BRACK {
            return None;
        }
        let name = bracket + 1;
        let word = self.nth_text(name);
        let tool = matches!(word, "clippy" | "diagnostic" | "rattlefmt")
            && self.nth(name + 1) == COLON_COLON;
        let lint = matches!(word, "allow" | "deny" | "expect" | "forbid" | "warn");
        let plain = self.nth(name + 1) != COLON_COLON
            && (lint || word == "doc" || (is_closure && matches!(word, "cold" | "inline")));
        if !(tool || plain) {
            return None;
        }
        let mut i = name;
        loop {
            if self.at_stray(i) {
                return None;
            }
            if self.nth(i) == R_BRACK {
                return Some(i + 1);
            }
            i += 1;
        }
    }

    /// A hint holds none of these, so it can't hide code or a contract.
    fn at_stray(&self, i: usize) -> bool {
        let kind = self.nth(i);
        let delimiter = matches!(
            kind,
            EOF | ERROR_TOKEN | L_BRACK | L_CURLY | R_CURLY | POUND
        );
        let prefix =
            matches!(self.nth(i + 1), STRING | CHAR) && !matches!(kind, EQ | L_PAREN | COMMA);
        let word = self.nth_text(i);
        let real = matches!(word, "derive" | "global_allocator" | "test");
        let mark = matches!(word, "never_panics" | "partial" | "total" | "unconfined");
        delimiter || prefix || real || mark
    }

    /// Outer attributes: `#[..]`.
    pub(crate) fn attrs(&mut self) {
        while self.at(POUND) && self.nth(1) == L_BRACK {
            self.attr();
        }
    }

    /// `#[..]` or `#![..]`. The tokens inside are a path and either `= expr` or a
    /// token tree.
    pub(crate) fn attr(&mut self) {
        let m = self.start();
        self.bump();
        self.eat(BANG);
        if !self.eat(L_BRACK) {
            self.error("expected `[`");
            self.complete(m, ATTR);
            return;
        }
        if self.at(UNSAFE_KW) && self.nth(1) == L_PAREN {
            self.bump();
            self.token_tree();
        } else if self.at_path_start() && !self.at(LT) {
            self.path(PathMode::Expr);
            if self.eat(EQ) {
                self.expr();
            } else if matches!(self.cur(), L_PAREN | L_BRACK | L_CURLY) {
                self.token_tree();
            }
        }
        if !self.at(R_BRACK) {
            self.error("expected `]`");
            let e = self.start();
            let before = self.pos;
            while !self.at(R_BRACK) && !self.at_eof() && !matches!(self.cur(), SEMI | R_CURLY) {
                if matches!(self.cur(), L_PAREN | L_BRACK | L_CURLY) {
                    self.skip_group();
                } else {
                    self.bump();
                }
            }
            if self.pos > before {
                self.complete(e, ERROR);
            }
        }
        self.eat(R_BRACK);
        self.complete(m, ATTR);
    }

    // ---- contract clauses ----

    /// `requires { .. }`, `ensures name { .. }`, `requires* { .. }`,
    /// `ghost x: { .. }`, `for "isa" { .. }`, `always io { .. }`, ...
    pub(crate) fn contract_clause(&mut self) {
        let m = self.start();
        match self.cur() {
            GHOST_KW => {
                self.bump();
                self.name("a name");
                self.expect(COLON);
            }
            FOR_KW => {
                self.bump();
                self.eat(STRING);
            }
            _ => {
                self.bump();
                self.eat(STAR);
                if self.at(IDENT) {
                    self.name("a name");
                }
            }
        }
        self.antt_body();
        self.complete(m, CONTRACT_CLAUSE);
    }

    /// Zero or more contract clauses.
    pub(crate) fn contract_clauses(&mut self) {
        while self.at_clause() {
            self.contract_clause();
        }
    }

    /// A `{ .. }` of AnTT text as a `CONTRACT_BODY` holding its tokens. Where it
    /// ends is decided by AnTT's own rules (comments `--` and `{- -}`, strings and
    /// escaped names hide braces), not by Rattle's.
    pub(crate) fn antt_body(&mut self) {
        if !self.at(L_CURLY) {
            self.error("expected `{`");
            return;
        }
        let Some(open) = self.toks.get(self.pos).copied() else {
            return;
        };
        let m = self.start();
        let limit = self.limit();
        let bounded = self
            .text
            .as_bytes()
            .get(..limit)
            .unwrap_or(self.text.as_bytes());
        match antt_end(bounded, open.start) {
            None => {
                // AnTT text that never ends: report it at its brace, and read as far
                // as Rattle's own braces go so that the rest of the file survives.
                let range = TextRange::new(to_size(open.start), to_size(open.end));
                self.error_at(range, "this brace is never closed");
                self.skip_group();
            }
            Some(end) => {
                // Text of several lines starts below its brace, which keeps its columns.
                let after = self.text.as_bytes().get(open.start + 1).copied();
                let inner = self.text.as_bytes().get(open.start..end).unwrap_or(&[]);
                if !matches!(after, Some(b'\n' | b'\r')) && inner.contains(&b'\n') {
                    let range = TextRange::new(to_size(open.start), to_size(open.end));
                    self.error_at(range, "antt text of several lines must start below its `{`");
                }
                let target = self.align_close(end);
                while self.pos < target {
                    self.bump();
                }
                self.bump();
            }
        }
        self.complete(m, CONTRACT_BODY);
    }

    /// Makes the `}` at `end - 1` a token of its own, re-lexing around it if the
    /// Rattle lexer read across it. Returns its index.
    fn align_close(&mut self, end: usize) -> usize {
        let close = end - 1;
        let tail = self.toks.get(self.pos..).unwrap_or(&[]);
        let j = self.pos + tail.partition_point(|t| t.end <= close);
        let aligned = self
            .toks
            .get(j)
            .is_some_and(|t| t.start == close && t.end == end && t.kind == R_CURLY);
        if aligned {
            return j;
        }
        let from = j
            .checked_sub(1)
            .and_then(|i| self.toks.get(i))
            .map_or(close, |t| t.end)
            .min(close);
        self.toks.truncate(j);
        let mut inside = lexer::lex_range(self.text, from, close);
        let after = lexer::lex_range(self.text, end, self.text.len());
        let to_tok = |t: lexer::Token| super::Tok {
            kind: t.kind,
            start: usize::from(t.range.start()),
            end: usize::from(t.range.end()),
            msg: t.error,
        };
        inside.retain(|t| !t.kind.is_trivia());
        self.toks.extend(inside.into_iter().map(to_tok));
        let at = self.toks.len();
        self.toks.push(super::Tok {
            kind: R_CURLY,
            start: close,
            end,
            msg: None,
        });
        self.toks.extend(
            after
                .into_iter()
                .filter(|t| !t.kind.is_trivia())
                .map(to_tok),
        );
        at
    }
}

#[derive(Clone, Copy)]
enum Mode {
    Gap,
    Word,
    Block(u32),
    Line,
    Str,
    Escaped,
}

/// The index past the `}` that closes the `{` at `open`, following
/// `specs/AnttText.antt`.
pub(crate) fn antt_end(bytes: &[u8], open: usize) -> Option<usize> {
    let get = |i: usize| bytes.get(i).copied().unwrap_or(0);
    let mut mode = Mode::Gap;
    let mut depth = 1usize;
    let mut ignored = 0usize;
    let mut i = open + 1;
    while i < bytes.len() {
        if ignored > 0 {
            ignored -= 1;
            i += 1;
            continue;
        }
        let (first, second, third) = (get(i), get(i + 1), get(i + 2));
        let code = matches!(mode, Mode::Gap | Mode::Word);
        let opens = code && first == b'{' && second != b'-';
        let closes = code && first == b'}';
        let (next, skip) = antt_step(mode, first, second, third, literal_len(&get, i));
        if opens {
            depth += 1;
        } else if closes {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        }
        mode = next;
        ignored = skip;
        i += 1;
    }
    None
}

fn step_in_word(first: u8, second: u8, third: u8) -> (Mode, usize) {
    if first == b'{' && second == b'-' {
        (Mode::Block(0), 1)
    } else if first == b'"' {
        (Mode::Str, 0)
    } else if first == 0xc2 && second == 0xab {
        (Mode::Escaped, 1)
    } else if first == 0xe2 && second == 0xa6 && (third == 0x83 || third == 0x84) {
        (Mode::Gap, 2)
    } else if first == b'.' && second == b'b' && third == 0x27 {
        (Mode::Word, 0)
    } else if b" \n(){}.;,@".contains(&first) {
        (Mode::Gap, 0)
    } else {
        (Mode::Word, 0)
    }
}

fn antt_step(mode: Mode, first: u8, second: u8, third: u8, literal: usize) -> (Mode, usize) {
    match mode {
        Mode::Gap => {
            if first == b'-' && second == b'-' {
                (Mode::Line, 0)
            } else if literal != 0 {
                (Mode::Word, literal)
            } else {
                step_in_word(first, second, third)
            }
        }
        Mode::Word => step_in_word(first, second, third),
        Mode::Block(outer) => {
            if first == b'{' && second == b'-' {
                (Mode::Block(outer + 1), 1)
            } else if first == b'-' && second == b'}' {
                (
                    if outer == 0 {
                        Mode::Gap
                    } else {
                        Mode::Block(outer - 1)
                    },
                    1,
                )
            } else {
                (Mode::Block(outer), 0)
            }
        }
        Mode::Line => (
            if first == b'\n' {
                Mode::Gap
            } else {
                Mode::Line
            },
            0,
        ),
        Mode::Str => {
            if first == b'\n' || first == b'"' {
                (Mode::Gap, 0)
            } else {
                (Mode::Str, usize::from(first == b'\\' && second != b'\n'))
            }
        }
        Mode::Escaped => {
            if first == b'\n' {
                (Mode::Gap, 0)
            } else if first == 0xc2 && second == 0xbb {
                (Mode::Gap, 1)
            } else {
                (Mode::Escaped, 0)
            }
        }
    }
}

/// How many bytes lie between a byte literal's `b` and its closing quote, or 0.
fn literal_len(get: &impl Fn(usize) -> u8, start: usize) -> usize {
    let ends_word = |at: usize| {
        let (f, s, t) = (get(at), get(at + 1), get(at + 2));
        b" \n(){}.;,@\"".contains(&f)
            || f == 0xc2 && (s == 0xab || s == 0xbb)
            || f == 0xe2 && s == 0xa6 && (t == 0x83 || t == 0x84)
    };
    let closes = |at: usize| get(at) == 0x27 && ends_word(at + 1);
    let third = get(start + 2);
    if get(start) != b'b' || get(start + 1) != 0x27 {
        0
    } else if (b' '..=b'~').contains(&third) && third != 0x27 && third != b'\\' && closes(start + 3)
    {
        2
    } else if third == b'\\' && b"\\\"'nrt0".contains(&get(start + 3)) && closes(start + 4) {
        3
    } else {
        0
    }
}
