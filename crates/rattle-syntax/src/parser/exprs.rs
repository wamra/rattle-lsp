//! Expressions, blocks and statements (`specs/Grammar/Expressions.antt`,
//! precedences from `specs/Operators.antt`).

use super::types::PathMode;
use super::{Marker, Parser};
use crate::syntax_kind::SyntaxKind::{self, *};

const ASSIGNMENT: u8 = 1;
const RANGE: u8 = 2;
const COMPARISON: u8 = 5;
const PREFIX: u8 = 13;

/// The binding strength of a binary operator, from 1 (assignment) to 12 (`as`);
/// 0 for a token that is no operator.
fn precedence(kind: SyntaxKind) -> u8 {
    match kind {
        EQ | PLUS_EQ | MINUS_EQ | STAR_EQ | SLASH_EQ | PERCENT_EQ | AMP_EQ | PIPE_EQ | CARET_EQ
        | SHL_EQ | SHR_EQ => ASSIGNMENT,
        DOT_DOT | DOT_DOT_EQ => RANGE,
        PIPE_PIPE => 3,
        AMP_AMP => 4,
        EQ_EQ | NE | LT | LE | GT | GE => COMPARISON,
        PIPE => 6,
        CARET => 7,
        AMP => 8,
        SHL | SHR => 9,
        PLUS | MINUS => 10,
        STAR | SLASH | PERCENT => 11,
        AS_KW => 12,
        _ => 0,
    }
}

