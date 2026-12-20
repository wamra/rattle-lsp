//! Indexing one file: parse, then extract definitions, scopes, imports,
//! references and textual mentions as plain data.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rattle_syntax::SyntaxKind::{self, *};
use rattle_syntax::{SyntaxNode, TextRange};

use crate::model::*;

/// The default limit on how deep the tree may nest before indexing stops
/// descending (a guard against stack exhaustion).
pub const DEFAULT_MAX_DEPTH: u32 = 1500;

fn span(r: TextRange) -> Span {
    Span::new(u32::from(r.start()), u32::from(r.end()))
}

fn node_span(n: &SyntaxNode) -> Span {
    span(n.text_range())
}

fn child_of(n: &SyntaxNode, kind: SyntaxKind) -> Option<SyntaxNode> {
    n.children().find(|c| c.kind() == kind)
}

fn is_item_kind(k: SyntaxKind) -> bool {
    matches!(
        k,
        FN | STRUCT
            | ENUM
            | TRAIT
            | IMPL
            | TYPE_ALIAS
            | CONST
            | STATIC
            | MODULE
            | USE
            | EXTERN_CRATE
            | EXTERN_BLOCK
            | MACRO_RULES
            | GHOST_ITEM
            | GHOST_USE
    )
}

struct Local {
    name: Span,
    def: u32,
    ns: u8,
}

struct Builder<'a> {
    text: &'a str,
    max_depth: u32,
    depth: u32,
    out: FileIndex,
    scope: u32,
    parent: u32,
    ctx_def: u32,
    locals: Vec<Local>,
    labels: Vec<(Span, u32)>,
    /// Set while walking the members of an impl or trait: generics stay visible.
    in_member: bool,
}

/// Indexes `text`. Never panics on any input; deeply nested input stops
/// being descended into and sets `depth_capped`.
pub fn index_file(text: Arc<str>, ext: Ext, max_depth: u32) -> FileIndex {
    let parse = rattle_syntax::parse(&text);
    let root = parse.syntax();
    let errors: Vec<(Span, String)> = parse
        .errors()
        .iter()
        .map(|e| (span(e.range), e.message.clone()))
        .collect();
    let len = text.len() as u32;
    let t = text.clone();
    let mut b = Builder {
        text: &t,
        max_depth,
        depth: 0,
        out: FileIndex {
            text: text.clone(),
            ext,
            errors,
            defs: Vec::new(),
            scopes: Vec::new(),
            imports: Vec::new(),
            paths: Vec::new(),
            refs: Vec::new(),
            ref_order: Vec::new(),
            mentions: Vec::new(),
            mod_decls: Vec::new(),
            impls: Vec::new(),
            contracts: Vec::new(),
            depth_capped: false,
            skeleton: 0,
        },
        scope: 0,
        parent: 0,
        ctx_def: NONE,
        locals: Vec::new(),
        labels: Vec::new(),
        in_member: false,
    };
    // Definition 0 is the file's root module; scope 0 is its scope.
    b.out.scopes.push(Scope {
        kind: ScopeKind::Module,
        parent: NONE,
        owner: 0,
        incomplete_macro: false,
        incomplete_derive: false,
        span: Span::new(0, len),
    });
    b.out.defs.push(Def {
        kind: DefKind::Module,
        vis: Vis::Public,
        name: Span::default(),
        range: Span::new(0, len),
        sig: Span::new(0, 0),
        parent: NONE,
        scope: NONE,
        first_child: NONE,
        last_child: NONE,
        next: NONE,
        body_scope: 0,
        flags: flags::FILE_ROOT,
    });
    b.item_list(&root);
    b.finish()
}

impl<'a> Builder<'a> {
    fn finish(mut self) -> FileIndex {
        let refs = &self.out.refs;
        let mut order: Vec<u32> = (0..refs.len() as u32).collect();
        order.sort_by_key(|&i| (refs[i as usize].span.start, refs[i as usize].span.end));
        self.out.ref_order = order;
        self.out.skeleton = self.skeleton();
        self.out
    }

    fn skeleton(&self) -> u64 {
        let mut h = DefaultHasher::new();
        let o = &self.out;
        for d in &o.defs {
            if d.kind.is_local() {
                continue;
            }
            (
                d.kind as u8,
                d.vis as u8,
                d.parent,
                d.scope,
                d.flags,
                d.body_scope,
            )
                .hash(&mut h);
            o.slice(d.name).hash(&mut h);
        }
        for s in &o.scopes {
            (
                s.kind as u8,
                s.parent,
                s.owner,
                s.incomplete_macro,
                s.incomplete_derive,
            )
                .hash(&mut h);
        }
        let seg_names = |h: &mut DefaultHasher, p: &PathRec| {
            p.global.hash(h);
            p.qualified.hash(h);
            p.scope.hash(h);
            p.ctx_def.hash(h);
            for &r in &p.segs {
                o.slice(o.refs[r as usize].span).hash(h);
            }
        };
        for i in &o.imports {
            (i.scope, i.vis as u8, i.kind as u8, i.underscore).hash(&mut h);
            if let Some(a) = i.alias {
                o.slice(a).hash(&mut h);
            }
            seg_names(&mut h, &o.paths[i.path as usize]);
        }
        for im in &o.impls {
            im.def.hash(&mut h);
            for p in [im.self_path, im.trait_path] {
                if p != NONE {
                    seg_names(&mut h, &o.paths[p as usize]);
                }
            }
        }
        for m in &o.mod_decls {
            m.def.hash(&mut h);
            m.path_attr.hash(&mut h);
        }
        o.errors.is_empty().hash(&mut h);
        h.finish()
    }

    // ---- definitions ----

    fn add_def(
        &mut self,
        kind: DefKind,
        name: Option<&SyntaxNode>,
        range: Span,
        vis: Vis,
        flags: u16,
    ) -> u32 {
        let idx = self.out.defs.len() as u32;
        let member = matches!(
            self.out.defs.get(self.parent as usize).map(|d| d.kind),
            Some(
                DefKind::Impl | DefKind::Trait | DefKind::Enum | DefKind::Struct | DefKind::Variant
            )
        );
        let flags = if member && !kind.is_local() {
            flags | flags::MEMBER
        } else {
            flags
        };
        self.out.defs.push(Def {
            kind,
            vis,
            name: name.map(node_span).unwrap_or_default(),
            range,
            sig: range,
            parent: self.parent,
            scope: self.scope,
            first_child: NONE,
            last_child: NONE,
            next: NONE,
            body_scope: NONE,
            flags,
        });
        let parent = self.parent;
        if let Some(p) = self.out.defs.get_mut(parent as usize) {
            let last = p.last_child;
            if last == NONE {
                p.first_child = idx;
            }
            p.last_child = idx;
            if last != NONE {
                self.out.defs[last as usize].next = idx;
            }
        }
        idx
    }

