//! Name resolution over the tables: one engine that walks a path through
//! scopes, modules, enums, traits and associated items, and says how sure it is.

use std::collections::HashSet;
use std::sync::Arc;

use crate::model::*;
use crate::tables::{ModTarget, Tables};

/// Why a name was left unresolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Cause {
    /// A scope on the way has an item-position macro call or a derive, which could define it.
    MacroScope,
    /// The name is inside a macro's token tree (only mentions are recorded there).
    InsideTokenTree,
    /// The crate is not in the workspace, or is not a known dependency.
    ExternalCrate,
    /// A syntax error is next to the name.
    SyntaxError,
    /// The path goes through a file that is not analysed.
    NotAnalysed,
    /// A built-in name such as a primitive type.
    Builtin,
    /// A `use` path in a file that belongs to no BUILD crate: its sibling modules are not known.
    OutsideCrate,
    NotFound,
}

/// What a candidate set is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CandKind {
    /// A method: `x.f()`.
    Method,
    /// A field: `x.f`.
    Field,
    /// An associated item reached through a type, trait or type parameter.
    Assoc,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confidence {
    Exact,
    Candidate,
    Unresolved,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Res {
    Exact(DefId),
    ExactMany(Arc<[DefId]>),
    /// Needs type information. `narrowed` lists the candidates when cheap facts
    /// cut the set; `None` means every item of that name in the visible crates.
    Candidate {
        kind: CandKind,
        narrowed: Option<Arc<[DefId]>>,
    },
    Unresolved(Cause),
    /// Nothing to report (a pattern name that turned out to be a binding).
    Skipped,
}

impl Res {
    pub fn confidence(&self) -> Option<Confidence> {
        match self {
            Res::Exact(_) | Res::ExactMany(_) => Some(Confidence::Exact),
            Res::Candidate { .. } => Some(Confidence::Candidate),
            Res::Unresolved(_) => Some(Confidence::Unresolved),
            Res::Skipped => None,
        }
    }

    pub fn exact_defs(&self) -> &[DefId] {
        match self {
            Res::Exact(d) => std::slice::from_ref(d),
            Res::ExactMany(v) => v,
            _ => &[],
        }
    }

    fn from_defs(mut defs: Vec<DefId>) -> Res {
        defs.sort();
        defs.dedup();
        if defs.len() == 1 {
            Res::Exact(defs[0])
        } else {
            Res::ExactMany(defs.into())
        }
    }
}

pub const PRIMITIVES: &[&str] = &[
    "bool", "char", "str", "u8", "u16", "u32", "u64", "u128", "usize", "i8", "i16", "i32", "i64",
    "i128", "isize", "f32", "f64",
];

/// A scope: file and scope index.
pub type ScopeKey = (u32, u32);

enum St {
    Start,
    Defs(Vec<DefId>),
    Cand,
    Fail(Cause),
}

pub struct Ctx<'a> {
    pub files: &'a [Option<Arc<FileIndex>>],
    pub tables: &'a Tables,
}

