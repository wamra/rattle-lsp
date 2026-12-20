//! The workspace-wide tables: which file is which module of which crate,
//! the names each scope holds (after following imports to a fixpoint),
//! and the impls of each type.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::layout::CrateDef;
use crate::model::*;
use crate::resolve::{Cause, Ctx, Res, ScopeKey};

#[derive(Clone, Copy, Debug)]
pub struct Binding {
    pub def: DefId,
    pub ns: u8,
    pub vis: Vis,
}

#[derive(Clone, Copy, Debug)]
pub enum GlobSource {
    Scope(ScopeKey),
    Enum(DefId),
}

#[derive(Clone, Copy, Debug)]
pub struct Glob {
    pub source: GlobSource,
    pub vis: Vis,
}

/// Where a `mod name;` leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModTarget {
    File(FileId),
    /// The file exists but is not analysed.
    Skipped,
    /// No file was found.
    Missing,
}

#[derive(Clone, Debug)]
pub struct ImplRef {
    pub impl_def: DefId,
    /// The implemented trait, if it resolved.
    pub traits: Vec<DefId>,
}

#[derive(Clone, Debug)]
pub struct CrateInfo {
    pub name: String,
    pub label: String,
    pub pkg_dir: PathBuf,
    pub standalone: bool,
    pub root_file: Option<FileId>,
    /// Another crate already owns this crate's root file.
    pub shared_with: Option<usize>,
    pub deps: Vec<usize>,
    pub unknown_deps: Vec<String>,
    pub deps_incomplete: bool,
    pub dep_roots: HashMap<String, DefId>,
    pub preludes: Vec<ScopeKey>,
}

/// An import that never resolved.
#[derive(Clone, Debug)]
pub struct MissedImport {
    pub scope: u32,
    /// The name it would bind; `None` for a glob.
    pub name: Option<Box<str>>,
    pub cause: Cause,
}

#[derive(Debug, Default)]
pub struct Tables {
    pub crates: Vec<CrateInfo>,
    /// Per file: its crate, or [`NONE`].
    pub file_crate: Vec<u32>,
    pub mod_target: HashMap<DefId, ModTarget>,
    /// The scope that declares each file's module.
    pub file_parent: HashMap<FileId, ScopeKey>,
    pub names: HashMap<ScopeKey, HashMap<Box<str>, Vec<Binding>>>,
    pub globs: HashMap<ScopeKey, Vec<Glob>>,
    /// Imports that never resolved.
    pub unresolved_imports: Vec<(FileId, u32)>,
    /// Per file: what each import that never resolved would have bound, and why it did not.
    pub unresolved_causes: HashMap<FileId, Vec<MissedImport>>,
    pub type_impls: HashMap<DefId, Vec<ImplRef>>,
    pub impl_self: HashMap<DefId, Vec<DefId>>,
    pub member_names: HashSet<Box<str>>,
    pub method_names: HashSet<Box<str>>,
    pub field_names: HashSet<Box<str>>,
    pub members_by_name: HashMap<Box<str>, Vec<DefId>>,
    /// Per crate: a bit set of the crates it can see (itself and all its dependencies).
    pub closure: Vec<Vec<u64>>,
}

pub struct BuildInput<'a> {
    pub files: &'a [Option<Arc<FileIndex>>],
    pub paths: &'a [PathBuf],
    pub path_to_id: &'a HashMap<PathBuf, FileId>,
    /// Existing files that are not analysed.
    pub skipped: &'a HashSet<PathBuf>,
    pub crates: &'a [CrateDef],
}

pub(crate) fn ns_of(d: &Def) -> u8 {
    match d.kind {
        DefKind::Module
        | DefKind::Enum
        | DefKind::Trait
        | DefKind::TypeAlias
        | DefKind::ExternCrate => ns::TYPES,
        DefKind::Struct => {
            if d.has(flags::VALUE_CTOR) {
                ns::TYPES | ns::VALUES
            } else {
                ns::TYPES
            }
        }
        DefKind::Variant => ns::TYPES | ns::VALUES,
        DefKind::Fn | DefKind::Const | DefKind::Static => ns::VALUES,
        DefKind::Macro => ns::MACROS,
        _ => 0,
    }
}

struct Discover<'a> {
    input: &'a BuildInput<'a>,
    t: Tables,
}

