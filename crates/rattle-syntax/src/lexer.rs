// The keyword table of `keyword_kind` is adapted from
// rattle/compiler/syntax/src/keyword.rt of https://github.com/anthropics/rattle
// (Copyright 2026 Anthropic PBC, Apache-2.0). Modified: translated from Rattle
// to Rust. The rest of this file follows specs/Tokens.antt.

//! The lexer. It follows `rattle/compiler/syntax/specs/Tokens.antt`.
//!
//! It is lossless (the texts of all tokens, trivia included, concatenate to the
//! input) and total: input that is no token becomes `ERROR_TOKEN`.

use crate::syntax_kind::SyntaxKind::{self, *};
use rowan::{TextRange, TextSize};

/// One token of the source, trivia included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    /// What the token is.
    pub kind: SyntaxKind,
    /// Where it is.
    pub range: TextRange,
    /// Set when the text is malformed: an unclosed comment or quote, or a
    /// character that starts no token.
    pub error: Option<&'static str>,
}

/// Splits `text` into tokens, trivia included. Never fails and never panics.
pub fn lex(text: &str) -> Vec<Token> {
    lex_range(text, 0, text.len())
}

/// Lexes `text[start..end]`, treating `end` as the end of the input.
pub(crate) fn lex_range(text: &str, start: usize, end: usize) -> Vec<Token> {
    let end = end.min(text.len());
    let mut lexer = Lexer {
        bytes: text.as_bytes(),
        pos: start.min(end),
        end,
    };
    let mut tokens = Vec::new();
    let mut previous = EOF;
    while lexer.pos < lexer.end {
        let from = lexer.pos;
        let (kind, error) = lexer.next(previous == DOT);
        debug_assert!(lexer.pos > from);
        if lexer.pos <= from {
            lexer.pos = from + 1;
        }
        tokens.push(Token {
            kind,
            range: TextRange::new(to_size(from), to_size(lexer.pos)),
            error,
        });
        if !kind.is_trivia() {
            previous = kind;
        }
    }
    tokens
}

fn to_size(offset: usize) -> TextSize {
    TextSize::from(u32::try_from(offset).unwrap_or(u32::MAX))
}

/// The length of the comment, string, character or raw string that starts at `at`,
/// or 1, as the compiler's brace scan steps over it (`unit_len` in
/// `specs/Tokens.antt`). An unclosed comment or raw string takes the rest of the text.
pub(crate) fn unit_len(bytes: &[u8], at: usize) -> usize {
    let rest = bytes.len().saturating_sub(at).max(1);
    let mut lexer = Lexer {
        bytes,
        pos: at,
        end: bytes.len(),
    };
    match bytes.get(at).copied() {
        Some(b'/') => match bytes.get(at + 1).copied() {
            Some(b'/') => bytes
                .get(at..)
                .and_then(|tail| tail.iter().position(|&b| b == b'\n'))
                .unwrap_or(rest),
            Some(b'*') => lexer.block_comment_end(at).map_or(rest, |end| end - at),
            _ => 1,
        },
        Some(b'"' | b'\'') => {
            lexer.quoted(at);
            lexer.pos.saturating_sub(at).max(1)
        }
        Some(b'r') => match lexer.raw_start(at) {
            Some((after, hashes)) => lexer
                .raw_end(after + hashes, hashes)
                .map_or(rest, |end| end - at),
            None => 1,
        },
        _ => 1,
    }
}

/// The message for a character that a file may not hold.
pub(crate) const FORBIDDEN_MESSAGE: &str = "a source file can't hold this character";

/// The ranges of the characters that a file may not hold anywhere, comments and
/// strings included (`specs/Characters.antt`): the ASCII controls except a tab, a
/// line feed and a carriage return before a line feed, the C1 controls, and the
/// invisible formatting and direction characters that could make a contract look
/// unlike how it parses.
pub(crate) fn forbidden_chars(text: &str) -> Vec<TextRange> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let first = bytes.get(i).copied().unwrap_or(0);
        let second = bytes.get(i + 1).copied().unwrap_or(0);
        let third = bytes.get(i + 2).copied().unwrap_or(0);
        let len = if first < 0x20 || first == 0x7f {
            let layout = first == b'\t' || first == b'\n' || (first == b'\r' && second == b'\n');
            if layout {
                0
            } else {
                1
            }
        } else if first == 0xc2 && (0x80..=0x9f).contains(&second)
            || first == 0xd8 && second == 0x9c
        {
            2
        } else if first == 0xe2
            && (second == 0x80
                && ((0x8b..=0x8f).contains(&third) || (0xa8..=0xae).contains(&third))
                || second == 0x81 && (0xa6..=0xa9).contains(&third))
        {
            3
        } else {
            0
        };
        if len > 0 {
            found.push(TextRange::new(to_size(i), to_size(i + len)));
            i += len;
        } else {
            i += 1;
        }
    }
    found
}