impl<'a> Ctx<'a> {
    pub fn fi(&self, f: FileId) -> Option<&'a FileIndex> {
        self.files.get(f.0 as usize).and_then(|x| x.as_deref())
    }

    pub fn def(&self, d: DefId) -> Option<&'a Def> {
        self.fi(d.file).and_then(|f| f.defs.get(d.idx as usize))
    }

    fn scope(&self, k: ScopeKey) -> Option<&'a Scope> {
        self.fi(FileId(k.0))
            .and_then(|f| f.scopes.get(k.1 as usize))
    }

    /// The enclosing scope, crossing from a file's root to the `mod name;` that declares it.
    pub fn scope_parent(&self, k: ScopeKey) -> Option<ScopeKey> {
        let s = self.scope(k)?;
        if s.parent != NONE {
            Some((k.0, s.parent))
        } else {
            self.tables.file_parent.get(&FileId(k.0)).copied()
        }
    }

    /// The nearest module scope: the scope itself unless it is a block's.
    pub fn module_scope(&self, mut k: ScopeKey) -> ScopeKey {
        while let Some(s) = self.scope(k) {
            if s.kind == ScopeKind::Module {
                break;
            }
            match self.scope_parent(k) {
                Some(p) => k = p,
                None => break,
            }
        }
        k
    }

    fn is_within(&self, viewer: ScopeKey, region: ScopeKey) -> bool {
        let mut cur = Some(viewer);
        let mut guard = 0;
        while let Some(k) = cur {
            if k == region {
                return true;
            }
            guard += 1;
            if guard > 256 {
                return false;
            }
            cur = self.scope_parent(k);
        }
        false
    }

    fn visible(&self, vis: Vis, owner: ScopeKey, viewer: ScopeKey) -> bool {
        match vis {
            Vis::Public | Vis::Restricted => true,
            Vis::Private => self.is_within(viewer, self.module_scope(owner)),
        }
    }

    /// The scope of a module definition's contents.
    pub fn module_contents(&self, d: DefId) -> Result<ScopeKey, Cause> {
        let def = self.def(d).ok_or(Cause::NotFound)?;
        if def.has(flags::FILE_ROOT) {
            return Ok((d.file.0, 0));
        }
        if def.body_scope != NONE {
            return Ok((d.file.0, def.body_scope));
        }
        match self.tables.mod_target.get(&d) {
            Some(ModTarget::File(f)) => Ok((f.0, 0)),
            Some(ModTarget::Skipped) => Err(Cause::NotAnalysed),
            Some(ModTarget::Missing) if self.is_standalone(d.file) => Err(Cause::OutsideCrate),
            _ => Err(Cause::NotFound),
        }
    }

    fn is_standalone(&self, file: FileId) -> bool {
        self.tables
            .file_crate
            .get(file.0 as usize)
            .and_then(|&c| self.tables.crates.get(c as usize))
            .is_some_and(|c| c.standalone)
    }

    /// Why `super` or `crate` has no target: a file outside every BUILD crate has no module tree.
    fn no_parent_cause(&self, file: FileId) -> Cause {
        if self.is_standalone(file) {
            Cause::OutsideCrate
        } else {
            Cause::NotFound
        }
    }

    /// The module that contains a module (or any definition declared in a scope).
    fn parent_module(&self, d: DefId) -> Option<DefId> {
        let def = self.def(d)?;
        let key = if def.has(flags::FILE_ROOT) {
            *self.tables.file_parent.get(&d.file)?
        } else {
            (d.file.0, def.scope)
        };
        let m = self.module_scope(key);
        let owner = self.scope(m)?.owner;
        Some(DefId {
            file: FileId(m.0),
            idx: owner,
        })
    }

    pub fn crate_root(&self, file: FileId) -> Option<DefId> {
        let c = *self.tables.file_crate.get(file.0 as usize)?;
        if c == NONE {
            return None;
        }
        let root = self.tables.crates.get(c as usize)?.root_file?;
        Some(DefId { file: root, idx: 0 })
    }

    // ---- scope lookup ----

    /// The definitions a scope's own names and globs give for `name`.
    pub fn lookup_in_scope(
        &self,
        key: ScopeKey,
        name: &str,
        mask: u8,
        viewer: ScopeKey,
    ) -> Vec<DefId> {
        let mut visited = Vec::new();
        let mut out = Vec::new();
        self.lookup_rec(key, name, mask, viewer, &mut visited, &mut out, 0);
        out.sort();
        out.dedup();
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn lookup_rec(
        &self,
        key: ScopeKey,
        name: &str,
        mask: u8,
        viewer: ScopeKey,
        visited: &mut Vec<ScopeKey>,
        out: &mut Vec<DefId>,
        depth: u32,
    ) {
        if depth > 16 || visited.contains(&key) {
            return;
        }
        visited.push(key);
        if let Some(bs) = self.tables.names.get(&key).and_then(|m| m.get(name)) {
            let before = out.len();
            for b in bs {
                if b.ns & mask != 0 && self.visible(b.vis, key, viewer) {
                    out.push(b.def);
                }
            }
            if out.len() > before {
                return;
            }
        }
        if let Some(gs) = self.tables.globs.get(&key) {
            for g in gs {
                if !self.visible(g.vis, key, viewer) {
                    continue;
                }
                match g.source {
                    crate::tables::GlobSource::Scope(src) => {
                        let before = out.len();
                        self.lookup_rec(src, name, mask, key, visited, out, depth + 1);
                        if out.len() > before {
                            return;
                        }
                    }
                    crate::tables::GlobSource::Enum(e) => {
                        if let Some(fi) = self.fi(e.file) {
                            for c in fi.children(e.idx) {
                                if fi.defs[c as usize].kind == DefKind::Variant
                                    && fi.def_name(c) == name
                                {
                                    out.push(DefId {
                                        file: e.file,
                                        idx: c,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Lexical lookup of a first path segment, ending in the extern and std preludes.
    pub fn lookup_lexical(&self, file: FileId, scope: u32, name: &str, mask: u8) -> Vec<DefId> {
        let viewer = (file.0, scope);
        let mut s = scope;
        loop {
            let found = self.lookup_in_scope((file.0, s), name, mask, viewer);
            if !found.is_empty() {
                return found;
            }
            let Some(sc) = self.scope((file.0, s)) else {
                break;
            };
            if sc.kind == ScopeKind::Block && sc.parent != NONE {
                s = sc.parent;
            } else {
                break;
            }
        }
        let Some(&c) = self.tables.file_crate.get(file.0 as usize) else {
            return Vec::new();
        };
        let Some(ci) = self.tables.crates.get(c as usize) else {
            return Vec::new();
        };
        if mask & ns::TYPES != 0 {
            if let Some(&root) = ci.dep_roots.get(name) {
                return vec![root];
            }
        }
        for &p in &ci.preludes {
            let found = self.lookup_in_scope(p, name, mask, p);
            // Importing the macro `vec` also brings the module `vec`; modules do not come from preludes.
            let found: Vec<DefId> = found
                .into_iter()
                .filter(|d| self.def(*d).is_some_and(|x| x.kind != DefKind::Module))
                .collect();
            if !found.is_empty() {
                return found;
            }
        }
        Vec::new()
    }

    // ---- causes ----

    fn near_error(&self, fi: &FileIndex, sp: Span) -> bool {
        fi.errors.iter().any(|(e, _)| {
            e.start <= sp.end.saturating_add(40) && sp.start <= e.end.saturating_add(40)
        })
    }

    /// Whether any scope from `scope` outwards through its blocks and module has a macro or derive.
    fn incomplete_from(&self, file: FileId, scope: u32) -> bool {
        let mut k = Some((file.0, scope));
        let mut hops = 0;
        while let Some(key) = k {
            let Some(s) = self.scope(key) else {
                return false;
            };
            if s.incomplete() {
                return true;
            }
            if s.kind == ScopeKind::Module {
                return false;
            }
            hops += 1;
            if hops > 64 {
                return false;
            }
            k = self.scope_parent(key);
        }
        false
    }

    fn miss_cause(&self, file: FileId, r: &Ref, extra_scope: Option<ScopeKey>) -> Cause {
        let Some(fi) = self.fi(file) else {
            return Cause::NotFound;
        };
        if self.near_error(fi, r.span) {
            return Cause::SyntaxError;
        }
        let name = fi.slice(r.span);
        if let Some(&c) = self.tables.file_crate.get(file.0 as usize) {
            if let Some(ci) = self.tables.crates.get(c as usize) {
                if ci.unknown_deps.iter().any(|n| n == name) {
                    return Cause::ExternalCrate;
                }
            }
        }
        if r.kind == RefKind::Path
            && fi
                .paths
                .get(r.path as usize)
                .is_some_and(|p| p.ctx == PathCtx::Use)
        {
            let standalone = self
                .tables
                .file_crate
                .get(file.0 as usize)
                .and_then(|&c| self.tables.crates.get(c as usize))
                .is_some_and(|c| c.standalone);
            if standalone {
                return Cause::OutsideCrate;
            }
        }
        if let Some(k) = extra_scope {
            if self.scope(k).is_some_and(|s| s.incomplete()) {
                return Cause::MacroScope;
            }
        }
        if self.incomplete_from(file, r.scope) {
            return Cause::MacroScope;
        }
        if r.kind == RefKind::Path {
            if let Some(c) = self.missed_import_cause(file, r.scope, name) {
                return c;
            }
        }
        Cause::NotFound
    }

    /// Why an import that could have bound `name` (or a glob) in this scope or an
    /// enclosing block never resolved, if that is a reason other than a plain miss.
    fn missed_import_cause(&self, file: FileId, scope: u32, name: &str) -> Option<Cause> {
        let missed = self.tables.unresolved_causes.get(&file)?;
        let mut k = Some((file.0, scope));
        let mut hops = 0;
        while let Some(key) = k {
            let s = self.scope(key)?;
            if let Some(m) = missed.iter().find(|m| {
                m.scope == key.1
                    && m.cause != Cause::NotFound
                    && m.name.as_deref().is_none_or(|n| n == name)
            }) {
                return Some(m.cause);
            }
            if s.kind == ScopeKind::Module {
                return None;
            }
            hops += 1;
            if hops > 64 {
                return None;
            }
            k = self.scope_parent(key);
        }
        None
    }

    // ---- members ----

    fn members_named(&self, d: DefId, name: &str, kinds: &[DefKind]) -> Vec<DefId> {
        let Some(fi) = self.fi(d.file) else {
            return Vec::new();
        };
        fi.children(d.idx)
            .filter(|&c| fi.def_name(c) == name && kinds.contains(&fi.defs[c as usize].kind))
            .map(|c| DefId {
                file: d.file,
                idx: c,
            })
            .collect()
    }

    /// The associated items named `name` of a type, by what is cheap to know.
    fn assoc(&self, ty: DefId, name: &str) -> Res {
        const ITEMS: &[DefKind] = &[
            DefKind::Fn,
            DefKind::Const,
            DefKind::TypeAlias,
            DefKind::Static,
        ];
        let mut inherent = Vec::new();
        let mut via_traits = Vec::new();
        if let Some(impls) = self.tables.type_impls.get(&ty) {
            for im in impls {
                let found = self.members_named(im.impl_def, name, ITEMS);
                if im.traits.is_empty() {
                    inherent.extend(found);
                } else {
                    via_traits.extend(found);
                    for t in &im.traits {
                        via_traits.extend(self.members_named(*t, name, ITEMS));
                    }
                }
            }
        }
        if inherent.len() == 1 {
            return Res::Exact(inherent[0]);
        }
        if !inherent.is_empty() {
            inherent.sort();
            return Res::Candidate {
                kind: CandKind::Assoc,
                narrowed: Some(inherent.into()),
            };
        }
        if !via_traits.is_empty() {
            via_traits.sort();
            via_traits.dedup();
            return Res::Candidate {
                kind: CandKind::Assoc,
                narrowed: Some(via_traits.into()),
            };
        }
        Res::Candidate {
            kind: CandKind::Assoc,
            narrowed: None,
        }
    }

    // ---- paths ----

    /// Resolves each segment of a path.
    pub fn resolve_path(&self, file: FileId, path_idx: u32) -> Vec<Res> {
        let Some(fi) = self.fi(file) else {
            return Vec::new();
        };
        let Some(p) = fi.paths.get(path_idx as usize) else {
            return Vec::new();
        };
        let n = p.segs.len();
        let mut out: Vec<Res> = Vec::with_capacity(n);
        let mut st = St::Start;
        for (i, &ri) in p.segs.iter().enumerate() {
            let r = &fi.refs[ri as usize];
            let name = fi.slice(r.span);
            let last = i + 1 == n;
            let mask = if last { p.ns } else { ns::TYPES };
            if r.local != NONE {
                let d = DefId { file, idx: r.local };
                out.push(Res::Exact(d));
                st = St::Defs(vec![d]);
                continue;
            }
            if i > 0 && name == "self" {
                if let Some(prev) = out.last().cloned() {
                    out.push(prev);
                    continue;
                }
            }
            if p.qualified {
                match &st {
                    St::Fail(c) => out.push(Res::Unresolved(*c)),
                    _ => {
                        out.push(Res::Candidate {
                            kind: CandKind::Assoc,
                            narrowed: None,
                        });
                        st = St::Cand;
                    }
                }
                continue;
            }
            match std::mem::replace(&mut st, St::Start) {
                St::Start if i == 0 => {
                    let (res, next) = self.first(file, fi, p, r, name, mask, n);
                    out.push(res);
                    st = next;
                }
                St::Start => {
                    out.push(Res::Unresolved(Cause::NotFound));
                    st = St::Fail(Cause::NotFound);
                }
                St::Defs(cur) => {
                    let viewer = (file.0, p.scope);
                    let (res, next) = self.step(file, r, &cur, name, mask, viewer);
                    out.push(res);
                    st = next;
                }
                St::Cand => {
                    out.push(Res::Candidate {
                        kind: CandKind::Assoc,
                        narrowed: None,
                    });
                    st = St::Cand;
                }
                St::Fail(c) => {
                    out.push(Res::Unresolved(c));
                    st = St::Fail(c);
                }
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn first(
        &self,
        file: FileId,
        fi: &FileIndex,
        p: &PathRec,
        r: &Ref,
        name: &str,
        mask: u8,
        n: usize,
    ) -> (Res, St) {
        let defs_res = |defs: Vec<DefId>| {
            let res = Res::from_defs(defs.clone());
            (res, St::Defs(defs))
        };
        if p.global {
            return match self
                .tables
                .file_crate
                .get(file.0 as usize)
                .and_then(|&c| self.tables.crates.get(c as usize))
            {
                Some(ci) => match ci.dep_roots.get(name) {
                    Some(&root) => defs_res(vec![root]),
                    None => {
                        let c = self.miss_cause(file, r, None);
                        let c = if c == Cause::NotFound {
                            Cause::ExternalCrate
                        } else {
                            c
                        };
                        (Res::Unresolved(c), St::Fail(c))
                    }
                },
                None => (Res::Unresolved(Cause::NotFound), St::Fail(Cause::NotFound)),
            };
        }
        match name {
            "crate" => {
                return match self.crate_root(file) {
                    Some(root) => defs_res(vec![root]),
                    None => {
                        let c = self.no_parent_cause(file);
                        (Res::Unresolved(c), St::Fail(c))
                    }
                };
            }
            "self" => {
                let m = self.module_scope((file.0, p.scope));
                let owner = self.scope(m).map(|s| s.owner).unwrap_or(0);
                return defs_res(vec![DefId {
                    file: FileId(m.0),
                    idx: owner,
                }]);
            }
            "super" => {
                let m = self.module_scope((file.0, p.scope));
                let owner = self.scope(m).map(|s| s.owner).unwrap_or(0);
                return match self.parent_module(DefId {
                    file: FileId(m.0),
                    idx: owner,
                }) {
                    Some(d) => defs_res(vec![d]),
                    None => {
                        let c = self.no_parent_cause(file);
                        (Res::Unresolved(c), St::Fail(c))
                    }
                };
            }
            "Self" => {
                if p.ctx_def == NONE {
                    return (Res::Unresolved(Cause::NotFound), St::Fail(Cause::NotFound));
                }
                let ctx = DefId {
                    file,
                    idx: p.ctx_def,
                };
                return match fi.defs.get(p.ctx_def as usize).map(|d| d.kind) {
                    Some(DefKind::Impl) => match self.tables.impl_self.get(&ctx) {
                        Some(targets) if !targets.is_empty() => defs_res(targets.clone()),
                        _ => (
                            Res::Candidate {
                                kind: CandKind::Assoc,
                                narrowed: None,
                            },
                            St::Cand,
                        ),
                    },
                    Some(_) => defs_res(vec![ctx]),
                    None => (Res::Unresolved(Cause::NotFound), St::Fail(Cause::NotFound)),
                };
            }
            _ => {}
        }
        let mask = if n == 1 { mask } else { ns::TYPES };
        let found = self.lookup_lexical(file, p.scope, name, mask);
        if !found.is_empty() {
            return defs_res(found);
        }
        if mask & ns::TYPES != 0 && PRIMITIVES.contains(&name) {
            return (Res::Unresolved(Cause::Builtin), St::Cand);
        }
        let c = self.miss_cause(file, r, None);
        (Res::Unresolved(c), St::Fail(c))
    }

    /// One more segment after `cur`.
    fn step(
        &self,
        file: FileId,
        r: &Ref,
        cur: &[DefId],
        name: &str,
        mask: u8,
        viewer: ScopeKey,
    ) -> (Res, St) {
        let mut found: Vec<DefId> = Vec::new();
        let mut assoc: Option<Res> = None;
        let mut cause: Option<Cause> = None;
        let mut miss_scope: Option<ScopeKey> = None;
        for &d in cur {
            let Some(def) = self.def(d) else { continue };
            match def.kind {
                DefKind::Module => {
                    if name == "super" {
                        if let Some(p) = self.parent_module(d) {
                            found.push(p);
                        }
                        continue;
                    }
                    match self.module_contents(d) {
                        Ok(k) => {
                            let got = self.lookup_in_scope(k, name, mask, viewer);
                            if got.is_empty() {
                                miss_scope = Some(k);
                            }
                            found.extend(got);
                        }
                        Err(c) => cause = Some(c),
                    }
                }
                DefKind::Enum => {
                    let v = self.members_named(d, name, &[DefKind::Variant]);
                    if v.is_empty() {
                        assoc = Some(self.assoc(d, name));
                    }
                    found.extend(v);
                }
                DefKind::Trait => {
                    let m = self.members_named(
                        d,
                        name,
                        &[
                            DefKind::Fn,
                            DefKind::Const,
                            DefKind::TypeAlias,
                            DefKind::Static,
                        ],
                    );
                    if m.is_empty() {
                        assoc = Some(Res::Candidate {
                            kind: CandKind::Assoc,
                            narrowed: None,
                        });
                    }
                    found.extend(m);
                }
                DefKind::Struct | DefKind::TypeAlias | DefKind::TypeParam | DefKind::Variant => {
                    assoc = Some(self.assoc(d, name));
                }
                _ => {}
            }
        }
        if !found.is_empty() {
            let res = Res::from_defs(found.clone());
            return (res, St::Defs(found));
        }
        if let Some(a) = assoc {
            // An associated item that no impl, trait or type anywhere has is a miss.
            if matches!(a, Res::Candidate { narrowed: None, .. })
                && !self.tables.member_names.contains(name)
            {
                let c = self.miss_cause(file, r, None);
                return (Res::Unresolved(c), St::Fail(c));
            }
            return (a, St::Cand);
        }
        let c = match cause {
            Some(c) => c,
            None => self.miss_cause(file, r, miss_scope),
        };
        (Res::Unresolved(c), St::Fail(c))
    }

    /// The resolution of a ref that is not part of a path walk.
    pub fn resolve_member_ref(
        &self,
        file: FileId,
        fi: &FileIndex,
        r: &Ref,
        paths: &[Vec<Res>],
    ) -> Res {
        let name = fi.slice(r.span);
        match r.kind {
            RefKind::Label => Res::Exact(DefId { file, idx: r.local }),
            RefKind::Field => {
                if self.tables.field_names.contains(name)
                    || (!name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()))
                {
                    Res::Candidate {
                        kind: CandKind::Field,
                        narrowed: None,
                    }
                } else {
                    Res::Unresolved(self.miss_cause(file, r, None))
                }
            }
            RefKind::Method => {
                if self.tables.method_names.contains(name) {
                    Res::Candidate {
                        kind: CandKind::Method,
                        narrowed: None,
                    }
                } else {
                    Res::Unresolved(self.miss_cause(file, r, None))
                }
            }
            RefKind::RecordField => {
                if r.aux != NONE {
                    if let Some(last) = paths.get(r.aux as usize).and_then(|v| v.last()) {
                        let mut found = Vec::new();
                        let mut known = false;
                        for &d in last.exact_defs() {
                            if let Some(def) = self.def(d) {
                                if matches!(def.kind, DefKind::Struct | DefKind::Variant) {
                                    known = true;
                                    found.extend(self.members_named(d, name, &[DefKind::Field]));
                                }
                            }
                        }
                        if !found.is_empty() {
                            return Res::from_defs(found);
                        }
                        if known {
                            return Res::Unresolved(self.miss_cause(file, r, None));
                        }
                    }
                }
                if self.tables.field_names.contains(name) {
                    Res::Candidate {
                        kind: CandKind::Field,
                        narrowed: None,
                    }
                } else {
                    Res::Unresolved(self.miss_cause(file, r, None))
                }
            }
            RefKind::IdentPat => {
                let found: Vec<DefId> = self
                    .lookup_lexical(file, r.scope, name, ns::VALUES)
                    .into_iter()
                    .filter(|d| {
                        self.def(*d).is_some_and(|x| {
                            matches!(x.kind, DefKind::Const | DefKind::Static | DefKind::Variant)
                                || (x.kind == DefKind::Struct && x.has(flags::VALUE_CTOR))
                        })
                    })
                    .collect();
                if found.is_empty() {
                    Res::Skipped
                } else {
                    Res::from_defs(found)
                }
            }
            RefKind::Path => Res::Skipped,
        }
    }
}

/// A set of names, for quick membership tests.
pub type NameSet = HashSet<Box<str>>;
