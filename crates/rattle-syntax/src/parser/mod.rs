//! The parser: recursive descent over a pre-lexed token vector, building a
//! lossless `rowan` tree directly. See `rattle/compiler/syntax/specs/Grammar/`
//! for the grammar it follows.
//!
//! Conventions:
//! - Trivia are never stored as tokens of the parser. They are the gaps between
//!   significant tokens, and are emitted when the next node or token starts.
//! - Every loop that parses repeated things checks that it made progress, and
//!   bumps one token into an `ERROR` node if it did not.
//! - Recursion is bounded by `MAX_DEPTH`; past it the input is skipped into an
//!   `ERROR` node.

mod exprs;
mod extent;
mod items;
mod macro_text;
mod pats;
mod trees;
mod types;

use crate::lexer;
use crate::syntax_kind::{SyntaxKind, SyntaxKind::*};
use crate::SyntaxError;
use rowan::{Checkpoint, GreenNode, GreenNodeBuilder, TextRange, TextSize};

/// The tallest tree the parser builds. A chain `a + a + ...` nests one node per
/// link, and dropping or walking a tree that is thousands of nodes deep overflows
/// the stack, so a node that would be taller than this is left out (its children
/// stay in the parent) and an error is reported.
const MAX_HEIGHT: u32 = 2000;

/// Chains (operators, calls, paths) stop growing taller than this, which leaves
/// room above them for the nodes that hold them.
const MAX_CHAIN_HEIGHT: u32 = 1000;

/// How deep expressions, types, patterns, blocks and items may nest.
const MAX_DEPTH: u32 = 96;

/// A significant (non-trivia) token.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tok {
    kind: SyntaxKind,
    start: usize,
    end: usize,
    /// The lexer's message, for an `ERROR_TOKEN`.
    msg: Option<&'static str>,
}

pub(crate) struct Parser<'a> {
    text: &'a str,
    toks: Vec<Tok>,
    pos: usize,
    /// Text before this offset is in the builder already.
    emitted: usize,
    builder: GreenNodeBuilder<'static>,
    errors: Vec<SyntaxError>,
    depth: u32,
    /// Mirrors the builder's children: the height of each child of the open nodes.
    heights: Vec<u32>,
    /// Where the children of each explicitly opened node start in `heights`.
    opened: Vec<usize>,
    /// Whether the error for a node left out for its height was reported.
    reported_height: bool,
    /// Where the innermost enclosing function body, or item in a body, ends by the
    /// compiler's own scan. AnTT text cannot reach past it. Empty at file level.
    limits: Vec<usize>,
    /// Where the last block that closed ended; `None` if it did not close.
    block_end: Option<usize>,
}

/// Where a node started; see [`Parser::start`].
#[derive(Clone, Copy)]
pub(crate) struct Marker(Checkpoint, usize);

/// Parses a whole file.
pub(crate) fn parse_file(text: &str) -> (GreenNode, Vec<SyntaxError>) {
    let mut errors = Vec::new();
    let mut toks = Vec::new();
    for range in lexer::forbidden_chars(text) {
        errors.push(SyntaxError::new(lexer::FORBIDDEN_MESSAGE, range));
    }
    for token in lexer::lex(text) {
        if token.kind.is_trivia() {
            if let Some(message) = token.error {
                errors.push(SyntaxError::new(message, token.range));
            }
        } else {
            toks.push(Tok {
                kind: token.kind,
                start: usize::from(token.range.start()),
                end: usize::from(token.range.end()),
                msg: token.error,
            });
        }
    }
    let mut parser = Parser {
        text,
        toks,
        pos: 0,
        emitted: 0,
        builder: GreenNodeBuilder::new(),
        errors,
        depth: 0,
        heights: Vec::new(),
        opened: Vec::new(),
        reported_height: false,
        limits: Vec::new(),
        block_end: None,
    };
    parser.builder.start_node(SOURCE_FILE.into());
    parser.opened.push(0);
    parser.items_until(false);
    // Anything left (it cannot be, but a lossless tree must not rely on that).
    while parser.pos < parser.toks.len() {
        parser.err_bump("unexpected token");
    }
    parser.flush_trivia();
    parser.close_node();
    let green = parser.builder.finish();
    let mut errors = parser.errors;
    errors.sort_by_key(|e| (e.range.start(), e.range.end()));
    (green, errors)
}