impl Discover<'_> {
    fn file_state(&self, p: &Path) -> Option<Result<FileId, ()>> {
        if let Some(&id) = self.input.path_to_id.get(p) {
            if self
                .input
                .files
                .get(id.0 as usize)
                .is_some_and(|f| f.is_some())
            {
                return Some(Ok(id));
            }
        }
        if self.input.skipped.contains(p) {
            return Some(Err(()));
        }
        None
    }

    /// Walks the module tree of a crate from its root file.
    fn walk_crate(&mut self, ci: usize, root: FileId) {
        let root_path = self.input.paths[root.0 as usize].clone();
        let folder = root_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        self.t.file_crate[root.0 as usize] = ci as u32;
        let mut stack = vec![(root, folder)];
        while let Some((file, folder)) = stack.pop() {
            let Some(fi) = self.input.files[file.0 as usize].clone() else {
                continue;
            };
            let file_dir = self.input.paths[file.0 as usize]
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            for md in &fi.mod_decls {
                let def = &fi.defs[md.def as usize];
                let name = fi.slice(def.name).trim_start_matches("r#").to_owned();
                // Inline modules around the declaration add folders.
                let mut chain: Vec<&str> = Vec::new();
                let mut p = def.parent;
                while p != NONE && p != 0 {
                    let pd = &fi.defs[p as usize];
                    if pd.kind == DefKind::Module {
                        chain.push(fi.slice(pd.name));
                    }
                    p = pd.parent;
                }
                chain.reverse();
                let mut base = folder.clone();
                for c in &chain {
                    base.push(c);
                }
                let did = DefId { file, idx: md.def };
                let candidates: Vec<(PathBuf, PathBuf)> = match (&md.path_attr, fi.ext) {
                    (Some(rel), Ext::Rs) => {
                        let mut b = file_dir.clone();
                        for c in &chain {
                            b.push(c);
                        }
                        let target = b.join(rel);
                        let child = target.parent().map(Path::to_path_buf).unwrap_or_default();
                        vec![(target, child)]
                    }
                    _ => vec![
                        (base.join(format!("{name}.rt")), base.join(&name)),
                        (base.join(format!("{name}.rs")), base.join(&name)),
                        (base.join(&name).join("mod.rs"), base.join(&name)),
                    ],
                };
                let mut target = ModTarget::Missing;
                for (path, child_folder) in candidates {
                    match self.file_state(&path) {
                        Some(Ok(id)) => {
                            let owner = self.t.file_crate[id.0 as usize];
                            if owner == NONE {
                                self.t.file_crate[id.0 as usize] = ci as u32;
                                self.t.file_parent.insert(id, (file.0, def.scope));
                                stack.push((id, child_folder));
                                target = ModTarget::File(id);
                            } else if owner == ci as u32 && self.t.file_parent.contains_key(&id) {
                                target = ModTarget::File(id);
                            }
                            break;
                        }
                        Some(Err(())) => {
                            target = ModTarget::Skipped;
                            break;
                        }
                        None => {}
                    }
                }
                self.t.mod_target.insert(did, target);
            }
        }
    }
}