impl Parser<'_> {
    /// An expression where struct literals are allowed.
    pub(crate) fn expr(&mut self) -> bool {
        self.operand(ASSIGNMENT, true)
    }

    /// An expression for a condition: `S { .. }` is not a struct literal there.
    pub(crate) fn cond(&mut self) -> bool {
        self.operand(ASSIGNMENT, false)
    }

    /// An expression whose operators bind at least as tightly as `lowest`.
    pub(crate) fn operand(&mut self, lowest: u8, structs: bool) -> bool {
        if !self.enter() {
            return false;
        }
        let cp = self.start();
        let ok = self.unary(structs);
        if ok {
            self.binary_loop(cp, lowest, structs);
        }
        self.leave();
        ok
    }

    fn binary_loop(&mut self, cp: Marker, lowest: u8, structs: bool) {
        loop {
            let kind = self.cur();
            let prec = precedence(kind);
            if prec == 0 || prec < lowest {
                break;
            }
            match kind {
                AS_KW => {
                    self.bump();
                    self.type_();
                    self.wrap(cp, CAST_EXPR);
                }
                DOT_DOT | DOT_DOT_EQ => {
                    self.bump();
                    self.maybe_operand(RANGE + 1, structs);
                    self.wrap(cp, RANGE_EXPR);
                    self.after_range();
                }
                _ => {
                    self.bump();
                    let rhs = if prec == ASSIGNMENT { prec } else { prec + 1 };
                    self.operand(rhs, structs);
                    self.wrap(cp, BIN_EXPR);
                    if prec == COMPARISON && precedence(self.cur()) == COMPARISON {
                        self.error("comparison operators cannot be chained");
                    }
                }
            }
        }
    }

    /// No operator may follow a range: `a..b..c` is an error.
    fn after_range(&mut self) {
        if precedence(self.cur()) != 0 {
            self.error("a range can't be followed by an operator");
        }
    }

    /// The operand of a range, which may be missing.
    fn maybe_operand(&mut self, lowest: u8, structs: bool) {
        let stop = matches!(
            self.cur(),
            SEMI | COMMA | R_PAREN | R_BRACK | R_CURLY | FAT_ARROW | EOF
        ) || (!structs && self.at(L_CURLY));
        if !stop {
            self.operand(lowest, structs);
        }
    }

    fn unary(&mut self, structs: bool) -> bool {
        match self.cur() {
            MINUS | BANG | STAR => {
                let m = self.start();
                self.bump();
                self.operand(PREFIX, structs);
                self.complete(m, PREFIX_EXPR);
                true
            }
            AMP | AMP_AMP => {
                let m = self.start();
                self.eat_byte(b'&', AMP);
                if self.at_word("raw") && matches!(self.nth(1), CONST_KW | MUT_KW) {
                    self.bump();
                    self.bump();
                } else {
                    if self.at_word("pin") && matches!(self.nth(1), MUT_KW | CONST_KW) {
                        self.bump();
                    }
                    if !self.eat(MUT_KW) {
                        self.eat(CONST_KW);
                    }
                }
                self.operand(PREFIX, structs);
                self.complete(m, REF_EXPR);
                true
            }
            DOT_DOT | DOT_DOT_EQ => {
                let m = self.start();
                self.bump();
                self.maybe_operand(RANGE + 1, structs);
                self.complete(m, RANGE_EXPR);
                self.after_range();
                true
            }
            _ => {
                let cp = self.start();
                if !self.primary(structs) {
                    return false;
                }
                self.postfix(cp);
                true
            }
        }
    }

    /// Calls, indexing, `?`, `.field`, `.method()` and `.await` after `cp`.
    fn postfix(&mut self, cp: Marker) {
        loop {
            match self.cur() {
                L_PAREN => {
                    self.arg_list();
                    self.wrap(cp, CALL_EXPR);
                }
                L_BRACK => {
                    self.bump();
                    self.expr();
                    self.expect(R_BRACK);
                    self.wrap(cp, INDEX_EXPR);
                }
                QUESTION => {
                    self.bump();
                    self.wrap(cp, TRY_EXPR);
                }
                DOT => match self.nth(1) {
                    AWAIT_KW => {
                        self.bump();
                        self.bump();
                        self.wrap(cp, AWAIT_EXPR);
                    }
                    NUMBER => {
                        self.bump();
                        self.name_ref_any();
                        self.wrap(cp, FIELD_EXPR);
                    }
                    IDENT | SELF_KW | SELF_TYPE_KW | CRATE_KW | SUPER_KW => {
                        let method = matches!(self.nth(2), L_PAREN | COLON_COLON);
                        self.bump();
                        self.name_ref();
                        if method {
                            if self.at(COLON_COLON) {
                                self.bump();
                                if matches!(self.cur(), LT | SHL) {
                                    self.generic_arg_list();
                                } else {
                                    self.error("expected `<`");
                                }
                            }
                            self.arg_list();
                            self.wrap(cp, METHOD_CALL_EXPR);
                        } else {
                            self.wrap(cp, FIELD_EXPR);
                        }
                    }
                    _ => {
                        self.bump();
                        self.error("expected a field or method name");
                        self.wrap(cp, FIELD_EXPR);
                        break;
                    }
                },
                _ => break,
            }
        }
    }

    /// `(a, b)` of a call.
    pub(crate) fn arg_list(&mut self) {
        let m = self.start();
        if self.expect(L_PAREN) {
            self.comma_list(R_PAREN, |p| p.expr());
            self.expect(R_PAREN);
        }
        self.complete(m, ARG_LIST);
    }

    fn primary(&mut self, structs: bool) -> bool {
        match self.cur() {
            POUND if self.nth(1) == L_BRACK => {
                // `#[inline] |x| ..`: a hint stands before a closure and nothing else.
                self.hints(true);
                if matches!(self.cur(), PIPE | PIPE_PIPE | MOVE_KW) {
                    self.primary(structs)
                } else {
                    self.error("expected an expression");
                    false
                }
            }
            IDENT | SELF_KW | SELF_TYPE_KW | CRATE_KW | SUPER_KW | COLON_COLON | LT | SHL => {
                self.path_expr(structs);
                true
            }
            NUMBER | STRING | CHAR | TRUE_KW | FALSE_KW => {
                let m = self.start();
                self.bump();
                self.complete(m, LITERAL);
                true
            }
            UNDERSCORE => {
                let m = self.start();
                self.bump();
                self.complete(m, UNDERSCORE_EXPR);
                true
            }
            L_PAREN => {
                let m = self.start();
                self.bump();
                let mut count = 0;
                let mut trailing = false;
                while !self.at(R_PAREN) && !self.at_eof() {
                    let before = self.pos;
                    self.expr();
                    if self.pos == before {
                        if matches!(self.cur(), SEMI | R_CURLY) {
                            break;
                        }
                        self.err_bump("expected an expression");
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
                        PAREN_EXPR
                    } else {
                        TUPLE_EXPR
                    },
                );
                true
            }
            L_BRACK => {
                let m = self.start();
                self.bump();
                if !self.at(R_BRACK) {
                    self.expr();
                    if self.eat(SEMI) {
                        self.expr();
                    } else if self.eat(COMMA) {
                        self.comma_list(R_BRACK, |p| p.expr());
                    }
                }
                self.expect(R_BRACK);
                self.complete(m, ARRAY_EXPR);
                true
            }
            L_CURLY | IF_KW | MATCH_KW | WHILE_KW | LOOP_KW | FOR_KW | UNSAFE_KW | DO_KW
            | LIFETIME => self.block_like(),
            CONST_KW if self.nth(1) == L_CURLY => self.block_like(),
            PIPE | PIPE_PIPE | MOVE_KW => {
                let m = self.start();
                self.closure(m, structs);
                true
            }
            ASYNC_KW => {
                let m = self.start();
                let after_move = if self.nth(1) == MOVE_KW { 2 } else { 1 };
                if matches!(self.nth(after_move), PIPE | PIPE_PIPE) {
                    self.bump();
                    self.closure(m, structs);
                } else {
                    self.bump();
                    self.eat(MOVE_KW);
                    self.contract_clauses();
                    self.block();
                    self.complete(m, BLOCK_EXPR);
                }
                true
            }
            RETURN_KW => {
                let m = self.start();
                self.bump();
                self.maybe_operand(ASSIGNMENT, true);
                self.complete(m, RETURN_EXPR);
                true
            }
            BREAK_KW => {
                let m = self.start();
                self.bump();
                self.eat(LIFETIME);
                if !(!structs && self.at(L_CURLY)) {
                    self.maybe_operand(ASSIGNMENT, true);
                }
                self.complete(m, BREAK_EXPR);
                true
            }
            CONTINUE_KW => {
                let m = self.start();
                self.bump();
                self.eat(LIFETIME);
                self.complete(m, CONTINUE_EXPR);
                true
            }
            LET_KW => {
                let m = self.start();
                self.bump();
                self.pat();
                self.expect(EQ);
                self.operand(COMPARISON, structs);
                self.complete(m, LET_EXPR);
                true
            }
            _ => {
                self.error("expected an expression");
                false
            }
        }
    }

    fn path_expr(&mut self, structs: bool) {
        let m = self.start();
        let prove = self.at_word("prove") && self.nth(1) == BANG;
        self.path(PathMode::Expr);
        if self.at(BANG) && !matches!(self.nth(1), EQ | EQ_EQ) {
            self.bump();
            if prove && self.at(L_CURLY) {
                self.antt_body();
            } else {
                self.macro_group();
            }
            self.complete(m, MACRO_CALL);
        } else if structs && self.at(L_CURLY) {
            self.record_expr_field_list();
            self.complete(m, RECORD_EXPR);
        } else {
            self.complete(m, PATH_EXPR);
        }
    }

    fn record_expr_field_list(&mut self) {
        let list = self.start();
        self.bump();
        while !self.at(R_CURLY) && !self.at_eof() {
            let before = self.pos;
            if self.at(DOT_DOT) {
                self.bump();
                if !self.at(R_CURLY) {
                    self.expr();
                }
                break;
            }
            let f = self.start();
            self.hints(false);
            match self.cur() {
                NUMBER => self.name_ref_any(),
                IDENT => {
                    self.name_ref();
                }
                _ => self.error("expected a field name"),
            }
            if self.eat(COLON) {
                self.expr();
            }
            if self.pos > before {
                self.complete(f, RECORD_EXPR_FIELD);
            } else {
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
        self.complete(list, RECORD_EXPR_FIELD_LIST);
    }

    /// `move |a, b: T| body`, after an optional `async` that `m` includes.
    fn closure(&mut self, m: Marker, structs: bool) {
        self.eat(MOVE_KW);
        let params = self.start();
        if self.at(PIPE_PIPE) {
            self.bump();
            self.complete(params, PARAM_LIST);
        } else if self.eat(PIPE) {
            self.comma_list(PIPE, |p| {
                let param = p.start();
                p.hints(false);
                let ok = p.alternative();
                if ok && p.eat(COLON) {
                    p.type_();
                }
                p.complete(param, PARAM);
                ok
            });
            self.expect(PIPE);
            self.complete(params, PARAM_LIST);
        } else {
            self.error("expected `|`");
        }
        if self.at(ARROW) || self.at_clause() {
            if self.at(ARROW) {
                let r = self.start();
                self.bump();
                self.type_();
                self.complete(r, RET_TYPE);
            }
            self.contract_clauses();
            self.block();
        } else {
            self.operand(ASSIGNMENT, structs);
        }
        self.complete(m, CLOSURE_EXPR);
    }

    // ---- block-like expressions ----

    pub(crate) fn at_block_like(&self) -> bool {
        match self.cur() {
            L_CURLY | IF_KW | MATCH_KW | WHILE_KW | LOOP_KW | FOR_KW | UNSAFE_KW | DO_KW
            | LIFETIME => true,
            CONST_KW => self.nth(1) == L_CURLY,
            _ => false,
        }
    }

    fn block_like(&mut self) -> bool {
        if !self.enter() {
            return false;
        }
        match self.cur() {
            IF_KW => self.if_expr(),
            MATCH_KW => self.match_expr(),
            UNSAFE_KW | CONST_KW => {
                let m = self.start();
                self.bump();
                self.block();
                self.complete(m, BLOCK_EXPR);
            }
            DO_KW => {
                let m = self.start();
                self.bump();
                self.block();
                if self.at_word("finally") {
                    self.bump();
                } else {
                    self.error("expected `finally`");
                }
                self.block();
                self.complete(m, DO_FINALLY_EXPR);
            }
            _ => self.labeled(),
        }
        self.leave();
        true
    }

    /// `'a: loop { }`, `while`, `for`, a plain block, or a labelled block.
    fn labeled(&mut self) {
        let m = self.start();
        if self.at(LIFETIME) {
            let l = self.start();
            self.bump();
            self.expect(COLON);
            self.complete(l, LABEL);
        }
        match self.cur() {
            LOOP_KW => {
                self.bump();
                self.block();
                self.complete(m, LOOP_EXPR);
            }
            WHILE_KW => {
                self.bump();
                self.cond();
                self.block();
                self.complete(m, WHILE_EXPR);
            }
            FOR_KW => {
                self.bump();
                self.pat();
                self.expect(IN_KW);
                self.cond();
                self.block();
                self.complete(m, FOR_EXPR);
            }
            _ => {
                self.block();
                self.complete(m, BLOCK_EXPR);
            }
        }
    }

    fn if_expr(&mut self) {
        let m = self.start();
        self.bump();
        self.cond();
        self.block();
        if self.eat(ELSE_KW) {
            if self.at(IF_KW) {
                if self.enter() {
                    self.if_expr();
                    self.leave();
                }
            } else {
                self.block();
            }
        }
        self.complete(m, IF_EXPR);
    }

    fn match_expr(&mut self) {
        let m = self.start();
        self.bump();
        self.cond();
        let list = self.start();
        if self.expect(L_CURLY) {
            while !self.at(R_CURLY) && !self.at_eof() {
                let before = self.pos;
                self.match_arm();
                if self.pos == before {
                    self.err_bump("expected a match arm");
                }
            }
            self.expect(R_CURLY);
        }
        self.complete(list, MATCH_ARM_LIST);
        self.complete(m, MATCH_EXPR);
    }

    fn match_arm(&mut self) {
        let m = self.start();
        self.hints(false);
        if !self.pat() {
            self.complete(m, MATCH_ARM);
            return;
        }
        if self.at(IF_KW) {
            let g = self.start();
            self.bump();
            self.expr();
            self.complete(g, MATCH_GUARD);
        }
        self.expect(FAT_ARROW);
        if self.at_block_like() {
            let cp = self.start();
            self.block_like();
            if matches!(self.cur(), DOT | QUESTION) {
                self.postfix(cp);
                self.binary_loop(cp, ASSIGNMENT, true);
            }
            self.eat(COMMA);
        } else {
            self.expr();
            if !self.eat(COMMA) && !self.at(R_CURLY) {
                self.error("expected `,`");
            }
        }
        self.complete(m, MATCH_ARM);
    }

    // ---- blocks and statements ----

    /// `{ statements }` as a `BLOCK_EXPR`.
    pub(crate) fn block(&mut self) -> bool {
        if !self.at(L_CURLY) {
            self.error("expected `{`");
            return false;
        }
        if !self.enter() {
            return false;
        }
        let m = self.start();
        self.bump();
        loop {
            if self.at(R_CURLY) || self.at_eof() {
                break;
            }
            if self.at_line_start() && self.at_top_level_item_start() {
                // An unclosed block: the next item starts at the margin.
                self.error("expected `}` to close the block");
                self.leave();
                self.complete(m, BLOCK_EXPR);
                self.block_end = None;
                return true;
            }
            let before = self.pos;
            self.stmt();
            if self.pos == before {
                self.err_bump("expected a statement");
            }
        }
        let closed = self.expect(R_CURLY);
        self.block_end = match (closed, self.pos.checked_sub(1)) {
            (true, Some(last)) => self.toks.get(last).map(|t| t.end),
            _ => None,
        };
        self.complete(m, BLOCK_EXPR);
        self.leave();
        true
    }

    fn stmt(&mut self) {
        let cp = self.start();
        if self.at(POUND) && self.nth(1) == BANG {
            self.attr();
            return;
        }
        self.hints(false);
        if self.at(POUND) && self.nth(1) == L_BRACK {
            // An attribute that is no hint belongs to an item.
            self.attrs();
            if !self.at_item_start() {
                self.error("expected an item");
            }
        }
        match self.cur() {
            LET_KW => self.let_stmt(cp),
            SEMI => {
                self.bump();
                self.complete(cp, EXPR_STMT);
            }
            _ if self.at_item_start() => {
                self.item_in_body(cp);
            }
            _ => self.expr_stmt(cp),
        }
    }

    fn let_stmt(&mut self, cp: Marker) {
        self.bump();
        self.pat();
        if self.eat(COLON) {
            self.type_();
        }
        if self.eat(EQ) {
            self.expr();
        }
        if self.at(ELSE_KW) {
            let e = self.start();
            self.bump();
            self.block();
            self.complete(e, LET_ELSE);
        }
        if !self.eat(SEMI) {
            self.error("expected `;`");
        }
        self.complete(cp, LET_STMT);
    }

    /// Whether `a::b! {` starts here: such a call ends a statement like a block.
    fn at_braced_macro_call(&self) -> bool {
        let mut i = usize::from(self.at(COLON_COLON));
        loop {
            if !matches!(self.nth(i), IDENT | SELF_KW | CRATE_KW | SUPER_KW) {
                return false;
            }
            i += 1;
            if self.nth(i) == COLON_COLON {
                i += 1;
            } else {
                break;
            }
        }
        self.nth(i) == BANG && self.nth(i + 1) == L_CURLY
    }

    fn expr_stmt(&mut self, cp: Marker) {
        let before = self.pos;
        if self.at_block_like() || self.at_braced_macro_call() {
            if self.at_block_like() {
                self.block_like();
            } else {
                self.primary(true);
            }
            if matches!(self.cur(), DOT | QUESTION) {
                self.postfix(cp);
                self.binary_loop(cp, ASSIGNMENT, true);
                if !self.eat(SEMI) && !self.at(R_CURLY) {
                    self.error("expected `;`");
                }
            } else {
                self.eat(SEMI);
            }
        } else if self.expr() {
            if !self.eat(SEMI) && !self.at(R_CURLY) && !self.at_eof() {
                self.error("expected `;`");
            }
        } else if self.pos == before {
            return;
        }
        self.complete(cp, EXPR_STMT);
    }
}