    fn vis_of(&self, n: &SyntaxNode) -> Vis {
        match child_of(n, VISIBILITY) {
            None => Vis::Private,
            Some(v) => {
                if v.text().to_string().trim() == "pub" {
                    Vis::Public
                } else {
                    Vis::Restricted
                }
            }
        }
    }

    fn new_scope(&mut self, kind: ScopeKind, owner: u32, range: Span) -> u32 {
        let idx = self.out.scopes.len() as u32;
        self.out.scopes.push(Scope {
            kind,
            parent: self.scope,
            owner,
            incomplete_macro: false,
            incomplete_derive: false,
            span: range,
        });
        idx
    }

    // ---- walking ----

    fn enter(&mut self) -> bool {
        self.depth += 1;
        if self.depth > self.max_depth {
            self.out.depth_capped = true;
            self.depth -= 1;
            return false;
        }
        true
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    /// The items of a source file, module or associated item list.
    fn item_list(&mut self, list: &SyntaxNode) {
        for c in list.children() {
            if is_item_kind(c.kind()) {
                self.item(&c);
            } else if c.kind() == MACRO_CALL {
                self.scope_flag_macro();
                self.visit(&c);
            } else if c.kind() == ATTR {
                self.attr(&c);
            } else if c.kind() == ERROR {
                self.visit(&c);
            }
        }
    }

    fn scope_flag_macro(&mut self) {
        if let Some(s) = self.out.scopes.get_mut(self.scope as usize) {
            s.incomplete_macro = true;
        }
    }

    fn scope_flag_derive(&mut self) {
        if let Some(s) = self.out.scopes.get_mut(self.scope as usize) {
            s.incomplete_derive = true;
        }
    }

    /// Attributes: `derive` marks the scope; the rest are read for flags by their callers.
    fn attr(&mut self, a: &SyntaxNode) {
        if let Some(p) = child_of(a, PATH) {
            let t = p.text().to_string();
            if t.trim() == "derive" {
                self.scope_flag_derive();
            }
        }
        for c in a.children() {
            if c.kind() == TOKEN_TREE {
                self.mentions(&c, MentionKind::TokenTree);
            }
        }
    }

    fn attr_flags(&mut self, item: &SyntaxNode) -> (u16, Option<String>) {
        let mut fl = 0u16;
        let mut path = None;
        for a in item.children().filter(|c| c.kind() == ATTR) {
            self.attr(&a);
            let t: String = a
                .text()
                .to_string()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            if t.contains("macro_export") {
                fl |= flags::EXPORTED;
            }
            if t.contains("lang=\"prelude\"") {
                fl |= flags::PRELUDE;
            }
            if let Some(rest) = t.strip_prefix("#[path=\"") {
                if let Some(p) = rest.split('"').next() {
                    path = Some(p.to_owned());
                }
            }
        }
        (fl, path)
    }

    fn mentions(&mut self, n: &SyntaxNode, kind: MentionKind) {
        for el in n.descendants_with_tokens() {
            if let rowan::NodeOrToken::Token(t) = el {
                if t.kind() == IDENT {
                    self.out.mentions.push(Mention {
                        span: span(t.text_range()),
                        kind,
                    });
                }
            }
        }
    }

    fn item(&mut self, n: &SyntaxNode) {
        if !self.enter() {
            return;
        }
        let range = node_span(n);
        let vis = self.vis_of(n);
        let (fl, path_attr) = self.attr_flags(n);
        // Items start a new context: locals of an enclosing body are not visible,
        // generics of an enclosing impl or trait are.
        let saved_locals = if self.in_member {
            None
        } else {
            Some(std::mem::take(&mut self.locals))
        };
        let saved_labels = std::mem::take(&mut self.labels);
        let locals_mark = self.locals.len();
        let saved_member = self.in_member;
        self.in_member = false;
        let defs_before = self.out.defs.len();
        match n.kind() {
            FN => self.fn_item(n, range, vis, fl),
            STRUCT => self.struct_item(n, range, vis),
            ENUM => self.enum_item(n, range, vis),
            TRAIT => self.trait_item(n, range, vis),
            IMPL => self.impl_item(n, range),
            TYPE_ALIAS => self.simple_item(n, DefKind::TypeAlias, range, vis, fl),
            CONST => self.simple_item(n, DefKind::Const, range, vis, fl),
            STATIC => self.simple_item(n, DefKind::Static, range, vis, fl),
            MODULE => self.module_item(n, range, vis, fl, path_attr),
            USE => {
                if let Some(t) = child_of(n, USE_TREE) {
                    self.use_tree(&t, Vec::new(), vis);
                }
            }
            EXTERN_CRATE => {
                let name = child_of(n, NAME);
                let alias = child_of(n, RENAME).and_then(|r| child_of(&r, NAME));
                if let Some(nm) = alias.as_ref().or(name.as_ref()) {
                    let d = self.add_def(DefKind::ExternCrate, Some(nm), range, vis, 0);
                    let _ = d;
                }
            }
            EXTERN_BLOCK => {
                if let Some(list) = child_of(n, ASSOC_ITEM_LIST) {
                    self.item_list(&list);
                }
            }
            MACRO_RULES => {
                let name = child_of(n, NAME);
                self.add_def(
                    DefKind::Macro,
                    name.as_ref(),
                    range,
                    vis,
                    fl & flags::EXPORTED,
                );
                if let Some(tt) = child_of(n, TOKEN_TREE) {
                    self.mentions(&tt, MentionKind::TokenTree);
                }
            }
            GHOST_ITEM | GHOST_USE => {
                if n.kind() == GHOST_ITEM {
                    let name = child_of(n, NAME);
                    self.add_def(DefKind::Ghost, name.as_ref(), range, vis, 0);
                }
                for c in n.children().filter(|c| c.kind() == CONTRACT_BODY) {
                    self.mentions(&c, MentionKind::Contract);
                }
            }
            _ => {}
        }
        self.fix_signature(n, defs_before, range);
        if n.children().any(|a| {
            a.kind() == ATTR
                && child_of(&a, PATH).is_some_and(|p| p.text().to_string().trim() == "derive")
        }) {
            if let Some(d) = self.out.defs.get_mut(defs_before) {
                if d.range == range && !d.kind.is_local() {
                    d.flags |= flags::HAS_DERIVE;
                }
            }
        }
        self.in_member = saved_member;
        self.labels = saved_labels;
        match saved_locals {
            Some(l) => self.locals = l,
            None => self.locals.truncate(locals_mark),
        }
        self.leave();
    }

    fn simple_item(&mut self, n: &SyntaxNode, kind: DefKind, range: Span, vis: Vis, fl: u16) {
        let name = child_of(n, NAME);
        let d = self.add_def(kind, name.as_ref(), range, vis, fl);
        let (op, oc) = (self.parent, self.ctx_def);
        self.parent = d;
        let mark = self.locals.len();
        self.generics(n);
        for c in n.children() {
            if !matches!(c.kind(), NAME | VISIBILITY | ATTR | GENERIC_PARAM_LIST) {
                self.visit(&c);
            }
        }
        self.locals.truncate(mark);
        self.parent = op;
        self.ctx_def = oc;
    }

    fn module_item(
        &mut self,
        n: &SyntaxNode,
        range: Span,
        vis: Vis,
        fl: u16,
        path_attr: Option<String>,
    ) {
        let name = child_of(n, NAME);
        let list = child_of(n, ITEM_LIST);
        let fl = fl & flags::PRELUDE
            | if list.is_none() {
                flags::OUT_OF_LINE
            } else {
                0
            };
        let d = self.add_def(DefKind::Module, name.as_ref(), range, vis, fl);
        match list {
            None => self.out.mod_decls.push(ModDecl { def: d, path_attr }),
            Some(list) => {
                let (os, op) = (self.scope, self.parent);
                let sc = self.new_scope(ScopeKind::Module, d, node_span(&list));
                self.out.defs[d as usize].body_scope = sc;
                self.scope = sc;
                self.parent = d;
                self.item_list(&list);
                self.scope = os;
                self.parent = op;
            }
        }
    }

    fn fn_item(&mut self, n: &SyntaxNode, range: Span, vis: Vis, fl: u16) {
        let name = child_of(n, NAME);
        let d = self.add_def(DefKind::Fn, name.as_ref(), range, vis, fl);
        let op = self.parent;
        self.parent = d;
        let mark = self.locals.len();
        self.generics(n);
        let mut body = None;
        for c in n.children() {
            match c.kind() {
                PARAM_LIST => self.params(&c, d),
                BLOCK_EXPR => body = Some(c),
                CONTRACT_CLAUSE => {
                    for b in c.children() {
                        if b.kind() == CONTRACT_BODY {
                            self.mentions(&b, MentionKind::Contract);
                        }
                    }
                }
                NAME | VISIBILITY | ATTR | GENERIC_PARAM_LIST => {}
                _ => self.visit(&c),
            }
        }
        if let Some(b) = body {
            self.visit(&b);
        }
        self.locals.truncate(mark);
        self.parent = op;
    }

    fn params(&mut self, list: &SyntaxNode, owner: u32) {
        let _ = owner;
        for c in list.children() {
            match c.kind() {
                SELF_PARAM => {
                    if let Some(nm) = child_of(&c, NAME) {
                        let d =
                            self.add_def(DefKind::Param, Some(&nm), node_span(&c), Vis::Private, 0);
                        self.locals.push(Local {
                            name: node_span(&nm),
                            def: d,
                            ns: ns::VALUES,
                        });
                    }
                    for t in c.children() {
                        if t.kind() != NAME {
                            self.visit(&t);
                        }
                    }
                }
                PARAM => {
                    let mut binds = Vec::new();
                    for p in c.children() {
                        if is_pat(p.kind()) {
                            self.pat(&p, &mut binds, DefKind::Param);
                        } else {
                            self.visit(&p);
                        }
                    }
                    self.declare(binds);
                }
                _ => self.visit(&c),
            }
        }
    }

    fn generics(&mut self, n: &SyntaxNode) {
        let Some(list) = child_of(n, GENERIC_PARAM_LIST) else {
            return;
        };
        for p in list.children() {
            match p.kind() {
                TYPE_PARAM | CONST_PARAM | LEVEL_PARAM => {
                    if let Some(nm) = child_of(&p, NAME) {
                        let (kind, nsm) = if p.kind() == TYPE_PARAM {
                            (DefKind::TypeParam, ns::TYPES)
                        } else {
                            (DefKind::ConstParam, ns::TYPES | ns::VALUES)
                        };
                        let d = self.add_def(kind, Some(&nm), node_span(&p), Vis::Private, 0);
                        self.locals.push(Local {
                            name: node_span(&nm),
                            def: d,
                            ns: nsm,
                        });
                    }
                }
                _ => {}
            }
        }
        // Bounds and defaults may name any parameter, so they are read after.
        for p in list.children() {
            for c in p.children() {
                if c.kind() != NAME {
                    self.visit(&c);
                }
            }
        }
        for c in n.children().filter(|c| c.kind() == WHERE_CLAUSE) {
            self.visit(&c);
        }
    }

    fn struct_item(&mut self, n: &SyntaxNode, range: Span, vis: Vis) {
        let name = child_of(n, NAME);
        let value = child_of(n, RECORD_FIELD_LIST).is_none();
        let d = self.add_def(
            DefKind::Struct,
            name.as_ref(),
            range,
            vis,
            if value { flags::VALUE_CTOR } else { 0 },
        );
        let (op, oc) = (self.parent, self.ctx_def);
        self.parent = d;
        self.ctx_def = d;
        let mark = self.locals.len();
        self.generics(n);
        for c in n.children() {
            match c.kind() {
                RECORD_FIELD_LIST | TUPLE_FIELD_LIST => self.fields(&c),
                NAME | VISIBILITY | ATTR | GENERIC_PARAM_LIST | WHERE_CLAUSE => {}
                _ => self.visit(&c),
            }
        }
        self.locals.truncate(mark);
        self.parent = op;
        self.ctx_def = oc;
    }

    fn fields(&mut self, list: &SyntaxNode) {
        for f in list.children() {
            match f.kind() {
                RECORD_FIELD => {
                    let name = child_of(&f, NAME);
                    let vis = self.vis_of(&f);
                    if name.is_some() {
                        self.add_def(DefKind::Field, name.as_ref(), node_span(&f), vis, 0);
                    }
                    for c in f.children() {
                        if !matches!(c.kind(), NAME | VISIBILITY | ATTR) {
                            self.visit(&c);
                        }
                    }
                }
                _ => self.visit(&f),
            }
        }
    }

    fn enum_item(&mut self, n: &SyntaxNode, range: Span, vis: Vis) {
        let name = child_of(n, NAME);
        let d = self.add_def(DefKind::Enum, name.as_ref(), range, vis, 0);
        let (op, oc) = (self.parent, self.ctx_def);
        self.parent = d;
        self.ctx_def = d;
        let mark = self.locals.len();
        self.generics(n);
        for c in n.children() {
            match c.kind() {
                VARIANT_LIST => {
                    for v in c.children() {
                        if v.kind() != VARIANT {
                            self.visit(&v);
                            continue;
                        }
                        let vn = child_of(&v, NAME);
                        let vd = self.add_def(
                            DefKind::Variant,
                            vn.as_ref(),
                            node_span(&v),
                            Vis::Public,
                            0,
                        );
                        let ovp = self.parent;
                        self.parent = vd;
                        for f in v.children() {
                            match f.kind() {
                                RECORD_FIELD_LIST | TUPLE_FIELD_LIST => self.fields(&f),
                                NAME | ATTR => {}
                                _ => self.visit(&f),
                            }
                        }
                        self.parent = ovp;
                    }
                }
                NAME | VISIBILITY | ATTR | GENERIC_PARAM_LIST | WHERE_CLAUSE => {}
                _ => self.visit(&c),
            }
        }
        self.locals.truncate(mark);
        self.parent = op;
        self.ctx_def = oc;
    }

    fn trait_item(&mut self, n: &SyntaxNode, range: Span, vis: Vis) {
        let name = child_of(n, NAME);
        let d = self.add_def(DefKind::Trait, name.as_ref(), range, vis, 0);
        let (op, oc) = (self.parent, self.ctx_def);
        self.parent = d;
        self.ctx_def = d;
        let mark = self.locals.len();
        self.generics(n);
        for c in n.children() {
            match c.kind() {
                ASSOC_ITEM_LIST => {
                    let sm = self.in_member;
                    self.in_member = true;
                    self.item_list(&c);
                    self.in_member = sm;
                }
                NAME | VISIBILITY | ATTR | GENERIC_PARAM_LIST | WHERE_CLAUSE => {}
                _ => self.visit(&c),
            }
        }
        self.locals.truncate(mark);
        self.parent = op;
        self.ctx_def = oc;
    }

    fn impl_item(&mut self, n: &SyntaxNode, range: Span) {
        let d = self.add_def(DefKind::Impl, None, range, Vis::Public, 0);
        let (op, oc) = (self.parent, self.ctx_def);
        self.parent = d;
        self.ctx_def = d;
        let mark = self.locals.len();
        self.generics(n);
        let types: Vec<SyntaxNode> = n.children().filter(|c| is_type(c.kind())).collect();
        let (trait_ty, self_ty) = match types.as_slice() {
            [a, b] => (Some(a.clone()), Some(b.clone())),
            [a] => (None, Some(a.clone())),
            _ => (None, None),
        };
        let mut info = ImplInfo {
            def: d,
            self_path: NONE,
            trait_path: NONE,
        };
        for (ty, is_self) in [(trait_ty, false), (self_ty, true)] {
            let Some(ty) = ty else { continue };
            let before = self.out.paths.len() as u32;
            self.visit(&ty);
            if self.out.paths.len() as u32 > before && main_path(&ty).is_some() {
                if is_self {
                    info.self_path = before;
                } else {
                    info.trait_path = before;
                }
            }
        }
        self.out.impls.push(info);
        for c in n.children() {
            match c.kind() {
                ASSOC_ITEM_LIST => {
                    let sm = self.in_member;
                    self.in_member = true;
                    self.item_list(&c);
                    self.in_member = sm;
                }
                k if is_type(k) => {}
                NAME | VISIBILITY | ATTR | GENERIC_PARAM_LIST | WHERE_CLAUSE => {}
                _ => self.visit(&c),
            }
        }
        self.locals.truncate(mark);
        self.parent = op;
        self.ctx_def = oc;
    }

    // ---- use trees ----

    fn use_tree(&mut self, t: &SyntaxNode, prefix: Vec<u32>, vis: Vis) {
        if !self.enter() {
            return;
        }
        let mut segs = prefix;
        let mut global = false;
        if let Some(p) = child_of(t, PATH) {
            let (list, g) = flatten_path(&p);
            global = g;
            for seg in list {
                let Some(nr) = seg.and_then(|s| child_of(&s, NAME_REF)) else {
                    continue;
                };
                let idx = self.out.refs.len() as u32;
                self.out.refs.push(Ref {
                    span: node_span(&nr),
                    kind: RefKind::Path,
                    path: NONE,
                    seg: segs.len() as u16,
                    local: NONE,
                    aux: NONE,
                    scope: self.scope,
                    flags: 0,
                });
                segs.push(idx);
            }
        }
        let _ = global;
        let sub = child_of(t, USE_TREE_LIST);
        let is_glob = t.children_with_tokens().any(|e| e.kind() == STAR);
        let rename = child_of(t, RENAME);
        if let Some(list) = sub {
            for c in list.children().filter(|c| c.kind() == USE_TREE) {
                self.use_tree(&c, segs.clone(), vis);
            }
        } else if !segs.is_empty() {
            let (kind, alias, underscore) = if is_glob {
                (ImportKind::Glob, None, false)
            } else {
                let (alias, underscore) = match &rename {
                    Some(r) => match child_of(r, NAME) {
                        Some(nm) => (Some(node_span(&nm)), false),
                        None => (None, true),
                    },
                    None => (None, false),
                };
                let last = segs.last().copied().unwrap_or(0);
                let is_self =
                    self.out.slice(self.out.refs[last as usize].span) == "self" && segs.len() > 1;
                (
                    if is_self {
                        ImportKind::SelfImport
                    } else {
                        ImportKind::Single
                    },
                    alias,
                    underscore,
                )
            };
            let path_idx = self.out.paths.len() as u32;
            for (i, &r) in segs.iter().enumerate() {
                let rf = &mut self.out.refs[r as usize];
                if rf.path == NONE {
                    rf.path = path_idx;
                    rf.seg = i as u16;
                }
            }
            self.out.paths.push(PathRec {
                segs,
                global,
                qualified: false,
                scope: self.scope,
                ctx_def: self.ctx_def,
                ctx: PathCtx::Use,
                ns: ns::ALL,
            });
            self.out.imports.push(Import {
                scope: self.scope,
                vis,
                path: path_idx,
                kind,
                alias,
                underscore,
                span: node_span(t),
            });
        }
        self.leave();
    }

    // ---- bodies, expressions, types ----

    fn declare(&mut self, binds: Vec<Local>) {
        self.locals.extend(binds);
    }

    fn lookup_local(&self, name: &str, mask: u8) -> Option<u32> {
        self.locals
            .iter()
            .rev()
            .find(|l| {
                l.ns & mask != 0
                    && self.text.get(l.name.start as usize..l.name.end as usize) == Some(name)
            })
            .map(|l| l.def)
    }

    fn lookup_label(&self, name: &str) -> Option<u32> {
        self.labels
            .iter()
            .rev()
            .find(|(s, _)| self.text.get(s.start as usize..s.end as usize) == Some(name))
            .map(|(_, d)| *d)
    }

    /// Reads a pattern: creates the refs of its paths and collects the bindings.
    fn pat(&mut self, p: &SyntaxNode, binds: &mut Vec<Local>, kind: DefKind) {
        if !self.enter() {
            return;
        }
        match p.kind() {
            IDENT_PAT => {
                if let Some(nm) = child_of(p, NAME) {
                    let text = nm.text().to_string();
                    let upper = text.chars().next().is_some_and(|c| c.is_uppercase());
                    if upper {
                        // Probably a constant or a unit variant; resolved later.
                        self.out.refs.push(Ref {
                            span: node_span(&nm),
                            kind: RefKind::IdentPat,
                            path: NONE,
                            seg: 0,
                            local: NONE,
                            aux: NONE,
                            scope: self.scope,
                            flags: 0,
                        });
                    } else {
                        let d = self.add_def(kind, Some(&nm), node_span(p), Vis::Private, 0);
                        binds.push(Local {
                            name: node_span(&nm),
                            def: d,
                            ns: ns::VALUES,
                        });
                    }
                }
                for c in p.children() {
                    if c.kind() != NAME {
                        self.pat_or_visit(&c, binds, kind);
                    }
                }
            }
            RECORD_PAT => {
                let mut rec = NONE;
                for c in p.children() {
                    match c.kind() {
                        PATH => {
                            let before = self.out.paths.len() as u32;
                            self.visit(&c);
                            if self.out.paths.len() as u32 > before {
                                rec = before;
                            }
                        }
                        RECORD_PAT_FIELD_LIST => {
                            for f in c.children() {
                                self.record_pat_field(&f, rec, binds, kind);
                            }
                        }
                        _ => self.pat_or_visit(&c, binds, kind),
                    }
                }
            }
            _ => {
                for c in p.children() {
                    self.pat_or_visit(&c, binds, kind);
                }
            }
        }
        self.leave();
    }

    fn record_pat_field(
        &mut self,
        f: &SyntaxNode,
        rec: u32,
        binds: &mut Vec<Local>,
        kind: DefKind,
    ) {
        if f.kind() != RECORD_PAT_FIELD {
            self.pat_or_visit(f, binds, kind);
            return;
        }
        let mut seen_field = false;
        for c in f.children() {
            match c.kind() {
                NAME_REF => {
                    seen_field = true;
                    self.push_field_ref(&c, RefKind::RecordField, rec);
                }
                k if is_pat(k) => {
                    if !seen_field && k == IDENT_PAT {
                        // Shorthand `S { a }`: the name is the field too.
                        if let Some(nm) = child_of(&c, NAME) {
                            self.out.refs.push(Ref {
                                span: node_span(&nm),
                                kind: RefKind::RecordField,
                                path: NONE,
                                seg: 0,
                                local: NONE,
                                aux: rec,
                                scope: self.scope,
                                flags: 0,
                            });
                        }
                    }
                    self.pat(&c, binds, kind);
                }
                _ => self.visit(&c),
            }
        }
    }

    fn pat_or_visit(&mut self, c: &SyntaxNode, binds: &mut Vec<Local>, kind: DefKind) {
        if is_pat(c.kind()) {
            self.pat(c, binds, kind);
        } else {
            self.visit(c);
        }
    }

    fn push_field_ref(&mut self, nr: &SyntaxNode, kind: RefKind, aux: u32) {
        self.out.refs.push(Ref {
            span: node_span(nr),
            kind,
            path: NONE,
            seg: 0,
            local: NONE,
            aux,
            scope: self.scope,
            flags: if kind == RefKind::Method {
                ref_flags::CALL
            } else {
                0
            },
        });
    }

    fn label_decl(&mut self, n: &SyntaxNode) -> Option<(Span, u32)> {
        let l = child_of(n, LABEL)?;
        let tok = l
            .children_with_tokens()
            .filter_map(|e| e.into_token())
            .find(|t| t.kind() == LIFETIME)?;
        let sp = span(tok.text_range());
        let d = self.add_def_span(DefKind::Label, sp, node_span(&l));
        Some((sp, d))
    }

    fn add_def_span(&mut self, kind: DefKind, name: Span, range: Span) -> u32 {
        let d = self.add_def(kind, None, range, Vis::Private, 0);
        self.out.defs[d as usize].name = name;
        d
    }

    fn block(&mut self, n: &SyntaxNode) {
        let has_items = n.children().any(|c| is_item_kind(c.kind()));
        let os = self.scope;
        if has_items {
            let sc = self.new_scope(ScopeKind::Block, self.parent, node_span(n));
            self.scope = sc;
        }
        let mark = self.locals.len();
        let lmark = self.labels.len();
        let label = self.label_decl(n);
        if let Some(l) = label {
            self.labels.push(l);
        }
        for c in n.children() {
            match c.kind() {
                k if is_item_kind(k) => self.item(&c),
                LET_STMT => self.let_stmt(&c),
                LABEL => {}
                _ => self.visit(&c),
            }
        }
        self.locals.truncate(mark);
        self.labels.truncate(lmark);
        self.scope = os;
    }

    fn let_stmt(&mut self, n: &SyntaxNode) {
        let mut pat = None;
        let mut else_block = None;
        for c in n.children() {
            match c.kind() {
                k if is_pat(k) && pat.is_none() => pat = Some(c),
                LET_ELSE => else_block = Some(c),
                _ => self.visit(&c),
            }
        }
        if let Some(e) = else_block {
            self.visit(&e);
        }
        if let Some(p) = pat {
            let mut binds = Vec::new();
            self.pat(&p, &mut binds, DefKind::Local);
            self.declare(binds);
        }
    }

    /// Visits `n` with the bindings of `pat` in scope for the rest of `n`'s children.
    fn visit(&mut self, n: &SyntaxNode) {
        if !self.enter() {
            return;
        }
        match n.kind() {
            TOKEN_TREE => self.mentions(n, MentionKind::TokenTree),
            CONTRACT_BODY => self.mentions(n, MentionKind::Contract),
            PATH => self.path(n),
            MACRO_CALL => {
                for c in n.children() {
                    match c.kind() {
                        TOKEN_TREE => self.mentions(&c, MentionKind::TokenTree),
                        CONTRACT_BODY => self.mentions(&c, MentionKind::Contract),
                        _ => self.visit(&c),
                    }
                }
            }
            ATTR => self.attr(n),
            // `Item = T` and `Item: Bound`: the first child names an associated
            // item of the trait, which is not a name in scope.
            ASSOC_TYPE_ARG | ASSOC_BOUND_ARG => {
                for c in n.children().skip(1) {
                    self.visit(&c);
                }
            }
            BLOCK_EXPR => self.block(n),
            k if is_item_kind(k) => self.item(n),
            FIELD_EXPR => {
                for c in n.children() {
                    if c.kind() == NAME_REF {
                        self.push_field_ref(&c, RefKind::Field, NONE);
                    } else {
                        self.visit(&c);
                    }
                }
            }
            METHOD_CALL_EXPR => {
                for c in n.children() {
                    if c.kind() == NAME_REF {
                        self.push_field_ref(&c, RefKind::Method, NONE);
                    } else {
                        self.visit(&c);
                    }
                }
            }
            RECORD_EXPR => {
                let mut rec = NONE;
                for c in n.children() {
                    match c.kind() {
                        PATH => {
                            let before = self.out.paths.len() as u32;
                            self.visit(&c);
                            if self.out.paths.len() as u32 > before {
                                rec = before;
                            }
                        }
                        RECORD_EXPR_FIELD_LIST => {
                            for f in c.children() {
                                self.record_expr_field(&f, rec);
                            }
                        }
                        _ => self.visit(&c),
                    }
                }
            }
            CLOSURE_EXPR => {
                let mark = self.locals.len();
                let saved = std::mem::take(&mut self.labels);
                let mut binds = Vec::new();
                for c in n.children() {
                    if c.kind() == PARAM_LIST {
                        for p in c.children() {
                            if p.kind() == PARAM {
                                for q in p.children() {
                                    self.pat_or_visit(&q, &mut binds, DefKind::Param);
                                }
                            } else {
                                self.visit(&p);
                            }
                        }
                        self.declare(std::mem::take(&mut binds));
                    } else {
                        self.visit(&c);
                    }
                }
                self.labels = saved;
                self.locals.truncate(mark);
            }
            MATCH_ARM => {
                let mark = self.locals.len();
                let mut binds = Vec::new();
                let mut body_started = false;
                for c in n.children() {
                    if !body_started && is_pat(c.kind()) {
                        self.pat(&c, &mut binds, DefKind::Local);
                        continue;
                    }
                    if !body_started {
                        self.declare(std::mem::take(&mut binds));
                        body_started = true;
                    }
                    self.visit(&c);
                }
                self.locals.truncate(mark);
            }
            FOR_EXPR => {
                let mut pat = None;
                let mut rest = Vec::new();
                for c in n.children() {
                    if pat.is_none() && is_pat(c.kind()) {
                        pat = Some(c);
                    } else {
                        rest.push(c);
                    }
                }
                let mark = self.locals.len();
                let lmark = self.labels.len();
                let label = self.label_decl(n);
                // The iterator is read before the pattern binds.
                let mut binds = Vec::new();
                for c in &rest {
                    if c.kind() == BLOCK_EXPR {
                        if let Some(p) = &pat {
                            self.pat(p, &mut binds, DefKind::Local);
                            self.declare(std::mem::take(&mut binds));
                        }
                        if let Some(l) = label {
                            self.labels.push(l);
                        }
                        self.visit(c);
                    } else if c.kind() != LABEL {
                        self.visit(c);
                    }
                }
                self.locals.truncate(mark);
                self.labels.truncate(lmark);
            }
            LOOP_EXPR | WHILE_EXPR => {
                let mark = self.locals.len();
                let lmark = self.labels.len();
                if let Some(l) = self.label_decl(n) {
                    self.labels.push(l);
                }
                for c in n.children() {
                    if c.kind() != LABEL {
                        self.visit(&c);
                    }
                }
                self.locals.truncate(mark);
                self.labels.truncate(lmark);
            }
            IF_EXPR => {
                // Bindings of `if let` are in scope in the then-block only.
                let mark = self.locals.len();
                let mut after_else = false;
                for c in n.children_with_tokens() {
                    if c.kind() == ELSE_KW {
                        self.locals.truncate(mark);
                        after_else = true;
                    }
                    if let rowan::NodeOrToken::Node(c) = c {
                        let _ = after_else;
                        self.visit(&c);
                    }
                }
                self.locals.truncate(mark);
            }
            LET_EXPR => {
                let mut pat = None;
                for c in n.children() {
                    if pat.is_none() && is_pat(c.kind()) {
                        pat = Some(c);
                    } else {
                        self.visit(&c);
                    }
                }
                if let Some(p) = pat {
                    let mut binds = Vec::new();
                    self.pat(&p, &mut binds, DefKind::Local);
                    self.declare(binds);
                }
            }
            BREAK_EXPR | CONTINUE_EXPR => {
                for e in n.children_with_tokens() {
                    match e {
                        rowan::NodeOrToken::Token(t) if t.kind() == LIFETIME => {
                            let sp = span(t.text_range());
                            let name = t.text().to_owned();
                            let local = self.lookup_label(&name).unwrap_or(NONE);
                            if local != NONE {
                                self.out.refs.push(Ref {
                                    span: sp,
                                    kind: RefKind::Label,
                                    path: NONE,
                                    seg: 0,
                                    local,
                                    aux: NONE,
                                    scope: self.scope,
                                    flags: 0,
                                });
                            }
                        }
                        rowan::NodeOrToken::Node(c) => self.visit(&c),
                        _ => {}
                    }
                }
            }
            k if is_pat(k) => {
                // A pattern reached outside the places that bind it.
                let mut binds = Vec::new();
                self.pat(n, &mut binds, DefKind::Local);
            }
            NAME | LIFETIME_PARAM => {}
            _ => {
                for c in n.children() {
                    self.visit(&c);
                }
            }
        }
        self.leave();
    }

    fn record_expr_field(&mut self, f: &SyntaxNode, rec: u32) {
        if f.kind() != RECORD_EXPR_FIELD {
            self.visit(f);
            return;
        }
        let mut shorthand_name: Option<SyntaxNode> = None;
        let mut has_value = false;
        for c in f.children() {
            if c.kind() == NAME_REF && shorthand_name.is_none() && !has_value {
                self.push_field_ref(&c, RefKind::RecordField, rec);
                shorthand_name = Some(c);
            } else {
                has_value = true;
                self.visit(&c);
            }
        }
        if let (Some(nr), false) = (shorthand_name, has_value) {
            // `S { a }` also uses the local `a`.
            let name = nr.text().to_string();
            if let Some(local) = self.lookup_local(&name, ns::VALUES) {
                self.out.refs.push(Ref {
                    span: node_span(&nr),
                    kind: RefKind::Path,
                    path: NONE,
                    seg: 0,
                    local,
                    aux: NONE,
                    scope: self.scope,
                    flags: 0,
                });
            } else {
                let idx = self.out.refs.len() as u32;
                self.out.refs.push(Ref {
                    span: node_span(&nr),
                    kind: RefKind::Path,
                    path: self.out.paths.len() as u32,
                    seg: 0,
                    local: NONE,
                    aux: NONE,
                    scope: self.scope,
                    flags: 0,
                });
                self.out.paths.push(PathRec {
                    segs: vec![idx],
                    global: false,
                    qualified: false,
                    scope: self.scope,
                    ctx_def: self.ctx_def,
                    ctx: PathCtx::Expr,
                    ns: ns::VALUES,
                });
            }
        }
    }

    /// A `PATH` node, in the context its parent gives.
    fn path(&mut self, p: &SyntaxNode) {
        let parent_kind = p.parent().map(|x| x.kind());
        let (ctx, nsm) = match parent_kind {
            Some(PATH_EXPR) => (PathCtx::Expr, ns::VALUES),
            Some(PATH_PAT | TUPLE_STRUCT_PAT) => (PathCtx::Pat, ns::VALUES),
            Some(RECORD_PAT) => (PathCtx::RecordPat, ns::TYPES),
            Some(RECORD_EXPR) => (PathCtx::RecordLit, ns::TYPES | ns::VALUES),
            Some(MACRO_CALL) => (PathCtx::Macro, ns::MACROS),
            Some(PATH_TYPE | TYPE_BOUND) => (PathCtx::Type, ns::TYPES),
            Some(ATTR) => return,
            _ => (PathCtx::Other, ns::TYPES),
        };
        let call = parent_kind == Some(PATH_EXPR)
            && p.parent().and_then(|pe| pe.parent()).is_some_and(|ce| {
                ce.kind() == CALL_EXPR && ce.first_child().as_ref() == p.parent().as_ref()
            });
        let (segs_nodes, global) = flatten_path(p);
        let qualified = segs_nodes
            .first()
            .is_some_and(|s| s.as_ref().is_some_and(|s| child_of(s, NAME_REF).is_none()));
        // Types and generic arguments inside segments are read after the refs exist.
        let mut seg_refs: Vec<u32> = Vec::new();
        let mut nested: Vec<SyntaxNode> = Vec::new();
        let path_idx = self.out.paths.len() as u32;
        for (i, seg) in segs_nodes.iter().enumerate() {
            let Some(seg) = seg else { continue };
            for c in seg.children() {
                if c.kind() != NAME_REF {
                    nested.push(c);
                }
            }
            let Some(nr) = child_of(seg, NAME_REF) else {
                continue;
            };
            let name = nr.text().to_string();
            let last = i + 1 == segs_nodes.len();
            let mut local = NONE;
            if !global && !qualified && seg_refs.is_empty() {
                let single = segs_nodes.len() == 1;
                let mask = if single {
                    nsm & (ns::VALUES | ns::TYPES)
                } else {
                    ns::TYPES
                };
                let special = matches!(name.as_str(), "crate" | "super" | "Self")
                    || (name == "self" && !single);
                if !special {
                    if let Some(d) = self.lookup_local(&name, mask) {
                        local = d;
                    }
                }
            }
            let idx = self.out.refs.len() as u32;
            self.out.refs.push(Ref {
                span: node_span(&nr),
                kind: RefKind::Path,
                path: if local != NONE && segs_nodes.len() == 1 {
                    NONE
                } else {
                    path_idx
                },
                seg: seg_refs.len() as u16,
                local,
                aux: NONE,
                scope: self.scope,
                flags: if call && last { ref_flags::CALL } else { 0 },
            });
            seg_refs.push(idx);
        }
        let single_local = segs_nodes.len() == 1
            && seg_refs.len() == 1
            && self.out.refs[seg_refs[0] as usize].local != NONE;
        if !seg_refs.is_empty() && !single_local {
            self.out.paths.push(PathRec {
                segs: seg_refs,
                global,
                qualified,
                scope: self.scope,
                ctx_def: self.ctx_def,
                ctx,
                ns: nsm,
            });
        }
        for c in nested {
            self.visit(&c);
        }
    }
}

fn is_pat(k: SyntaxKind) -> bool {
    matches!(
        k,
        IDENT_PAT
            | WILDCARD_PAT
            | REST_PAT
            | TUPLE_PAT
            | PAREN_PAT
            | SLICE_PAT
            | REF_PAT
            | OR_PAT
            | LITERAL_PAT
            | RANGE_PAT
            | PATH_PAT
            | TUPLE_STRUCT_PAT
            | RECORD_PAT
    )
}

fn is_type(k: SyntaxKind) -> bool {
    matches!(
        k,
        PATH_TYPE
            | REF_TYPE
            | PTR_TYPE
            | TUPLE_TYPE
            | PAREN_TYPE
            | ARRAY_TYPE
            | SLICE_TYPE
            | DYN_TYPE
            | IMPL_TYPE
            | FN_PTR_TYPE
            | NEVER_TYPE
            | INFER_TYPE
    )
}

/// The `PATH` of a path type, looking through `&` and parentheses.
fn main_path(ty: &SyntaxNode) -> Option<SyntaxNode> {
    match ty.kind() {
        PATH_TYPE => child_of(ty, PATH),
        REF_TYPE | PAREN_TYPE | PTR_TYPE => ty
            .children()
            .find(|c| is_type(c.kind()))
            .and_then(|c| main_path(&c)),
        _ => None,
    }
}

/// The segments of a path, outermost first, and whether it starts with `::`.
/// A segment is `None` for a lone `::`.
fn flatten_path(p: &SyntaxNode) -> (Vec<Option<SyntaxNode>>, bool) {
    let mut chain = vec![p.clone()];
    let mut cur = p.clone();
    while let Some(q) = child_of(&cur, PATH) {
        chain.push(q.clone());
        cur = q;
    }
    chain.reverse();
    let global = chain.first().is_some_and(|c| {
        c.children_with_tokens().any(|e| e.kind() == COLON_COLON)
            && child_of(c, PATH).is_none()
            && c.children_with_tokens()
                .next()
                .is_some_and(|e| e.kind() == COLON_COLON)
    });
    let segs = chain.iter().map(|c| child_of(c, PATH_SEGMENT)).collect();
    (segs, global)
}

impl Builder<'_> {
    /// Records the signature span and the contract clauses of the item that
    /// created definition `first` (if that definition is the item itself).
    fn fix_signature(&mut self, n: &SyntaxNode, first: usize, range: Span) {
        let Some(d) = self.out.defs.get(first) else {
            return;
        };
        if d.range != range || d.kind.is_local() {
            return;
        }
        let mut start = None;
        let mut end = None;
        for el in n.children_with_tokens() {
            let k = el.kind();
            if start.is_none() && !k.is_trivia() && k != ATTR {
                start = Some(span(el.text_range()).start);
            }
            if end.is_none()
                && matches!(
                    k,
                    BLOCK_EXPR
                        | CONTRACT_CLAUSE
                        | RECORD_FIELD_LIST
                        | VARIANT_LIST
                        | ASSOC_ITEM_LIST
                        | ITEM_LIST
                        | TOKEN_TREE
                        | SEMI
                )
            {
                end = Some(span(el.text_range()).start);
            }
        }
        let start = start.unwrap_or(range.start);
        let end = end.unwrap_or(range.end).max(start);
        let mut sig_end = end;
        // Trim trailing whitespace from the header.
        while sig_end > start
            && self
                .text
                .as_bytes()
                .get(sig_end as usize - 1)
                .is_some_and(|b| b.is_ascii_whitespace())
        {
            sig_end -= 1;
        }
        self.out.defs[first].sig = Span::new(start, sig_end);
        if n.kind() == FN {
            for c in n.children().filter(|c| c.kind() == CONTRACT_CLAUSE) {
                self.out.contracts.push((first as u32, node_span(&c)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idx(src: &str) -> FileIndex {
        index_file(Arc::from(src), Ext::Rt, DEFAULT_MAX_DEPTH)
    }

    fn names(f: &FileIndex, kind: DefKind) -> Vec<String> {
        f.defs
            .iter()
            .filter(|d| d.kind == kind)
            .map(|d| f.slice(d.name).to_owned())
            .collect()
    }

    #[test]
    fn items_and_members() {
        let f = idx("pub struct S { a: u8 }\nenum E { A, B(u8) }\ntrait T { fn m(&self); }\nimpl T for S { fn m(&self) {} }\nmod inner { pub fn g() {} }\nmod out;\n");
        assert_eq!(names(&f, DefKind::Struct), ["S"]);
        assert_eq!(names(&f, DefKind::Variant), ["A", "B"]);
        assert_eq!(names(&f, DefKind::Field), ["a"]);
        assert_eq!(names(&f, DefKind::Fn), ["m", "m", "g"]);
        assert_eq!(names(&f, DefKind::Module).len(), 3);
        assert_eq!(f.mod_decls.len(), 1);
        assert_eq!(f.impls.len(), 1);
        assert_ne!(f.impls[0].self_path, NONE);
        assert_ne!(f.impls[0].trait_path, NONE);
        let s = f
            .defs
            .iter()
            .position(|d| d.kind == DefKind::Struct)
            .unwrap();
        assert!(f.defs[s].vis == Vis::Public);
        assert_eq!(f.children(s as u32).count(), 1);
    }

    #[test]
    fn locals_resolve_at_index_time() {
        let f = idx("fn f(x: u8) -> u8 { let y = x; let x = y; x }");
        let local_refs: Vec<&Ref> = f.refs.iter().filter(|r| r.local != NONE).collect();
        // `x` (param), `y`, then the second `x` binds to the shadowing let.
        assert_eq!(local_refs.len(), 3);
        let last = local_refs.last().unwrap();
        assert_eq!(f.defs[last.local as usize].kind, DefKind::Local);
        assert_eq!(f.slice(f.defs[last.local as usize].name), "x");
        assert!(f.defs[local_refs[0].local as usize].kind == DefKind::Param);
    }

    #[test]
    fn imports_are_flattened() {
        let f = idx("use a::b::{self, c as d, e::*};\npub use ::x::y;\n");
        assert_eq!(f.imports.len(), 4);
        assert_eq!(f.imports[0].kind, ImportKind::SelfImport);
        assert_eq!(f.imports[1].kind, ImportKind::Single);
        assert!(f.imports[1].alias.is_some());
        assert_eq!(f.imports[2].kind, ImportKind::Glob);
        assert!(f.paths[f.imports[3].path as usize].global);
        assert_eq!(f.imports[3].vis, Vis::Public);
    }

    #[test]
    fn macros_derives_and_mentions() {
        let f = idx("#[derive(Debug)]\nstruct S;\nfoo!(a b);\nfn f() requires { x > y } {}\n");
        assert!(f.scopes[0].incomplete_macro);
        assert!(f.scopes[0].incomplete_derive);
        let words: Vec<&str> = f.mentions.iter().map(|m| f.slice(m.span)).collect();
        assert!(
            words.contains(&"a") && words.contains(&"x") && words.contains(&"Debug"),
            "{words:?}"
        );
        assert!(f.mentions.iter().any(|m| m.kind == MentionKind::Contract));
    }

    #[test]
    fn blocks_with_items_make_scopes_and_labels_resolve() {
        let f = idx("fn f() { fn inner() {} 'l: loop { break 'l; } }");
        assert_eq!(f.scopes.len(), 2);
        assert_eq!(f.scopes[1].kind, ScopeKind::Block);
        assert!(f
            .refs
            .iter()
            .any(|r| r.kind == RefKind::Label && r.local != NONE));
    }

    #[test]
    fn skeleton_ignores_bodies_and_positions() {
        let a = idx("fn f() { 1 }\nstruct S;");
        let b = idx("\n\nfn f() { let q = 2; q }\nstruct S;");
        let c = idx("fn f() { 1 }\nstruct T;");
        assert_eq!(a.skeleton, b.skeleton);
        assert_ne!(a.skeleton, c.skeleton);
    }

    #[test]
    fn deep_nesting_is_capped_not_crashed() {
        let src = format!("fn f() {{ {}1{} }}", "(".repeat(3000), ")".repeat(3000));
        let h = std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn(move || idx(&src).depth_capped)
            .unwrap();
        let _ = h.join();
    }
}