struct Lexer<'a> {
    bytes: &'a [u8],
    pos: usize,
    end: usize,
}

/// Whether `byte` can be part of an identifier or a number: an ASCII letter, digit or `_`.
pub fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

impl Lexer<'_> {
    /// The byte at `index`, or 0 past the end.
    fn at(&self, index: usize) -> u8 {
        if index < self.end {
            self.bytes.get(index).copied().unwrap_or(0)
        } else {
            0
        }
    }

    fn word_end(&self, mut index: usize) -> usize {
        while index < self.end && is_word_byte(self.at(index)) {
            index += 1;
        }
        index
    }

    /// Reads one token and moves past it. `after_dot` makes a number a field index.
    fn next(&mut self, after_dot: bool) -> (SyntaxKind, Option<&'static str>) {
        let start = self.pos;
        let first = self.at(start);
        if is_whitespace(first) {
            while is_whitespace(self.at(self.pos)) {
                self.pos += 1;
            }
            return (WHITESPACE, None);
        }
        if first == b'/' && self.at(start + 1) == b'/' {
            let doc = (self.at(start + 2) == b'/' && self.at(start + 3) != b'/')
                || self.at(start + 2) == b'!';
            while self.pos < self.end && self.at(self.pos) != b'\n' {
                self.pos += 1;
            }
            return (if doc { DOC_COMMENT } else { LINE_COMMENT }, None);
        }
        if first == b'/' && self.at(start + 1) == b'*' {
            return match self.block_comment_end(start) {
                Some(end) => {
                    self.pos = end;
                    (BLOCK_COMMENT, None)
                }
                None => {
                    self.pos = self.end;
                    (BLOCK_COMMENT, Some("unterminated block comment"))
                }
            };
        }
        if first.is_ascii_digit() {
            self.pos = if after_dot {
                self.word_end(start)
            } else {
                self.number_end(start)
            };
            return (NUMBER, None);
        }
        if first == b'"' || first == b'\'' {
            return self.quoted(start);
        }
        if is_word_byte(first) {
            return self.word_like(start);
        }
        if first < 0x80 {
            if let Some((kind, len)) = self.punctuation(start) {
                self.pos = start + len;
                return (kind, None);
            }
            self.pos = start + 1;
            return (ERROR_TOKEN, Some("no token starts with this character"));
        }
        // A run of non-ASCII bytes is one token, so no token splits a character.
        while self.pos < self.end && self.at(self.pos) >= 0x80 {
            self.pos += 1;
        }
        (ERROR_TOKEN, Some("no token starts with this character"))
    }

    /// The index past the `*/` that closes the nested comment at `start`.
    fn block_comment_end(&self, start: usize) -> Option<usize> {
        let mut depth = 1usize;
        let mut i = start + 2;
        while i < self.end {
            let a = self.at(i);
            let b = self.at(i + 1);
            if a == b'/' && b == b'*' {
                depth += 1;
                i += 2;
            } else if a == b'*' && b == b'/' {
                depth -= 1;
                i += 2;
                if depth == 0 {
                    return Some(i);
                }
            } else {
                i += 1;
            }
        }
        None
    }

    fn decimal_end(&self, mut index: usize) -> usize {
        while self.at(index).is_ascii_digit() || self.at(index) == b'_' {
            index += 1;
        }
        index
    }

    /// A number's digits, fraction, exponent and suffix.
    fn number_end(&self, start: usize) -> usize {
        let whole = self.decimal_end(start);
        let has_fraction = self.at(whole) == b'.' && self.at(whole + 1).is_ascii_digit();
        let end = if has_fraction {
            self.decimal_end(whole + 1)
        } else {
            whole
        };
        let later = self.at(whole + 1);
        let last_point = self.at(whole) == b'.' && later != b'.' && !is_word_byte(later);
        let signed_exponent =
            matches!(self.at(end), b'e' | b'E') && matches!(self.at(end + 1), b'+' | b'-');
        if last_point {
            whole + 1
        } else if signed_exponent {
            self.word_end(end + 2)
        } else {
            self.word_end(end)
        }
    }

    /// A `"`-string, a character or a lifetime that starts at `start`.
    fn quoted(&mut self, start: usize) -> (SyntaxKind, Option<&'static str>) {
        let quote = self.at(start);
        let first = self.at(start + 1);
        let first_len = match first {
            0..=0x7f => 1,
            0x80..=0xdf => 2,
            0xe0..=0xef => 3,
            _ => 4,
        };
        let kind = if quote == b'"' { STRING } else { CHAR };
        if quote == b'"' || first == b'\\' || self.at(start + 1 + first_len) == quote {
            return match self.closing_quote(quote, start + 1) {
                Some(index) => {
                    self.pos = index + 1;
                    (kind, None)
                }
                None => {
                    self.pos = start + 1;
                    (
                        ERROR_TOKEN,
                        Some(if quote == b'"' {
                            "unterminated string literal"
                        } else {
                            "unterminated character literal"
                        }),
                    )
                }
            };
        }
        if is_word_byte(first) {
            self.pos = self.word_end(start + 1);
            return (LIFETIME, None);
        }
        self.pos = start + 1;
        (ERROR_TOKEN, Some("no token starts with this character"))
    }

    /// The index of the first unescaped `quote` from `from` on.
    fn closing_quote(&self, quote: u8, from: usize) -> Option<usize> {
        let mut escaped = false;
        let mut i = from;
        while i < self.end {
            let byte = self.at(i);
            if !escaped && byte == quote {
                return Some(i);
            }
            escaped = !escaped && byte == b'\\';
            i += 1;
        }
        None
    }

    /// Where the hashes of `r#".."#` start, if `start` begins a raw string.
    fn raw_start(&self, start: usize) -> Option<(usize, usize)> {
        let after = if matches!(self.at(start), b'b' | b'c') {
            start + 2
        } else {
            start + 1
        };
        if self.at(after - 1) != b'r' {
            return None;
        }
        let mut hashes = 0;
        while self.at(after + hashes) == b'#' {
            hashes += 1;
        }
        (self.at(after + hashes) == b'"').then_some((after, hashes))
    }

    /// The index past a raw string's closing quote and hashes.
    fn raw_end(&self, quote_index: usize, hashes: usize) -> Option<usize> {
        let mut i = quote_index + 1;
        while i < self.end {
            if self.at(i) == b'"' {
                let mut count = 0;
                while count < hashes && self.at(i + 1 + count) == b'#' {
                    count += 1;
                }
                if count == hashes {
                    return Some(i + 1 + hashes);
                }
            }
            i += 1;
        }
        None
    }

    fn word_like(&mut self, start: usize) -> (SyntaxKind, Option<&'static str>) {
        if let Some((after, hashes)) = self.raw_start(start) {
            return match self.raw_end(after + hashes, hashes) {
                Some(end) => {
                    self.pos = end;
                    (STRING, None)
                }
                None => {
                    self.pos = self.end;
                    (ERROR_TOKEN, Some("unterminated raw string literal"))
                }
            };
        }
        let first = self.at(start);
        let second = self.at(start + 1);
        let lifetime_second =
            second == b'\'' && is_word_byte(self.at(start + 2)) && self.at(start + 3) != b'\'';
        let prefixed = first == b'b' && matches!(second, b'"' | b'\'') && !lifetime_second
            || first == b'c' && second == b'"';
        if prefixed {
            let (kind, error) = self.quoted(start + 1);
            return (kind, error);
        }
        if first == b'r' && second == b'#' && is_word_byte(self.at(start + 2)) {
            let end = self.word_end(start + 2);
            if let Some(text) = self.bytes.get(start + 2..end) {
                if may_be_raw(keyword_kind(text)) {
                    self.pos = end;
                    return (IDENT, None);
                }
            }
        }
        let end = self.word_end(start);
        self.pos = end;
        let kind = self.bytes.get(start..end).map_or(IDENT, keyword_kind);
        (kind, None)
    }

    fn punctuation(&self, start: usize) -> Option<(SyntaxKind, usize)> {
        let a = self.at(start);
        let b = self.at(start + 1);
        let c = self.at(start + 2);
        let three = match (a, b, c) {
            (b'<', b'<', b'=') => Some(SHL_EQ),
            (b'>', b'>', b'=') => Some(SHR_EQ),
            (b'.', b'.', b'=') => Some(DOT_DOT_EQ),
            _ => None,
        };
        if let Some(kind) = three {
            return Some((kind, 3));
        }
        let two = match (a, b) {
            (b'<', b'<') => Some(SHL),
            (b'>', b'>') => Some(SHR),
            (b'<', b'=') => Some(LE),
            (b'>', b'=') => Some(GE),
            (b'=', b'=') => Some(EQ_EQ),
            (b'!', b'=') => Some(NE),
            (b'&', b'&') => Some(AMP_AMP),
            (b'|', b'|') => Some(PIPE_PIPE),
            (b':', b':') => Some(COLON_COLON),
            (b'-', b'>') => Some(ARROW),
            (b'=', b'>') => Some(FAT_ARROW),
            (b'.', b'.') => Some(DOT_DOT),
            (b'+', b'=') => Some(PLUS_EQ),
            (b'-', b'=') => Some(MINUS_EQ),
            (b'*', b'=') => Some(STAR_EQ),
            (b'/', b'=') => Some(SLASH_EQ),
            (b'%', b'=') => Some(PERCENT_EQ),
            (b'&', b'=') => Some(AMP_EQ),
            (b'|', b'=') => Some(PIPE_EQ),
            (b'^', b'=') => Some(CARET_EQ),
            _ => None,
        };
        if let Some(kind) = two {
            return Some((kind, 2));
        }
        let one = match a {
            b'+' => PLUS,
            b'-' => MINUS,
            b'*' => STAR,
            b'/' => SLASH,
            b'%' => PERCENT,
            b'&' => AMP,
            b'|' => PIPE,
            b'^' => CARET,
            b'<' => LT,
            b'>' => GT,
            b'=' => EQ,
            b'!' => BANG,
            b'(' => L_PAREN,
            b')' => R_PAREN,
            b'[' => L_BRACK,
            b']' => R_BRACK,
            b'{' => L_CURLY,
            b'}' => R_CURLY,
            b',' => COMMA,
            b':' => COLON,
            b';' => SEMI,
            b'.' => DOT,
            b'?' => QUESTION,
            b'#' => POUND,
            b'@' => AT,
            _ => return None,
        };
        Some((one, 1))
    }
}