impl Tables {
    pub fn build(input: &BuildInput<'_>) -> Tables {
        let nfiles = input.files.len();
        let mut d = Discover {
            input,
            t: Tables {
                file_crate: vec![NONE; nfiles],
                ..Tables::default()
            },
        };
        // Crates from BUILD files first, in a stable order.
        let mut order: Vec<usize> = (0..input.crates.len()).collect();
        order.sort_by(|&a, &b| input.crates[a].label.cmp(&input.crates[b].label));
        let mut infos: Vec<CrateInfo> = input
            .crates
            .iter()
            .map(|c| CrateInfo {
                name: c.name.clone(),
                label: c.label.clone(),
                pkg_dir: c.pkg_dir.clone(),
                standalone: false,
                root_file: None,
                shared_with: None,
                deps: c.deps.clone(),
                unknown_deps: c.unknown_deps.clone(),
                deps_incomplete: c.deps_incomplete,
                dep_roots: HashMap::new(),
                preludes: Vec::new(),
            })
            .collect();
        for ci in order {
            if let Some(Ok(id)) = d.file_state(&input.crates[ci].root) {
                let owner = d.t.file_crate[id.0 as usize];
                if owner != NONE {
                    infos[ci].shared_with = Some(owner as usize);
                } else {
                    infos[ci].root_file = Some(id);
                    d.walk_crate(ci, id);
                }
            }
        }
        // Files no crate reaches are crates of their own.
        let core_std: Vec<usize> = ["core", "std"]
            .iter()
            .filter_map(|n| infos.iter().position(|c| c.name == *n && !c.standalone))
            .collect();
        let mut loose: Vec<usize> = (0..nfiles)
            .filter(|&i| input.files[i].is_some() && d.t.file_crate[i] == NONE)
            .collect();
        loose.sort_by(|&a, &b| input.paths[a].cmp(&input.paths[b]));
        for i in loose {
            if d.t.file_crate[i] != NONE {
                continue;
            }
            let path = &input.paths[i];
            let ci = infos.len();
            infos.push(CrateInfo {
                name: path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                label: path.display().to_string(),
                pkg_dir: path.parent().map(Path::to_path_buf).unwrap_or_default(),
                standalone: true,
                root_file: Some(FileId(i as u32)),
                shared_with: None,
                deps: core_std.clone(),
                unknown_deps: Vec::new(),
                deps_incomplete: false,
                dep_roots: HashMap::new(),
                preludes: Vec::new(),
            });
            d.walk_crate(ci, FileId(i as u32));
        }
        let mut t = d.t;
        // Dependency roots and the crates each crate can see.
        for ci in 0..infos.len() {
            let mut roots = HashMap::new();
            for &dep in &infos[ci].deps {
                if let Some(r) = infos[dep].root_file {
                    roots.insert(infos[dep].name.clone(), DefId { file: r, idx: 0 });
                }
            }
            infos[ci].dep_roots = roots;
        }
        let n = infos.len();
        let words = n.div_ceil(64).max(1);
        let mut closure = vec![vec![0u64; words]; n];
        for (c, bits) in closure.iter_mut().enumerate() {
            let mut stack = vec![c];
            while let Some(x) = stack.pop() {
                if bits[x / 64] & (1 << (x % 64)) != 0 {
                    continue;
                }
                bits[x / 64] |= 1 << (x % 64);
                stack.extend(infos[x].deps.iter().copied());
            }
        }
        t.closure = closure;
        t.crates = infos;
        t.initial_names(input);
        t.set_preludes(input);
        t.follow_imports(input);
        t.index_impls(input);
        t
    }

    pub fn crate_sees(&self, from: usize, to: usize) -> bool {
        self.closure
            .get(from)
            .is_some_and(|b| b.get(to / 64).is_some_and(|w| w & (1 << (to % 64)) != 0))
    }

    fn add_binding(&mut self, key: ScopeKey, name: &str, b: Binding) {
        let list = self
            .names
            .entry(key)
            .or_default()
            .entry(name.into())
            .or_default();
        if !list.iter().any(|x| x.def == b.def && x.ns == b.ns) {
            list.push(b);
        }
    }

    fn initial_names(&mut self, input: &BuildInput<'_>) {
        for (fid, f) in input.files.iter().enumerate() {
            let Some(fi) = f else { continue };
            let c = self.file_crate[fid];
            if c == NONE {
                continue;
            }
            let root_file = self.crates[c as usize].root_file;
            for (i, d) in fi.defs.iter().enumerate().skip(1) {
                if d.kind.is_local() || d.has(flags::MEMBER) || d.name.is_empty() {
                    continue;
                }
                let mask = ns_of(d);
                if mask == 0 {
                    continue;
                }
                let name = fi.slice(d.name).trim_start_matches("r#");
                let def = DefId {
                    file: FileId(fid as u32),
                    idx: i as u32,
                };
                if d.kind == DefKind::ExternCrate {
                    if let Some(&root) = self.crates[c as usize].dep_roots.get(name) {
                        self.add_binding(
                            (fid as u32, d.scope),
                            name,
                            Binding {
                                def: root,
                                ns: ns::TYPES,
                                vis: d.vis,
                            },
                        );
                    }
                    continue;
                }
                self.add_binding(
                    (fid as u32, d.scope),
                    name,
                    Binding {
                        def,
                        ns: mask,
                        vis: d.vis,
                    },
                );
                if d.kind == DefKind::Macro && d.has(flags::EXPORTED) {
                    if let Some(r) = root_file {
                        self.add_binding(
                            (r.0, 0),
                            name,
                            Binding {
                                def,
                                ns: ns::MACROS,
                                vis: Vis::Public,
                            },
                        );
                    }
                }
            }
        }
    }

