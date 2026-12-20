//! Patterns (`specs/Grammar/Patterns.antt`).
//!
//! A pattern that is a single name with nothing after it becomes an `IDENT_PAT`
//! with a `NAME`, even though it may name a constant or a unit variant; name
//! resolution decides. A longer path becomes a `PATH_PAT`.

use super::types::PathMode;
use super::Parser;
use crate::syntax_kind::SyntaxKind::*;

impl Parser<'_> {
    /// `| A | B`, with a leading `|` allowed.
    pub(crate) fn pat(&mut self) -> bool {
        let m = self.start();
        self.eat(PIPE);
        if !self.alternative() {
            return false;
        }
        if self.at(PIPE) {
            while self.eat(PIPE) {
                if !self.alternative() {
                    break;
                }
            }
            self.complete(m, OR_PAT);
        }
        true
    }

    fn at_pin(&self) -> bool {
        self.at_word("pin") && matches!(self.nth(1), MUT_KW | CONST_KW | IDENT | SELF_KW)
    }

    fn at_constant(&self) -> bool {
        self.at_path_start() || self.at_literal() || self.at(MINUS)
    }

    pub(crate) fn at_literal(&self) -> bool {
        matches!(self.cur(), NUMBER | STRING | CHAR | TRUE_KW | FALSE_KW)
    }

    /// A pattern without a top-level `|`.
    pub(crate) fn alternative(&mut self) -> bool {
        if !self.enter() {
            return false;
        }
        let ok = self.alternative_inner();
        self.leave();
        ok
    }

    fn alternative_inner(&mut self) -> bool {
        match self.cur() {
            REF_KW | MUT_KW => self.binding(),
            IDENT if self.at_pin() => self.binding(),
            UNDERSCORE => {
                let m = self.start();
                self.bump();
                self.complete(m, WILDCARD_PAT);
            }
            DOT_DOT if matches!(self.nth(1), COMMA | R_PAREN | R_BRACK | EOF) => {
                let m = self.start();
                self.bump();
                self.complete(m, REST_PAT);
            }
            DOT_DOT | DOT_DOT_EQ => {
                let m = self.start();
                self.bump();
                if self.at_constant() {
                    self.constant();
                }
                self.complete(m, RANGE_PAT);
            }
            L_PAREN => {
                let m = self.start();
                self.bump();
                let mut count = 0;
                let mut trailing = false;
                while !self.at(R_PAREN) && !self.at_eof() {
                    let before = self.pos;
                    self.pat();
                    if self.pos == before {
                        if matches!(self.cur(), SEMI | R_CURLY) {
                            break;
                        }
                        self.err_bump("expected a pattern");
                        continue;
                    }
                    count += 1;
                    trailing = self.eat(COMMA);
                    if !trailing {
                        break;
                    }
                }
                self.expect(R_PAREN);
                self.complete(
                    m,
                    if count == 1 && !trailing {
                        PAREN_PAT
                    } else {
                        TUPLE_PAT
                    },
                );
            }
            L_BRACK => {
                let m = self.start();
                self.bump();
                self.comma_list(R_BRACK, |p| p.pat());
                self.expect(R_BRACK);
                self.complete(m, SLICE_PAT);
            }
            AMP | AMP_AMP => {
                let m = self.start();
                self.eat_byte(b'&', AMP);
                self.eat(MUT_KW);
                self.alternative();
                self.complete(m, REF_PAT);
            }
            IDENT | SELF_KW | SELF_TYPE_KW | CRATE_KW | SUPER_KW | COLON_COLON | LT | SHL => {
                self.path_pat();
            }
            NUMBER | STRING | CHAR | TRUE_KW | FALSE_KW | MINUS => {
                let m = self.start();
                self.literal_pat();
                if matches!(self.cur(), DOT_DOT | DOT_DOT_EQ) {
                    self.bump();
                    if self.at_constant() {
                        self.constant();
                    }
                    self.complete(m, RANGE_PAT);
                }
            }
            _ => {
                self.error("expected a pattern");
                return false;
            }
        }
        true
    }

    /// `ref mut x @ pat`, `mut x`
    fn binding(&mut self) {
        let m = self.start();
        self.eat(REF_KW);
        self.binding_access();
        if self.at_name() {
            self.name_def();
        } else {
            self.error("expected a name");
        }
        if self.eat(AT) {
            self.alternative();
        }
        self.complete(m, IDENT_PAT);
    }

    /// `pin const`, `pin mut` or `mut`.
    fn binding_access(&mut self) {
        if self.at_pin() {
            self.bump();
            if !self.eat(CONST_KW) {
                self.eat(MUT_KW);
            }
        } else {
            self.eat(MUT_KW);
        }
    }

    /// A `NAME` for a binding; keywords such as `self` are allowed.
    fn name_def(&mut self) {
        let m = self.start();
        self.bump();
        self.complete(m, NAME);
    }

    fn literal_pat(&mut self) {
        let m = self.start();
        self.eat(MINUS);
        if self.at_literal() {
            let l = self.start();
            self.bump();
            self.complete(l, LITERAL);
        } else {
            self.error("expected a literal");
        }
        self.complete(m, LITERAL_PAT);
    }

    /// The end of a range pattern: a path or a literal.
    fn constant(&mut self) {
        if self.at_path_start() {
            let m = self.start();
            self.path(PathMode::Expr);
            self.complete(m, PATH_PAT);
        } else {
            self.literal_pat();
        }
    }

    fn path_pat(&mut self) {
        let m = self.start();
        // A lone name: a binding (or a constant, for resolution to decide).
        let lone_name = self.at_name()
            && !matches!(
                self.nth(1),
                COLON_COLON | L_PAREN | L_CURLY | BANG | DOT_DOT | DOT_DOT_EQ
            );
        if lone_name {
            self.name_def();
            if self.eat(AT) {
                self.alternative();
            }
            self.complete(m, IDENT_PAT);
            return;
        }
        let p = self.start();
        self.path(PathMode::Expr);
        match self.cur() {
            L_PAREN => {
                self.bump();
                self.comma_list(R_PAREN, |p| p.pat());
                self.expect(R_PAREN);
                self.complete(m, TUPLE_STRUCT_PAT);
            }
            L_CURLY => {
                self.record_pat_fields();
                self.complete(m, RECORD_PAT);
            }
            BANG => {
                self.bump();
                self.macro_group();
                self.complete(m, MACRO_CALL);
            }
            _ => {
                self.complete(p, PATH_PAT);
                if matches!(self.cur(), DOT_DOT | DOT_DOT_EQ) {
                    self.bump();
                    if self.at_constant() {
                        self.constant();
                    }
                    self.complete(m, RANGE_PAT);
                }
            }
        }
    }

    fn record_pat_fields(&mut self) {
        let list = self.start();
        self.bump();
        while !self.at(R_CURLY) && !self.at_eof() {
            let before = self.pos;
            if self.at(DOT_DOT) {
                self.bump();
                if !self.at(R_CURLY) {
                    self.error("expected `}`");
                }
                break;
            }
            let f = self.start();
            self.hints(false);
            if matches!(self.cur(), IDENT | NUMBER) && self.nth(1) == COLON {
                self.name_ref_any();
                self.bump();
                self.pat();
            } else {
                // Shorthand: `x`, `ref x`, `mut x`.
                let b = self.start();
                self.eat(REF_KW);
                self.binding_access();
                if self.at_name() {
                    self.name_def();
                } else {
                    self.error("expected a field pattern");
                }
                self.complete(b, IDENT_PAT);
            }
            self.complete(f, RECORD_PAT_FIELD);
            if self.pos == before {
                self.err_bump("unexpected token");
                continue;
            }
            if !self.eat(COMMA) {
                if !self.at(R_CURLY) {
                    self.error("expected `,` or `}`");
                }
                break;
            }
        }
        self.expect(R_CURLY);
        self.complete(list, RECORD_PAT_FIELD_LIST);
    }

    /// A `NAME_REF` that may be a number (`0` in `S { 0: x }`).
    pub(crate) fn name_ref_any(&mut self) {
        let m = self.start();
        self.bump();
        self.complete(m, NAME_REF);
    }
}