/// The kind of a word: a keyword or `IDENT`.
fn keyword_kind(word: &[u8]) -> SyntaxKind {
    match word {
        b"_" => UNDERSCORE,
        b"Self" => SELF_TYPE_KW,
        b"as" => AS_KW,
        b"async" => ASYNC_KW,
        b"await" => AWAIT_KW,
        b"break" => BREAK_KW,
        b"const" => CONST_KW,
        b"continue" => CONTINUE_KW,
        b"crate" => CRATE_KW,
        b"do" => DO_KW,
        b"dyn" => DYN_KW,
        b"else" => ELSE_KW,
        b"ensures" => ENSURES_KW,
        b"enum" => ENUM_KW,
        b"extern" => EXTERN_KW,
        b"false" => FALSE_KW,
        b"final" => FINAL_KW,
        b"fn" => FN_KW,
        b"for" => FOR_KW,
        b"ghost" => GHOST_KW,
        b"if" => IF_KW,
        b"impl" => IMPL_KW,
        b"in" => IN_KW,
        b"let" => LET_KW,
        b"loop" => LOOP_KW,
        b"match" => MATCH_KW,
        b"mod" => MOD_KW,
        b"move" => MOVE_KW,
        b"mut" => MUT_KW,
        b"pub" => PUB_KW,
        b"ref" => REF_KW,
        b"requires" => REQUIRES_KW,
        b"return" => RETURN_KW,
        b"self" => SELF_KW,
        b"static" => STATIC_KW,
        b"struct" => STRUCT_KW,
        b"super" => SUPER_KW,
        b"trait" => TRAIT_KW,
        b"true" => TRUE_KW,
        b"type" => TYPE_KW,
        b"unsafe" => UNSAFE_KW,
        b"use" => USE_KW,
        b"where" => WHERE_KW,
        b"while" => WHILE_KW,
        b"abstract" | b"become" | b"box" | b"gen" | b"macro" | b"override" | b"priv" | b"try"
        | b"typeof" | b"unsized" | b"virtual" | b"yield" => RESERVED_KW,
        _ => IDENT,
    }
}