    fn module_scope_in(
        &self,
        files: &[Option<Arc<FileIndex>>],
        root: FileId,
        name: &str,
        within: Option<ScopeKey>,
    ) -> Option<ScopeKey> {
        let scope = within.unwrap_or((root.0, 0));
        let b = self
            .names
            .get(&scope)?
            .get(name)?
            .iter()
            .find(|b| b.ns & ns::TYPES != 0)?;
        let ctx = Ctx {
            files,
            tables: self,
        };
        ctx.module_contents(b.def).ok()
    }

    fn set_preludes(&mut self, input: &BuildInput<'_>) {
        // The modules marked `#[lang = "prelude"]`, by crate.
        let mut marked: HashMap<u32, Vec<DefId>> = HashMap::new();
        for (fid, f) in input.files.iter().enumerate() {
            let Some(fi) = f else { continue };
            let c = self.file_crate[fid];
            if c == NONE {
                continue;
            }
            for (i, d) in fi.defs.iter().enumerate() {
                if d.has(flags::PRELUDE) {
                    marked.entry(c).or_default().push(DefId {
                        file: FileId(fid as u32),
                        idx: i as u32,
                    });
                }
            }
        }
        for ci in 0..self.crates.len() {
            let mut out: Vec<ScopeKey> = Vec::new();
            let deps = self.crates[ci].deps.clone();
            // `std::prelude::unconfined`, `std::prelude`, then the prelude `core` marks.
            if let Some(&std_dep) = deps.iter().find(|&&d| self.crates[d].name == "std") {
                if let Some(root) = self.crates[std_dep].root_file {
                    if let Some(pre) = self.module_scope_in(input.files, root, "prelude", None) {
                        if let Some(un) =
                            self.module_scope_in(input.files, root, "unconfined", Some(pre))
                        {
                            out.push(un);
                        }
                        out.push(pre);
                    }
                }
            }
            let mut own: Vec<usize> = deps;
            own.push(ci);
            for dep in own {
                for d in marked.get(&(dep as u32)).into_iter().flatten() {
                    let ctx = Ctx {
                        files: input.files,
                        tables: self,
                    };
                    if let Ok(k) = ctx.module_contents(*d) {
                        if !out.contains(&k) {
                            out.push(k);
                        }
                    }
                }
            }
            self.crates[ci].preludes = out;
        }
    }

