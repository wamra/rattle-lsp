//! Paths, types, generics, bounds and where clauses
//! (`specs/Grammar/Types.antt`, and `generics` / `predicates` in `Items.antt`).

use super::Parser;
use crate::syntax_kind::SyntaxKind::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathMode {
    /// A path in a type: `Vec<T>` and `Fn(A) -> B`.
    Type,
    /// A path in an expression: generic arguments follow a `::`.
    Expr,
    /// A path in an import: no generic arguments, and it stops before `::*` and `::{`.
    Use,
}

impl Parser<'_> {
    pub(crate) fn at_path_start(&self) -> bool {
        self.at_name() || matches!(self.cur(), COLON_COLON | LT | SHL)
    }

    /// `a::b::<T>::c`, left nested: `PATH(PATH(PATH(a) :: b) :: c)`.
    pub(crate) fn path(&mut self, mode: PathMode) {
        let m = self.start();
        self.eat(COLON_COLON);
        self.path_segment(mode);
        self.complete(m, PATH);
        loop {
            if !self.at(COLON_COLON) {
                break;
            }
            let continues = matches!(
                self.nth(1),
                IDENT | SELF_KW | SELF_TYPE_KW | CRATE_KW | SUPER_KW
            );
            if !continues {
                break;
            }
            self.bump();
            self.path_segment(mode);
            self.wrap(m, PATH);
        }
    }

    fn path_segment(&mut self, mode: PathMode) {
        let m = self.start();
        if matches!(self.cur(), LT | SHL) {
            // `<T as Trait>`
            self.eat_byte(b'<', LT);
            self.type_();
            if self.eat(AS_KW) {
                self.path(PathMode::Type);
            }
            self.closing_angle();
            if !self.at(COLON_COLON) {
                self.error("expected `::` after a qualified path");
            }
        } else if self.at_name() {
            self.name_ref();
            match mode {
                PathMode::Use => {}
                PathMode::Expr => {
                    if self.at(COLON_COLON) && matches!(self.nth(1), LT | SHL) {
                        self.bump();
                        self.generic_arg_list();
                    }
                }
                PathMode::Type => {
                    if self.at(COLON_COLON) && matches!(self.nth(1), LT | SHL) {
                        self.bump();
                    }
                    if matches!(self.cur(), LT | SHL) {
                        self.generic_arg_list();
                    }
                    if self.at(L_PAREN) {
                        self.paren_arg_list();
                    }
                }
            }
        } else {
            self.error("expected a path");
        }
        self.complete(m, PATH_SEGMENT);
    }

    /// `(A, B) -> C` after `Fn`.
    fn paren_arg_list(&mut self) {
        let m = self.start();
        self.bump();
        self.comma_list(R_PAREN, |p| p.type_());
        self.expect(R_PAREN);
        if self.at(ARROW) {
            let r = self.start();
            self.bump();
            self.type_();
            self.complete(r, RET_TYPE);
        }
        self.complete(m, PAREN_ARG_LIST);
    }

    pub(crate) fn closing_angle(&mut self) {
        if !self.eat_byte(b'>', GT) {
            self.error("expected `>`");
        }
    }

    /// `<A, B, 'a, N, Item = T>`
    pub(crate) fn generic_arg_list(&mut self) {
        let m = self.start();
        self.eat_byte(b'<', LT);
        loop {
            if self.at_angle_end() || matches!(self.cur(), SEMI | R_CURLY | R_PAREN) {
                break;
            }
            let before = self.pos;
            self.generic_arg();
            if self.pos == before {
                self.err_bump("expected a generic argument");
            }
            if !self.eat(COMMA) {
                break;
            }
        }
        self.closing_angle();
        self.complete(m, GENERIC_ARG_LIST);
    }

    fn generic_arg(&mut self) {
        let m = self.start();
        match self.cur() {
            LIFETIME => {
                self.bump();
                self.complete(m, LIFETIME_ARG);
            }
            NUMBER | STRING | CHAR | TRUE_KW | FALSE_KW => {
                let l = self.start();
                self.bump();
                self.complete(l, LITERAL);
                self.complete(m, CONST_ARG);
            }
            MINUS => {
                let p = self.start();
                self.bump();
                let l = self.start();
                if matches!(self.cur(), NUMBER) {
                    self.bump();
                } else {
                    self.error("expected a number");
                }
                self.complete(l, LITERAL);
                self.complete(p, PREFIX_EXPR);
                self.complete(m, CONST_ARG);
            }
            L_CURLY => {
                self.block();
                self.complete(m, CONST_ARG);
            }
            _ => {
                if !self.type_() {
                    return;
                }
                if self.eat(EQ) {
                    self.type_();
                    self.complete(m, ASSOC_TYPE_ARG);
                } else if self.eat(COLON) {
                    self.bounds();
                    self.complete(m, ASSOC_BOUND_ARG);
                } else {
                    self.complete(m, TYPE_ARG);
                }
            }
        }
    }

    /// Parses a type. Returns false, with an error and nothing consumed, if no
    /// type starts here.
    pub(crate) fn type_(&mut self) -> bool {
        if !self.enter() {
            return false;
        }
        let ok = self.type_inner();
        self.leave();
        ok
    }

    fn type_inner(&mut self) -> bool {
        match self.cur() {
            IDENT | SELF_KW | SELF_TYPE_KW | CRATE_KW | SUPER_KW | COLON_COLON | LT | SHL => {
                let m = self.start();
                self.path(PathMode::Type);
                if self.at(BANG) && matches!(self.nth(1), L_PAREN | L_BRACK | L_CURLY) {
                    self.bump();
                    self.token_tree();
                    self.complete(m, MACRO_CALL);
                } else {
                    self.complete(m, PATH_TYPE);
                }
            }
            AMP | AMP_AMP => {
                let m = self.start();
                self.eat_byte(b'&', AMP);
                self.eat(LIFETIME);
                if self.at_word("pin") && matches!(self.nth(1), MUT_KW | CONST_KW) {
                    self.bump();
                }
                if !self.eat(MUT_KW) {
                    self.eat(CONST_KW);
                }
                self.type_();
                self.complete(m, REF_TYPE);
            }
            STAR => {
                let m = self.start();
                self.bump();
                if !self.eat(CONST_KW) && !self.eat(MUT_KW) {
                    self.error("expected `const` or `mut`");
                }
                self.type_();
                self.complete(m, PTR_TYPE);
            }
            L_PAREN => {
                let m = self.start();
                self.bump();
                let mut count = 0;
                let mut trailing = false;
                while !self.at(R_PAREN) && !self.at_eof() {
                    let before = self.pos;
                    if !self.type_() && self.pos == before {
                        break;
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
                        PAREN_TYPE
                    } else {
                        TUPLE_TYPE
                    },
                );
            }
            L_BRACK => {
                let m = self.start();
                self.bump();
                self.type_();
                let kind = if self.eat(SEMI) {
                    self.expr();
                    ARRAY_TYPE
                } else {
                    SLICE_TYPE
                };
                self.expect(R_BRACK);
                self.complete(m, kind);
            }
            DYN_KW => {
                let m = self.start();
                self.bump();
                self.bounds();
                self.complete(m, DYN_TYPE);
            }
            IMPL_KW => {
                let m = self.start();
                self.bump();
                self.bounds();
                self.complete(m, IMPL_TYPE);
            }
            FN_KW | FOR_KW | UNSAFE_KW | EXTERN_KW => self.fn_ptr_type(),
            BANG => {
                let m = self.start();
                self.bump();
                self.complete(m, NEVER_TYPE);
            }
            UNDERSCORE => {
                let m = self.start();
                self.bump();
                self.complete(m, INFER_TYPE);
            }
            _ => {
                self.error("expected a type");
                return false;
            }
        }
        true
    }

    /// `for<'a> unsafe extern "C" fn<..>(a: A, B) -> C`
    fn fn_ptr_type(&mut self) {
        let m = self.start();
        if self.at(FOR_KW) {
            self.for_binder();
        }
        self.eat(UNSAFE_KW);
        if self.at(EXTERN_KW) {
            let a = self.start();
            self.bump();
            if !self.eat(STRING) {
                self.error("expected an ABI string");
            }
            self.complete(a, ABI);
        }
        self.expect(FN_KW);
        if matches!(self.cur(), LT | SHL) {
            self.generic_arg_list();
        }
        if self.expect(L_PAREN) {
            self.comma_list(R_PAREN, |p| {
                let m = p.start();
                if matches!(p.cur(), IDENT | UNDERSCORE) && p.nth(1) == COLON {
                    // `_` is a name here, as it is for a constant.
                    p.value_name();
                    p.bump();
                }
                let ok = p.type_();
                p.complete(m, FN_PTR_PARAM);
                ok
            });
            self.expect(R_PAREN);
        }
        if self.at(ARROW) {
            let r = self.start();
            self.bump();
            self.type_();
            self.complete(r, RET_TYPE);
        }
        self.complete(m, FN_PTR_TYPE);
    }

    /// `for<'a, 'b>`
    fn for_binder(&mut self) {
        let m = self.start();
        self.bump();
        if matches!(self.cur(), LT | SHL) {
            self.eat_byte(b'<', LT);
            while self.at(LIFETIME) {
                self.bump();
                if !self.eat(COMMA) {
                    break;
                }
            }
            self.closing_angle();
        } else {
            self.error("expected `<`");
        }
        self.complete(m, FOR_BINDER);
    }

    // ---- bounds ----

    fn at_bound(&self) -> bool {
        match self.cur() {
            LIFETIME | L_PAREN | QUESTION | FOR_KW => true,
            USE_KW => self.nth(1) == LT,
            _ => (self.at_name() || self.at(COLON_COLON)) && !self.at_clause() && !self.at_logic(),
        }
    }

    /// `A + B + 'a`. Parses nothing when no bound starts here.
    pub(crate) fn bounds(&mut self) {
        let m = self.start();
        while self.at_bound() {
            self.bound();
            if !self.eat(PLUS) {
                if self.at_bound() {
                    self.error("expected `+`");
                }
                break;
            }
        }
        self.complete(m, TYPE_BOUND_LIST);
    }

    fn bound(&mut self) {
        let m = self.start();
        match self.cur() {
            LIFETIME => self.bump(),
            USE_KW => {
                self.bump();
                self.eat_byte(b'<', LT);
                while matches!(self.cur(), LIFETIME | IDENT | SELF_TYPE_KW) {
                    self.bump();
                    if !self.eat(COMMA) {
                        break;
                    }
                }
                self.closing_angle();
                self.complete(m, USE_BOUND);
                return;
            }
            L_PAREN => {
                self.bump();
                self.trait_bound();
                self.expect(R_PAREN);
            }
            _ => self.trait_bound(),
        }
        self.complete(m, TYPE_BOUND);
    }

    fn trait_bound(&mut self) {
        self.eat(QUESTION);
        if self.at(FOR_KW) {
            self.for_binder();
        }
        if self.at_path_start() {
            self.path(PathMode::Type);
        } else {
            self.error("expected a trait");
        }
    }

    // ---- generics and where clauses ----

    /// `<T: Bound = Default, 'a, const N: usize, level l>`, if one starts here.
    pub(crate) fn generic_params(&mut self) {
        if !self.at(LT) {
            return;
        }
        let m = self.start();
        self.bump();
        loop {
            if self.at_angle_end() || matches!(self.cur(), SEMI | L_CURLY | L_PAREN | R_CURLY) {
                break;
            }
            let before = self.pos;
            self.generic_param();
            if self.pos == before {
                self.err_bump("expected a generic parameter");
            }
            if !self.eat(COMMA) {
                break;
            }
        }
        self.closing_angle();
        self.complete(m, GENERIC_PARAM_LIST);
    }

    fn generic_param(&mut self) {
        let m = self.start();
        self.attrs();
        match self.cur() {
            LIFETIME => {
                self.bump();
                if self.eat(COLON) {
                    self.bounds();
                }
                self.complete(m, LIFETIME_PARAM);
            }
            CONST_KW => {
                self.bump();
                self.name("a name");
                self.expect(COLON);
                self.type_();
                if self.eat(EQ) {
                    self.generic_arg();
                }
                self.complete(m, CONST_PARAM);
            }
            IDENT if self.at_word("level") && self.nth(1) == IDENT => {
                self.bump();
                self.name("a name");
                self.complete(m, LEVEL_PARAM);
            }
            IDENT => {
                self.name("a name");
                if self.eat(COLON) {
                    self.bounds();
                }
                if self.eat(EQ) {
                    self.type_();
                }
                self.complete(m, TYPE_PARAM);
            }
            _ => {
                self.error("expected a generic parameter");
            }
        }
    }

    fn at_where_end(&self) -> bool {
        self.at_eof() || matches!(self.cur(), L_CURLY | SEMI | EQ | R_CURLY) || self.at_clause()
    }

    /// `where A: B, ...`, or `logic f` predicates without the keyword.
    pub(crate) fn where_clause(&mut self) {
        if !self.at(WHERE_KW) && !self.at_logic() {
            return;
        }
        let m = self.start();
        self.eat(WHERE_KW);
        while !self.at_where_end() {
            let before = self.pos;
            self.predicate();
            if self.pos == before {
                self.err_bump("expected a where predicate");
                continue;
            }
            if self.at_where_end() || self.at_logic() {
                continue;
            }
            if !self.eat(COMMA) {
                self.error("expected `,`");
                break;
            }
        }
        self.complete(m, WHERE_CLAUSE);
    }

    fn predicate(&mut self) {
        let m = self.start();
        if self.at_logic() {
            self.bump();
            self.name("a name");
            self.complete(m, LOGIC_PRED);
            return;
        }
        if self.at(IDENT) && self.nth(1) == GE {
            self.name_ref();
            self.bump();
            self.cond();
            self.complete(m, LEVEL_BOUND);
            return;
        }
        if self.at(FOR_KW) {
            self.for_binder();
        }
        if self.at(LIFETIME) {
            self.bump();
        } else if !self.type_() {
            self.complete(m, WHERE_PRED);
            return;
        }
        self.expect(COLON);
        self.bounds();
        self.complete(m, WHERE_PRED);
    }

    /// Items of a list up to `close`, separated by commas, trailing comma allowed.
    /// `element` returns false when it parsed nothing.
    pub(crate) fn comma_list(
        &mut self,
        close: crate::syntax_kind::SyntaxKind,
        mut element: impl FnMut(&mut Self) -> bool,
    ) {
        loop {
            if self.at(close) || self.at_eof() {
                break;
            }
            let before = self.pos;
            element(self);
            if self.pos == before {
                if matches!(self.cur(), SEMI | R_CURLY) {
                    break;
                }
                self.err_bump("unexpected token");
                continue;
            }
            if !self.eat(COMMA) {
                if !self.at(close) {
                    self.error(format!("expected `,` or {}", super::describe(close)));
                }
                break;
            }
        }
    }
}