/// Only a word that is a keyword in every file may have the `r#` prefix.
fn may_be_raw(kind: SyntaxKind) -> bool {
    !matches!(
        kind,
        IDENT
            | UNDERSCORE
            | CRATE_KW
            | SELF_TYPE_KW
            | SELF_KW
            | SUPER_KW
            | ENSURES_KW
            | GHOST_KW
            | REQUIRES_KW
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<(SyntaxKind, &str)> {
        lex(text)
            .into_iter()
            .map(|t| (t.kind, &text[t.range]))
            .collect()
    }

    fn significant(text: &str) -> Vec<SyntaxKind> {
        lex(text)
            .into_iter()
            .map(|t| t.kind)
            .filter(|k| !k.is_trivia())
            .collect()
    }

    #[test]
    fn simple_function() {
        assert_eq!(
            significant("fn f(x: u8) -> u8 { x }"),
            vec![
                FN_KW, IDENT, L_PAREN, IDENT, COLON, IDENT, R_PAREN, ARROW, IDENT, L_CURLY, IDENT,
                R_CURLY
            ]
        );
    }

    #[test]
    fn is_lossless_on_odd_input() {
        for text in [
            "",
            "   \n\t",
            "/* open",
            "'",
            "\"abc",
            "r#\"x",
            "é ü \u{1F600} `",
            "a /* b /* c */ d */ e // f\n g",
            "b'a b\"x\" r##\"a\"# \"##",
            "1.max(2) 1..2 1e-3 0x1f 1.",
        ] {
            let joined: String = lex(text).iter().map(|t| &text[t.range]).collect();
            assert_eq!(joined, text);
        }
    }

    #[test]
    fn tuple_fields_split_after_a_dot() {
        assert_eq!(
            kinds("a.0.1"),
            vec![
                (IDENT, "a"),
                (DOT, "."),
                (NUMBER, "0"),
                (DOT, "."),
                (NUMBER, "1")
            ]
        );
        assert_eq!(kinds("0.5")[0], (NUMBER, "0.5"));
        assert_eq!(kinds("1..2")[0], (NUMBER, "1"));
    }

    #[test]
    fn lifetimes_chars_and_strings() {
        assert_eq!(kinds("'a"), vec![(LIFETIME, "'a")]);
        assert_eq!(kinds("'a'"), vec![(CHAR, "'a'")]);
        assert_eq!(kinds("'\\n'"), vec![(CHAR, "'\\n'")]);
        assert_eq!(kinds("b'x'"), vec![(CHAR, "b'x'")]);
        assert_eq!(kinds("r#\"a\"b\"#"), vec![(STRING, "r#\"a\"b\"#")]);
        assert_eq!(kinds("\"a\\\"b\""), vec![(STRING, "\"a\\\"b\"")]);
    }

    #[test]
    fn unknown_input_is_an_error_token() {
        let tokens = lex("a $ \"x");
        let errors: Vec<_> = tokens.iter().filter(|t| t.error.is_some()).collect();
        assert_eq!(errors.len(), 2);
        assert!(errors.iter().all(|t| t.kind == ERROR_TOKEN));
    }

    #[test]
    fn comments_and_keywords() {
        assert_eq!(kinds("/// d")[0].0, DOC_COMMENT);
        assert_eq!(kinds("//// d")[0].0, LINE_COMMENT);
        assert_eq!(kinds("/* a /* b */ c */")[0].0, BLOCK_COMMENT);
        assert_eq!(
            significant("ghost requires ensures r#fn"),
            vec![GHOST_KW, REQUIRES_KW, ENSURES_KW, IDENT]
        );
        let open = lex("/* x");
        assert_eq!(open[0].error, Some("unterminated block comment"));
    }
}