    fn follow_imports(&mut self, input: &BuildInput<'_>) {
        let mut pending: Vec<(FileId, u32)> = Vec::new();
        for (fid, f) in input.files.iter().enumerate() {
            let Some(fi) = f else { continue };
            if self.file_crate[fid] == NONE {
                continue;
            }
            for i in 0..fi.imports.len() {
                pending.push((FileId(fid as u32), i as u32));
            }
        }
        for _round in 0..100 {
            let mut names: Vec<(ScopeKey, String, Binding)> = Vec::new();
            let mut globs: Vec<(ScopeKey, Glob)> = Vec::new();
            let mut still: Vec<(FileId, u32)> = Vec::new();
            {
                let ctx = Ctx {
                    files: input.files,
                    tables: self,
                };
                for &(f, i) in &pending {
                    let Some(fi) = ctx.fi(f) else { continue };
                    let imp = &fi.imports[i as usize];
                    let res = ctx.resolve_path(f, imp.path);
                    let Some(last) = res.last() else { continue };
                    let defs = last.exact_defs();
                    if defs.is_empty() {
                        still.push((f, i));
                        continue;
                    }
                    let key = (f.0, imp.scope);
                    let path = &fi.paths[imp.path as usize];
                    match imp.kind {
                        ImportKind::Glob => {
                            let mut any = false;
                            for &d in defs {
                                match ctx.def(d).map(|x| x.kind) {
                                    Some(DefKind::Module) => {
                                        if let Ok(k) = ctx.module_contents(d) {
                                            globs.push((
                                                key,
                                                Glob {
                                                    source: GlobSource::Scope(k),
                                                    vis: imp.vis,
                                                },
                                            ));
                                            any = true;
                                        }
                                    }
                                    Some(DefKind::Enum) => {
                                        globs.push((
                                            key,
                                            Glob {
                                                source: GlobSource::Enum(d),
                                                vis: imp.vis,
                                            },
                                        ));
                                        any = true;
                                    }
                                    _ => {}
                                }
                            }
                            if !any {
                                still.push((f, i));
                            }
                        }
                        ImportKind::Single | ImportKind::SelfImport => {
                            if imp.underscore {
                                continue;
                            }
                            let name_span = match imp.alias {
                                Some(a) => a,
                                None => {
                                    let k = if imp.kind == ImportKind::SelfImport {
                                        path.segs.len().saturating_sub(2)
                                    } else {
                                        path.segs.len().saturating_sub(1)
                                    };
                                    fi.refs[path.segs[k] as usize].span
                                }
                            };
                            let name = fi.slice(name_span).trim_start_matches("r#").to_owned();
                            for &d in defs {
                                let Some(def) = ctx.def(d) else { continue };
                                let m = ns_of(def);
                                if m != 0 {
                                    names.push((
                                        key,
                                        name.clone(),
                                        Binding {
                                            def: d,
                                            ns: m,
                                            vis: imp.vis,
                                        },
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            let progress = pending.len() != still.len();
            for (k, n, b) in names {
                self.add_binding(k, &n, b);
            }
            for (k, g) in globs {
                self.globs.entry(k).or_default().push(g);
            }
            pending = still;
            if !progress || pending.is_empty() {
                break;
            }
        }
        self.unresolved_imports = pending;
        self.unresolved_causes = self.missed_imports(input);
    }

    fn missed_imports(&self, input: &BuildInput<'_>) -> HashMap<FileId, Vec<MissedImport>> {
        let ctx = Ctx {
            files: input.files,
            tables: self,
        };
        let mut out: HashMap<FileId, Vec<MissedImport>> = HashMap::new();
        for &(f, i) in &self.unresolved_imports {
            let Some(fi) = ctx.fi(f) else { continue };
            let imp = &fi.imports[i as usize];
            let res = ctx.resolve_path(f, imp.path);
            let mut cause = res
                .iter()
                .find_map(|r| {
                    if let Res::Unresolved(c) = r {
                        Some(*c)
                    } else {
                        None
                    }
                })
                .unwrap_or(Cause::NotFound);
            if cause == Cause::NotFound && imp.kind == ImportKind::Glob {
                // A glob of a module whose file is missing or not analysed.
                if let Some(c) = res.last().and_then(|l| {
                    l.exact_defs()
                        .iter()
                        .find_map(|&d| ctx.module_contents(d).err())
                }) {
                    cause = c;
                }
            }
            let path = &fi.paths[imp.path as usize];
            let name = match imp.kind {
                ImportKind::Glob => None,
                _ if imp.underscore => continue,
                _ => {
                    let span = match imp.alias {
                        Some(a) => a,
                        None => {
                            let k = if imp.kind == ImportKind::SelfImport {
                                path.segs.len().saturating_sub(2)
                            } else {
                                path.segs.len().saturating_sub(1)
                            };
                            let Some(&seg) = path.segs.get(k) else {
                                continue;
                            };
                            fi.refs[seg as usize].span
                        }
                    };
                    Some(Box::<str>::from(fi.slice(span).trim_start_matches("r#")))
                }
            };
            out.entry(f).or_default().push(MissedImport {
                scope: imp.scope,
                name,
                cause,
            });
        }
        out
    }

    fn index_impls(&mut self, input: &BuildInput<'_>) {
        let mut self_of: Vec<(DefId, Vec<DefId>)> = Vec::new();
        let mut type_impls: HashMap<DefId, Vec<ImplRef>> = HashMap::new();
        {
            let ctx = Ctx {
                files: input.files,
                tables: self,
            };
            for (fid, f) in input.files.iter().enumerate() {
                let Some(fi) = f else { continue };
                if self.file_crate[fid] == NONE {
                    continue;
                }
                let file = FileId(fid as u32);
                for im in &fi.impls {
                    let me = DefId { file, idx: im.def };
                    let pick = |p: u32, kinds: &[DefKind]| -> Vec<DefId> {
                        if p == NONE {
                            return Vec::new();
                        }
                        let res = ctx.resolve_path(file, p);
                        let Some(last) = res.last() else {
                            return Vec::new();
                        };
                        last.exact_defs()
                            .iter()
                            .copied()
                            .filter(|d| ctx.def(*d).is_some_and(|x| kinds.contains(&x.kind)))
                            .collect()
                    };
                    let targets = pick(
                        im.self_path,
                        &[
                            DefKind::Struct,
                            DefKind::Enum,
                            DefKind::TypeAlias,
                            DefKind::Trait,
                        ],
                    );
                    let traits = pick(im.trait_path, &[DefKind::Trait]);
                    for &t in &targets {
                        type_impls.entry(t).or_default().push(ImplRef {
                            impl_def: me,
                            traits: traits.clone(),
                        });
                    }
                    self_of.push((me, targets));
                }
            }
        }
        self.impl_self = self_of.into_iter().collect();
        self.type_impls = type_impls;
        for (fid, f) in input.files.iter().enumerate() {
            let Some(fi) = f else { continue };
            for (i, d) in fi.defs.iter().enumerate() {
                if !d.has(flags::MEMBER) || d.name.is_empty() {
                    continue;
                }
                let parent_kind = fi.defs.get(d.parent as usize).map(|p| p.kind);
                let name: Box<str> = fi.slice(d.name).into();
                let id = DefId {
                    file: FileId(fid as u32),
                    idx: i as u32,
                };
                match (d.kind, parent_kind) {
                    (DefKind::Fn, Some(DefKind::Impl | DefKind::Trait)) => {
                        self.method_names.insert(name.clone());
                        self.member_names.insert(name.clone());
                        self.members_by_name.entry(name).or_default().push(id);
                    }
                    (
                        DefKind::Const | DefKind::TypeAlias | DefKind::Static,
                        Some(DefKind::Impl | DefKind::Trait),
                    ) => {
                        self.member_names.insert(name.clone());
                        self.members_by_name.entry(name).or_default().push(id);
                    }
                    (DefKind::Field, _) => {
                        self.field_names.insert(name.clone());
                        self.members_by_name.entry(name).or_default().push(id);
                    }
                    _ => {}
                }
            }
        }
    }
}

/// The resolution of every ref in a file, with reverse indexes.
#[derive(Debug, Default)]
pub struct FileRes {
    pub res: Vec<Res>,
    /// Exact targets to the refs that reach them.
    pub by_target: HashMap<DefId, Vec<u32>>,
    /// Candidates narrowed to a target.
    pub by_cand_target: HashMap<DefId, Vec<u32>>,
    /// Candidate refs by the name they use.
    pub by_cand_name: HashMap<Box<str>, Vec<u32>>,
}

pub fn resolve_file(ctx: &Ctx<'_>, file: FileId) -> FileRes {
    let Some(fi) = ctx.fi(file) else {
        return FileRes::default();
    };
    let mut out = FileRes {
        res: vec![Res::Skipped; fi.refs.len()],
        ..FileRes::default()
    };
    if ctx
        .tables
        .file_crate
        .get(file.0 as usize)
        .copied()
        .unwrap_or(NONE)
        == NONE
    {
        return out;
    }
    let paths: Vec<Vec<Res>> = (0..fi.paths.len() as u32)
        .map(|p| ctx.resolve_path(file, p))
        .collect();
    for (i, r) in fi.refs.iter().enumerate() {
        let res = match r.kind {
            RefKind::Path => {
                if r.path == NONE {
                    if r.local != NONE {
                        Res::Exact(DefId { file, idx: r.local })
                    } else {
                        Res::Skipped
                    }
                } else {
                    paths
                        .get(r.path as usize)
                        .and_then(|v| v.get(r.seg as usize))
                        .cloned()
                        .unwrap_or(Res::Skipped)
                }
            }
            _ => ctx.resolve_member_ref(file, fi, r, &paths),
        };
        match &res {
            Res::Exact(_) | Res::ExactMany(_) => {
                for &d in res.exact_defs() {
                    out.by_target.entry(d).or_default().push(i as u32);
                }
            }
            Res::Candidate {
                narrowed: Some(list),
                ..
            } => {
                for &d in list.iter() {
                    out.by_cand_target.entry(d).or_default().push(i as u32);
                }
            }
            Res::Candidate { narrowed: None, .. } => {
                out.by_cand_name
                    .entry(fi.slice(r.span).into())
                    .or_default()
                    .push(i as u32);
            }
            _ => {}
        }
        out.res[i] = res;
    }
    out
}