impl<'a> Parser<'a> {
    // ---- extents ----

    /// The end of the innermost function body, or item in a body, that holds the
    /// current token by the compiler's own scan; the end of the text at file level.
    pub(crate) fn limit(&self) -> usize {
        self.limits.last().copied().unwrap_or(self.text.len())
    }

    // ---- lookahead ----

    pub(crate) fn nth(&self, n: usize) -> SyntaxKind {
        self.toks.get(self.pos + n).map_or(EOF, |t| t.kind)
    }

    pub(crate) fn cur(&self) -> SyntaxKind {
        self.nth(0)
    }

    pub(crate) fn at(&self, kind: SyntaxKind) -> bool {
        self.cur() == kind
    }

    pub(crate) fn at_eof(&self) -> bool {
        self.pos >= self.toks.len()
    }

    pub(crate) fn nth_text(&self, n: usize) -> &'a str {
        match self.toks.get(self.pos + n) {
            Some(t) => self.text.get(t.start..t.end).unwrap_or(""),
            None => "",
        }
    }

    /// Whether the `n`th token is the identifier `word` (a word that is a keyword
    /// only in some places).
    pub(crate) fn nth_is_word(&self, n: usize, word: &str) -> bool {
        self.nth(n) == IDENT && self.nth_text(n) == word
    }

    pub(crate) fn at_word(&self, word: &str) -> bool {
        self.nth_is_word(0, word)
    }

    /// The first byte of the current token, or 0.
    fn cur_byte(&self) -> u8 {
        self.toks
            .get(self.pos)
            .and_then(|t| self.text.as_bytes().get(t.start))
            .copied()
            .unwrap_or(0)
    }

    /// Whether the current token starts a line (no indentation).
    pub(crate) fn at_line_start(&self) -> bool {
        match self.toks.get(self.pos) {
            Some(t) => t.start == 0 || self.text.as_bytes().get(t.start - 1) == Some(&b'\n'),
            None => false,
        }
    }

    // ---- consuming ----

    /// Emits the trivia before the next token (or the rest of the text at the end).
    pub(crate) fn flush_trivia(&mut self) {
        let upto = self.toks.get(self.pos).map_or(self.text.len(), |t| t.start);
        if self.emitted < upto {
            for token in lexer::lex_range(self.text, self.emitted, upto) {
                let range = usize::from(token.range.start())..usize::from(token.range.end());
                if let Some(slice) = self.text.get(range) {
                    self.builder.token(token.kind.into(), slice);
                    self.heights.push(1);
                }
            }
            self.emitted = upto;
        }
    }

    /// Consumes the current token.
    pub(crate) fn bump(&mut self) {
        let Some(tok) = self.toks.get(self.pos).copied() else {
            return;
        };
        self.flush_trivia();
        if let Some(slice) = self.text.get(tok.start..tok.end) {
            self.builder.token(tok.kind.into(), slice);
            self.heights.push(1);
        }
        self.emitted = tok.end;
        self.pos += 1;
    }

    pub(crate) fn eat(&mut self, kind: SyntaxKind) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    /// Consumes the first byte of the current token as a token of kind `first`, and
    /// leaves the rest as the current token (`>>=` becomes `>` and `>=`).
    fn split_first_byte(&mut self, first: SyntaxKind) {
        let Some(tok) = self.toks.get(self.pos).copied() else {
            return;
        };
        self.flush_trivia();
        if let Some(slice) = self.text.get(tok.start..tok.start + 1) {
            self.builder.token(first.into(), slice);
            self.heights.push(1);
        }
        self.emitted = tok.start + 1;
        let rest = lexer::lex_range(self.text, tok.start + 1, tok.end);
        let kind = rest.first().map_or(ERROR_TOKEN, |t| t.kind);
        if let Some(slot) = self.toks.get_mut(self.pos) {
            slot.start = tok.start + 1;
            slot.kind = kind;
        }
    }

    /// Consumes one `byte` from the start of the current token. It may be a
    /// token of its own (`>`) or the first byte of a longer one (`>>`).
    pub(crate) fn eat_byte(&mut self, byte: u8, whole: SyntaxKind) -> bool {
        if self.at(whole) {
            self.bump();
            return true;
        }
        let multi = matches!(
            self.cur(),
            SHL | SHL_EQ | LE | SHR | SHR_EQ | GE | AMP_AMP | AMP_EQ | PIPE_PIPE | PIPE_EQ
        );
        if multi && self.cur_byte() == byte {
            self.split_first_byte(whole);
            return true;
        }
        false
    }

    /// Whether the current token starts with `>` (a `>` closes generic arguments).
    pub(crate) fn at_angle_end(&self) -> bool {
        self.at_eof() || matches!(self.cur(), GT | SHR | GE | SHR_EQ)
    }

    // ---- errors ----

    pub(crate) fn error(&mut self, message: impl Into<String>) {
        match self.toks.get(self.pos) {
            Some(t) => {
                let range = TextRange::new(to_size(t.start), to_size(t.end));
                // Text that is no token is best described by the lexer.
                match t.msg {
                    Some(lexer_message) => self.error_at(range, lexer_message),
                    None => self.error_at(range, message),
                }
            }
            None => {
                let end = to_size(self.text.len());
                self.error_at(TextRange::empty(end), message);
            }
        }
    }

    pub(crate) fn error_at(&mut self, range: TextRange, message: impl Into<String>) {
        if let Some(last) = self.errors.last() {
            if last.range.start() == range.start() {
                return;
            }
        }
        self.errors.push(SyntaxError::new(message, range));
    }

    /// Reports `expected X` unless the current token is `kind`.
    pub(crate) fn expect(&mut self, kind: SyntaxKind) -> bool {
        if self.eat(kind) {
            return true;
        }
        self.error(format!("expected {}", describe(kind)));
        false
    }

    /// Reports the current token as unexpected, and wraps it in an `ERROR` node.
    /// Always makes progress unless at the end.
    pub(crate) fn err_bump(&mut self, message: &str) {
        let Some(tok) = self.toks.get(self.pos).copied() else {
            self.error(message);
            return;
        };
        match tok.msg {
            Some(lexer_message) => self.error(lexer_message),
            None => self.error(message),
        }
        let m = self.start();
        self.bump();
        self.complete(m, ERROR);
    }

    // ---- nodes ----

    /// Starts a node here. Trivia before the next token stay outside of it.
    pub(crate) fn start(&mut self) -> Marker {
        self.flush_trivia();
        Marker(self.builder.checkpoint(), self.heights.len())
    }

    /// Wraps everything since `m` in a node of `kind`. Can be called again with
    /// the same marker to wrap the result once more.
    pub(crate) fn complete(&mut self, m: Marker, kind: SyntaxKind) {
        self.complete_up_to(m, kind, MAX_HEIGHT);
    }

    /// Like `complete`, for a link of a chain: it is left out when the node would
    /// be taller than `MAX_CHAIN_HEIGHT`.
    pub(crate) fn wrap(&mut self, m: Marker, kind: SyntaxKind) {
        self.complete_up_to(m, kind, MAX_CHAIN_HEIGHT);
    }

    fn complete_up_to(&mut self, m: Marker, kind: SyntaxKind, limit: u32) {
        let height = 1 + self
            .heights
            .get(m.1..)
            .unwrap_or(&[])
            .iter()
            .copied()
            .max()
            .unwrap_or(0);
        if height > limit {
            // Leave the children flat. Their heights collapse into one entry so that
            // the next link of a long chain does not scan them all again.
            self.heights.truncate(m.1);
            self.heights.push(height - 1);
            if !self.reported_height {
                self.reported_height = true;
                self.error("nested too deeply");
            }
            return;
        }
        self.builder.start_node_at(m.0, kind.into());
        self.builder.finish_node();
        self.heights.truncate(m.1);
        self.heights.push(height);
    }

    /// Opens a node that stays open until `close_node`.
    pub(crate) fn open_node(&mut self, kind: SyntaxKind) {
        self.flush_trivia();
        self.builder.start_node(kind.into());
        self.opened.push(self.heights.len());
    }

    /// Closes the innermost node opened by `open_node`.
    pub(crate) fn close_node(&mut self) {
        self.builder.finish_node();
        let start = self.opened.pop().unwrap_or(0).min(self.heights.len());
        let height = 1 + self
            .heights
            .get(start..)
            .unwrap_or(&[])
            .iter()
            .copied()
            .max()
            .unwrap_or(0);
        self.heights.truncate(start);
        self.heights.push(height);
    }

    // ---- depth ----

    /// Enters a recursive rule. When it is too deep, skips input into an `ERROR`
    /// node and returns false; the caller must then return without a leave.
    pub(crate) fn enter(&mut self) -> bool {
        if self.depth >= MAX_DEPTH {
            self.error("nested too deeply");
            self.skip_unit_as_error();
            return false;
        }
        self.depth += 1;
        true
    }

    pub(crate) fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    /// Skips one token, or one whole `(..)`, `[..]` or `{..}`, into an `ERROR` node.
    pub(crate) fn skip_unit_as_error(&mut self) {
        if self.at_eof() {
            return;
        }
        let m = self.start();
        if matches!(self.cur(), L_PAREN | L_BRACK | L_CURLY) {
            self.skip_group();
        } else {
            self.bump();
        }
        self.complete(m, ERROR);
    }

    /// Consumes a balanced group as plain tokens (no nodes inside).
    pub(crate) fn skip_group(&mut self) {
        let mut depth = 0usize;
        while !self.at_eof() {
            match self.cur() {
                L_PAREN | L_BRACK | L_CURLY => depth += 1,
                R_PAREN | R_BRACK | R_CURLY => depth = depth.saturating_sub(1),
                _ => {}
            }
            self.bump();
            if depth == 0 {
                break;
            }
        }
    }

    // ---- helpers shared by the grammar modules ----

    /// `name`: an identifier or `self`, `Self`, `crate`, `super`.
    pub(crate) fn at_name(&self) -> bool {
        matches!(
            self.cur(),
            IDENT | SELF_KW | SELF_TYPE_KW | CRATE_KW | SUPER_KW
        )
    }

    /// Parses a definition's name into a `NAME` node.
    pub(crate) fn name(&mut self, what: &str) -> bool {
        if self.at(IDENT) {
            let m = self.start();
            self.bump();
            self.complete(m, NAME);
            true
        } else {
            self.error(format!("expected {what}"));
            false
        }
    }

    /// Parses a reference to a name into a `NAME_REF` node.
    pub(crate) fn name_ref(&mut self) -> bool {
        if self.at_name() {
            let m = self.start();
            self.bump();
            self.complete(m, NAME_REF);
            true
        } else {
            self.error("expected a name");
            false
        }
    }

    /// Whether a contract clause starts here (`requires`, `ensures`, `ghost`,
    /// `for "..."`, and the words `always`, `canceled`, ...).
    pub(crate) fn at_clause(&self) -> bool {
        match self.cur() {
            REQUIRES_KW | ENSURES_KW | GHOST_KW => true,
            FOR_KW => self.nth(1) == STRING,
            IDENT => {
                matches!(
                    self.nth_text(0),
                    "always" | "canceled" | "panics_only_if" | "spec" | "total_if"
                ) && matches!(self.nth(1), L_CURLY | IDENT)
            }
            _ => false,
        }
    }

    pub(crate) fn at_logic(&self) -> bool {
        self.at_word("logic") && self.nth(1) == IDENT
    }
}

pub(crate) fn to_size(offset: usize) -> TextSize {
    TextSize::from(u32::try_from(offset).unwrap_or(u32::MAX))
}

/// How an error message names a token kind.
fn describe(kind: SyntaxKind) -> String {
    let text = match kind {
        L_PAREN => "`(`",
        R_PAREN => "`)`",
        L_BRACK => "`[`",
        R_BRACK => "`]`",
        L_CURLY => "`{`",
        R_CURLY => "`}`",
        SEMI => "`;`",
        COMMA => "`,`",
        COLON => "`:`",
        COLON_COLON => "`::`",
        EQ => "`=`",
        FAT_ARROW => "`=>`",
        ARROW => "`->`",
        LT => "`<`",
        GT => "`>`",
        BANG => "`!`",
        IDENT => "an identifier",
        STRING => "a string",
        LIFETIME => "a lifetime",
        NUMBER => "a number",
        FN_KW => "`fn`",
        IN_KW => "`in`",
        CRATE_KW => "`crate`",
        AS_KW => "`as`",
        PIPE => "`|`",
        _ => return format!("{kind:?}"),
    };
    text.to_string()
}
