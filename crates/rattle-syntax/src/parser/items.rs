//! Items (`specs/Grammar/Items.antt`) and their recovery.

use super::extent;
use super::to_size;
use super::types::PathMode;
use super::{Marker, Parser};
use crate::syntax_kind::SyntaxKind::*;
use rowan::TextRange;

impl Parser<'_> {
    /// Items up to the end of the input, or up to a `}` when `in_braces`.
    pub(crate) fn items_until(&mut self, in_braces: bool) {
        loop {
            if self.at_eof() || (in_braces && self.at(R_CURLY)) {
                break;
            }
            let before = self.pos;
            self.item();
            if self.pos == before {
                self.recover_item();
            }
        }
    }

    /// Whether an item starts here, after its attributes.
    pub(crate) fn at_item_start(&self) -> bool {
        match self.cur() {
            PUB_KW | FINAL_KW | FN_KW | STRUCT_KW | ENUM_KW | TRAIT_KW | IMPL_KW | TYPE_KW
            | STATIC_KW | MOD_KW | GHOST_KW | USE_KW | EXTERN_KW => true,
            ASYNC_KW => matches!(self.nth(1), FN_KW | UNSAFE_KW),
            CONST_KW | UNSAFE_KW => self.nth(1) != L_CURLY,
            IDENT => self.at_macro_rules() || self.at_modifier_word(),
            _ => false,
        }
    }

    /// An item start that is safe to treat as the end of an unclosed block when it
    /// stands in the first column.
    pub(crate) fn at_top_level_item_start(&self) -> bool {
        (self.at(POUND) && matches!(self.nth(1), L_BRACK | BANG)) || self.at_item_start()
    }

    fn at_macro_rules(&self) -> bool {
        self.at_word("macro_rules") && self.nth(1) == BANG
    }

    /// `safe fn`, `safe static`, `asm fn`.
    fn at_modifier_word(&self) -> bool {
        (self.at_word("safe") && matches!(self.nth(1), FN_KW | STATIC_KW))
            || (self.at_word("asm") && self.nth(1) == FN_KW)
    }

    /// Whether `a::b!` starts here.
    fn at_macro_call_ahead(&self) -> bool {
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
        self.nth(i) == BANG
    }

    /// Skips unparsable input into one `ERROR` node, up to the next item start
    /// or an enclosing `}`. Consumes at least one token.
    fn recover_item(&mut self) {
        if self.at_eof() {
            return;
        }
        self.error("expected an item");
        let m = self.start();
        let mut depth = 0usize;
        let mut first = true;
        while !self.at_eof() {
            if !first {
                if depth == 0 && (self.at(R_CURLY) || self.at_top_level_item_start()) {
                    break;
                }
                if self.at_line_start() && self.at_top_level_item_start() {
                    break;
                }
            }
            first = false;
            match self.cur() {
                L_PAREN | L_BRACK | L_CURLY => depth += 1,
                R_PAREN | R_BRACK | R_CURLY => depth = depth.saturating_sub(1),
                _ => {}
            }
            self.bump();
        }
        self.complete(m, ERROR);
    }

    /// One item with its attributes, or an inner attribute.
    pub(crate) fn item(&mut self) {
        if !self.enter() {
            return;
        }
        let cp = self.start();
        if self.at(POUND) && self.nth(1) == BANG {
            self.attr();
        } else {
            self.attrs();
            self.item_after_attrs(cp);
        }
        self.leave();
    }

    /// An item whose attributes (from `cp`) were read already.
    pub(crate) fn item_after_attrs(&mut self, cp: Marker) {
        if self.at_macro_rules() {
            self.macro_rules(cp);
            return;
        }
        if (self.at_name() || self.at(COLON_COLON))
            && !self.at_modifier_word()
            && self.at_macro_call_ahead()
        {
            self.macro_item(cp);
            return;
        }
        let start = self.pos;
        self.visibility();
        self.modifiers();
        match self.cur() {
            FN_KW => self.fn_item(cp),
            STRUCT_KW => self.struct_item(cp),
            ENUM_KW => self.enum_item(cp),
            TRAIT_KW => self.trait_item(cp),
            IMPL_KW => self.impl_item(cp),
            TYPE_KW => self.type_alias(cp),
            CONST_KW => self.const_item(cp),
            STATIC_KW => self.static_item(cp),
            MOD_KW => self.mod_item(cp),
            USE_KW => self.use_item(cp),
            GHOST_KW => self.ghost_item(cp),
            EXTERN_KW => self.extern_item(cp),
            _ => {
                // When nothing was read, the caller recovers.
                if self.pos > start {
                    self.error("expected an item");
                }
            }
        }
    }

    fn macro_rules(&mut self, cp: Marker) {
        self.bump();
        self.bump();
        self.name("a macro name");
        let braced = self.at(L_CURLY);
        self.macro_group();
        if !braced && !self.eat(SEMI) {
            self.error("expected `;`");
        }
        self.complete(cp, MACRO_RULES);
    }

    fn macro_item(&mut self, cp: Marker) {
        self.path(PathMode::Expr);
        self.expect(BANG);
        let braced = self.at(L_CURLY);
        self.macro_group();
        if !braced && !self.eat(SEMI) {
            self.error("expected `;`");
        }
        self.complete(cp, MACRO_CALL);
    }

    fn visibility(&mut self) {
        if !self.at(PUB_KW) {
            return;
        }
        let m = self.start();
        self.bump();
        let restricted = self.at(L_PAREN)
            && (self.nth(1) == IN_KW
                || (matches!(self.nth(1), CRATE_KW | SELF_KW | SUPER_KW)
                    && self.nth(2) == R_PAREN));
        if restricted {
            self.bump();
            self.eat(IN_KW);
            self.path(PathMode::Use);
            self.expect(R_PAREN);
        }
        self.complete(m, VISIBILITY);
    }

    /// `final const async unsafe safe`, in this order, each at most once.
    fn modifiers(&mut self) {
        self.eat(FINAL_KW);
        if self.at(CONST_KW) && matches!(self.nth(1), ASYNC_KW | UNSAFE_KW | EXTERN_KW | FN_KW) {
            self.bump();
        }
        self.eat(ASYNC_KW);
        self.eat(UNSAFE_KW);
        if self.at_modifier_word() {
            self.bump();
        }
    }

    // ---- functions ----

    fn fn_item(&mut self, cp: Marker) {
        self.bump();
        self.fn_rest(cp);
    }

    /// After `fn`: name, generics, parameters, result, where clause, clauses, body.
    fn fn_rest(&mut self, cp: Marker) {
        self.name("a function name");
        self.generic_params();
        self.param_list();
        if self.at(ARROW) {
            let r = self.start();
            self.bump();
            self.type_();
            self.complete(r, RET_TYPE);
        }
        self.where_clause();
        self.contract_clauses();
        if !self.eat(SEMI) {
            if self.at(L_CURLY) {
                self.fn_body();
            } else {
                self.error("expected `{` or `;`");
            }
        }
        self.complete(cp, FN);
    }

    /// A function's body. The compiler delimits it by counting braces, and reads
    /// what is inside it apart; AnTT text there cannot reach past it. Where that
    /// scan and this parser disagree on the end, the compiler reports an error.
    fn fn_body(&mut self) {
        let Some(open) = self.toks.get(self.pos).copied() else {
            return;
        };
        let limit = self.limit();
        let all = self.text.as_bytes();
        let end = extent::close(all.get(..limit).unwrap_or(all), open.start, true);
        if end.is_none() {
            let range = TextRange::new(to_size(open.start), to_size(open.end));
            self.error_at(range, "this brace is never closed");
        }
        self.limits.push(end.unwrap_or(limit));
        self.block_end = None;
        self.block();
        self.limits.pop();
        let (Some(end), Some(ours)) = (end, self.block_end.take()) else {
            return;
        };
        if ours < end {
            // The body, as read inside, ended early; what is left is no part of it.
            if let Some(next) = self.toks.get(self.pos).copied() {
                if next.start < end {
                    let range = TextRange::new(to_size(next.start), to_size(next.end));
                    self.error_at(range, "expected the end of the body");
                }
            }
        } else if ours > end {
            // The body, as read inside, needs one more brace than the text has.
            self.error_at(TextRange::empty(to_size(end)), "expected `}`");
        }
    }

    /// An item in a body. The compiler skips it by the bracket tree and then reads
    /// it apart, which needs a `;` or braces at its end.
    pub(crate) fn item_in_body(&mut self, cp: Marker) {
        if let Some(first) = self.toks.get(self.pos).copied() {
            if extent::item_end(self.text, first.start, self.limit()).is_none() {
                let range = TextRange::new(to_size(first.start), to_size(first.end));
                self.error_at(range, "this item has no `;` or braces at its end");
            }
        }
        self.item_after_attrs(cp);
    }

    fn param_list(&mut self) {
        let m = self.start();
        if self.expect(L_PAREN) {
            self.comma_list(R_PAREN, |p| p.param());
            self.expect(R_PAREN);
        }
        self.complete(m, PARAM_LIST);
    }

    fn at_receiver(&self) -> bool {
        match self.cur() {
            SELF_KW => true,
            MUT_KW => self.nth(1) == SELF_KW,
            AMP => {
                let pin = self.nth_is_word(1, "pin")
                    && matches!(self.nth(2), MUT_KW | CONST_KW | SELF_KW);
                matches!(self.nth(1), LIFETIME | SELF_KW)
                    || (self.nth(1) == MUT_KW && self.nth(2) == SELF_KW)
                    || pin
            }
            _ => false,
        }
    }

    fn param(&mut self) -> bool {
        let m = self.start();
        self.hints(false);
        if self.at_receiver() {
            if self.eat(AMP) {
                self.eat(LIFETIME);
                if self.at_word("pin") && matches!(self.nth(1), MUT_KW | CONST_KW | SELF_KW) {
                    self.bump();
                }
                if !self.eat(MUT_KW) {
                    self.eat(CONST_KW);
                }
            } else {
                self.eat(MUT_KW);
            }
            let n = self.start();
            self.expect(SELF_KW);
            self.complete(n, NAME);
            if self.eat(COLON) {
                self.type_();
            }
            self.complete(m, SELF_PARAM);
            return true;
        }
        let ok = self.alternative();
        if ok && self.eat(COLON) {
            self.type_();
        }
        self.complete(m, PARAM);
        ok
    }

    // ---- structs and enums ----

    fn struct_item(&mut self, cp: Marker) {
        self.bump();
        self.name("a struct name");
        self.generic_params();
        if self.at(L_PAREN) {
            self.tuple_field_list();
            self.where_clause();
            if !self.eat(SEMI) {
                self.error("expected `;`");
            }
        } else {
            self.where_clause();
            if self.at(L_CURLY) {
                self.record_field_list();
            } else if !self.eat(SEMI) {
                self.error("expected `{`, `(` or `;`");
            }
        }
        self.complete(cp, STRUCT);
    }

    fn at_pin_field(&self) -> bool {
        self.at_word("pin")
            && matches!(
                self.nth(1),
                IDENT | SELF_KW | SELF_TYPE_KW | MUT_KW | CONST_KW
            )
    }

    fn record_field_list(&mut self) {
        let m = self.start();
        self.bump();
        self.comma_list(R_CURLY, |p| p.record_field());
        self.expect(R_CURLY);
        self.complete(m, RECORD_FIELD_LIST);
    }

    fn record_field(&mut self) -> bool {
        let f = self.start();
        self.attrs();
        self.visibility();
        if self.at(GHOST_KW) {
            self.bump();
            self.name("a field name");
            self.expect(COLON);
            self.antt_body();
            self.complete(f, GHOST_FIELD);
        } else {
            if self.at_word("pin") && self.nth(1) == IDENT {
                self.bump();
            }
            self.name("a field name");
            self.expect(COLON);
            self.type_();
            self.complete(f, RECORD_FIELD);
        }
        true
    }

    fn tuple_field_list(&mut self) {
        let m = self.start();
        self.bump();
        self.comma_list(R_PAREN, |p| {
            let f = p.start();
            p.attrs();
            p.visibility();
            if p.at_pin_field() {
                p.bump();
            }
            let ok = p.type_();
            p.complete(f, TUPLE_FIELD);
            ok
        });
        self.expect(R_PAREN);
        self.complete(m, TUPLE_FIELD_LIST);
    }

    fn enum_item(&mut self, cp: Marker) {
        self.bump();
        self.name("an enum name");
        self.generic_params();
        self.where_clause();
        if self.at(L_CURLY) {
            let m = self.start();
            self.bump();
            self.comma_list(R_CURLY, |p| p.variant());
            self.expect(R_CURLY);
            self.complete(m, VARIANT_LIST);
        } else {
            self.error("expected `{`");
        }
        self.complete(cp, ENUM);
    }

    fn variant(&mut self) -> bool {
        let v = self.start();
        self.attrs();
        self.name("a variant name");
        match self.cur() {
            L_CURLY => self.record_field_list(),
            L_PAREN => self.tuple_field_list(),
            _ => {}
        }
        if self.eat(EQ) {
            self.expr();
        }
        self.complete(v, VARIANT);
        true
    }

    // ---- traits, impls, aliases, constants ----

    fn assoc_item_list(&mut self) {
        let m = self.start();
        if self.expect(L_CURLY) {
            self.items_until(true);
            self.expect(R_CURLY);
        }
        self.complete(m, ASSOC_ITEM_LIST);
    }

    fn trait_item(&mut self, cp: Marker) {
        self.bump();
        self.name("a trait name");
        self.generic_params();
        if self.eat(COLON) {
            self.bounds();
        }
        self.where_clause();
        self.assoc_item_list();
        self.complete(cp, TRAIT);
    }

    fn impl_item(&mut self, cp: Marker) {
        self.bump();
        self.generic_params();
        if !self.eat(BANG) {
            self.eat(QUESTION);
        }
        self.type_();
        if self.eat(FOR_KW) {
            self.type_();
        }
        if self.at(AS_KW) {
            self.bump();
            self.name("a name");
        }
        self.where_clause();
        self.assoc_item_list();
        self.complete(cp, IMPL);
    }

    fn type_alias(&mut self, cp: Marker) {
        self.bump();
        self.name("a type name");
        self.generic_params();
        if self.eat(COLON) {
            self.bounds();
        }
        self.where_clause();
        if self.eat(EQ) {
            self.type_();
        }
        self.where_clause();
        if !self.eat(SEMI) {
            self.error("expected `;`");
        }
        self.complete(cp, TYPE_ALIAS);
    }

    /// A name or `_` for a constant or a static.
    pub(crate) fn value_name(&mut self) {
        if self.at(UNDERSCORE) {
            let n = self.start();
            self.bump();
            self.complete(n, NAME);
        } else {
            self.name("a name");
        }
    }

    fn const_item(&mut self, cp: Marker) {
        self.bump();
        self.value_name();
        self.expect(COLON);
        self.type_();
        if self.eat(EQ) {
            self.expr();
        }
        if !self.eat(SEMI) {
            self.error("expected `;`");
        }
        self.complete(cp, CONST);
    }

    fn static_item(&mut self, cp: Marker) {
        self.bump();
        self.eat(MUT_KW);
        self.value_name();
        self.expect(COLON);
        self.type_();
        if self.eat(EQ) {
            self.expr();
        }
        if !self.eat(SEMI) {
            self.error("expected `;`");
        }
        self.complete(cp, STATIC);
    }

    fn mod_item(&mut self, cp: Marker) {
        self.bump();
        self.name("a module name");
        if self.at(L_CURLY) {
            let m = self.start();
            self.bump();
            self.items_until(true);
            self.expect(R_CURLY);
            self.complete(m, ITEM_LIST);
        } else if !self.eat(SEMI) {
            self.error("expected `{` or `;`");
        }
        self.complete(cp, MODULE);
    }

    // ---- imports ----

    fn use_item(&mut self, cp: Marker) {
        self.bump();
        self.use_tree();
        if !self.eat(SEMI) {
            self.error("expected `;`");
        }
        self.complete(cp, USE);
    }

    fn use_tree(&mut self) {
        let m = self.start();
        match self.cur() {
            STAR => self.bump(),
            L_CURLY => self.use_tree_list(),
            _ => {
                if self.at(COLON_COLON) && matches!(self.nth(1), STAR | L_CURLY) {
                    // `::*` and `::{..}`: a root with nothing before.
                    self.bump();
                    if !self.eat(STAR) {
                        self.use_tree_list();
                    }
                    self.complete(m, USE_TREE);
                    return;
                } else if self.at_name() || self.at(COLON_COLON) {
                    self.path(PathMode::Use);
                } else {
                    self.error("expected a path");
                    self.complete(m, USE_TREE);
                    return;
                }
                if self.at(COLON_COLON) {
                    self.bump();
                    match self.cur() {
                        STAR => self.bump(),
                        L_CURLY => self.use_tree_list(),
                        _ => self.error("expected `*` or `{`"),
                    }
                } else if self.at(AS_KW) {
                    let r = self.start();
                    self.bump();
                    if !self.eat(UNDERSCORE) {
                        self.name("a name");
                    }
                    self.complete(r, RENAME);
                }
            }
        }
        self.complete(m, USE_TREE);
    }

    fn use_tree_list(&mut self) {
        let l = self.start();
        self.bump();
        self.comma_list(R_CURLY, |p| {
            let before = p.pos;
            p.use_tree();
            p.pos > before
        });
        self.expect(R_CURLY);
        self.complete(l, USE_TREE_LIST);
    }

    // ---- extern and ghost ----

    fn extern_item(&mut self, cp: Marker) {
        if self.nth(1) == CRATE_KW {
            self.bump();
            self.bump();
            self.name("a crate name");
            if self.eat(AS_KW) {
                let r = self.start();
                if !self.eat(UNDERSCORE) {
                    self.name("a name");
                }
                self.complete(r, RENAME);
            }
            if !self.eat(SEMI) {
                self.error("expected `;`");
            }
            self.complete(cp, EXTERN_CRATE);
            return;
        }
        let a = self.start();
        self.bump();
        if !self.eat(STRING) {
            self.error("expected an ABI string");
        }
        self.complete(a, ABI);
        match self.cur() {
            FN_KW => self.fn_item(cp),
            L_CURLY => {
                self.assoc_item_list();
                self.complete(cp, EXTERN_BLOCK);
            }
            _ => {
                self.error("expected `fn` or `{`");
                self.complete(cp, EXTERN_BLOCK);
            }
        }
    }

    /// `ghost { .. };` and `ghost name: { .. } = { .. };`
    fn ghost_item(&mut self, cp: Marker) {
        self.bump();
        if self.at(L_CURLY) {
            self.antt_body();
            if !self.eat(SEMI) {
                self.error("expected `;`");
            }
            self.complete(cp, GHOST_USE);
            return;
        }
        self.name("a name");
        if self.eat(COLON) {
            self.antt_body();
        }
        if self.eat(EQ) {
            self.antt_body();
        }
        if !self.eat(SEMI) {
            self.error("expected `;`");
        }
        self.complete(cp, GHOST_ITEM);
    }
}
