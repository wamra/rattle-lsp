//! Editor features as pure functions over a [`Snapshot`], in byte offsets.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::antt;
use crate::model::*;
use crate::resolve::{CandKind, Confidence, Res};
use crate::snapshot::Snapshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SymKind {
    Module,
    Struct,
    Enum,
    Variant,
    Trait,
    Impl,
    Function,
    Method,
    Field,
    Const,
    Static,
    TypeAlias,
    Variable,
    Parameter,
    Macro,
}

#[derive(Clone, Debug)]
pub struct SymbolNode {
    pub name: String,
    pub detail: Option<String>,
    pub kind: SymKind,
    pub range: Span,
    pub selection: Span,
    pub children: Vec<SymbolNode>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Loc {
    pub path: PathBuf,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefLoc {
    pub loc: Loc,
    pub confidence: Confidence,
}

#[derive(Clone, Debug)]
pub struct WsSymbol {
    pub name: String,
    pub kind: SymKind,
    pub container: Option<String>,
    pub loc: Loc,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallItemData {
    pub name: String,
    pub kind: SymKind,
    pub detail: Option<String>,
    pub path: PathBuf,
    pub range: Span,
    pub selection: Span,
}

#[derive(Clone, Debug)]
pub struct CallEdgeData {
    pub item: CallItemData,
    pub call_sites: Vec<Span>,
    pub confidence: Confidence,
}

#[derive(Clone, Debug)]
pub struct HoverData {
    pub markdown: String,
    pub range: Span,
}

#[derive(Clone, Debug)]
pub struct DiagData {
    pub span: Span,
    pub message: String,
}

pub(crate) struct SymbolEntry {
    name: String,
    lower: Vec<char>,
    kind: SymKind,
    container: Option<String>,
    file: FileId,
    span: Span,
}

/// What the cursor is on: definitions with a confidence.
#[derive(Clone, Debug)]
pub struct Targets {
    /// The identifier under the cursor.
    pub span: Span,
    pub defs: Vec<DefId>,
    pub confidence: Confidence,
    /// The cursor is on the definition's own name.
    pub is_decl: bool,
    /// For a candidate set built from a name: its kind and the name.
    pub by_name: Option<(CandKind, String)>,
    pub file: FileId,
}

const CAND_CAP: usize = 200;

fn kind_of(fi: &FileIndex, d: &Def) -> Option<SymKind> {
    let in_impl = fi
        .defs
        .get(d.parent as usize)
        .is_some_and(|p| matches!(p.kind, DefKind::Impl | DefKind::Trait));
    Some(match d.kind {
        DefKind::Module | DefKind::ExternCrate => SymKind::Module,
        DefKind::Struct => SymKind::Struct,
        DefKind::Enum => SymKind::Enum,
        DefKind::Trait => SymKind::Trait,
        DefKind::TypeAlias => SymKind::TypeAlias,
        DefKind::Fn => {
            if in_impl {
                SymKind::Method
            } else {
                SymKind::Function
            }
        }
        DefKind::Const => SymKind::Const,
        DefKind::Static => SymKind::Static,
        DefKind::Variant => SymKind::Variant,
        DefKind::Field => SymKind::Field,
        DefKind::Impl => SymKind::Impl,
        DefKind::Macro => SymKind::Macro,
        DefKind::Ghost => SymKind::Variable,
        DefKind::Local | DefKind::Label => SymKind::Variable,
        DefKind::Param | DefKind::TypeParam | DefKind::ConstParam => SymKind::Parameter,
    })
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Snapshot {
    // ---- positions ----

    fn file_of_path(&self, p: &Path) -> Option<FileId> {
        let id = self.id_of(p)?;
        self.file(id)?;
        Some(id)
    }

    pub fn def_loc(&self, d: DefId) -> Option<Loc> {
        let fi = self.file(d.file)?;
        let def = fi.defs.get(d.idx as usize)?;
        let path = self.path(d.file)?.to_path_buf();
        // A module in its own file is best reached at the top of that file.
        if def.kind == DefKind::Module && def.has(flags::OUT_OF_LINE) {
            if let Some(crate::tables::ModTarget::File(f)) = self.tables.mod_target.get(&d) {
                return Some(Loc {
                    path: self.path(*f)?.to_path_buf(),
                    span: Span::new(0, 0),
                });
            }
        }
        let span = if def.name.is_empty() {
            Span::new(def.range.start, def.range.start)
        } else {
            def.name
        };
        Some(Loc { path, span })
    }

    /// The candidate definitions of a name, narrowed to what a crate can see.
    pub fn candidate_defs(&self, kind: CandKind, name: &str, from: FileId) -> Vec<DefId> {
        let Some(list) = self.tables.members_by_name.get(name) else {
            return Vec::new();
        };
        let from_crate = self.crate_of(from);
        let mut out: Vec<DefId> = list
            .iter()
            .copied()
            .filter(|d| {
                let Some(fi) = self.file(d.file) else {
                    return false;
                };
                let def = &fi.defs[d.idx as usize];
                let parent = fi.defs.get(def.parent as usize).map(|p| p.kind);
                let kind_ok = match kind {
                    CandKind::Method => def.kind == DefKind::Fn,
                    CandKind::Field => def.kind == DefKind::Field,
                    CandKind::Assoc => matches!(parent, Some(DefKind::Impl | DefKind::Trait)),
                };
                if !kind_ok {
                    return false;
                }
                match (from_crate, self.crate_of(d.file)) {
                    (Some(a), Some(b)) => self.tables.crate_sees(a, b),
                    _ => true,
                }
            })
            .collect();
        let from_crate_id = from_crate;
        out.sort_by_key(|d| {
            (
                d.file != from,
                self.crate_of(d.file) != from_crate_id,
                self.path(d.file).map(Path::to_path_buf),
                d.idx,
            )
        });
        out.truncate(CAND_CAP);
        out
    }

    pub fn targets_at(&self, path: &Path, offset: u32) -> Option<Targets> {
        let file = self.file_of_path(path)?;
        let fi = self.file(file)?;
        let fr = self.file_res(file)?;
        let mut refs = fi.refs_at(offset);
        refs.sort_by_key(|&i| fi.refs[i as usize].span.end - fi.refs[i as usize].span.start);
        let mut defs: Vec<DefId> = Vec::new();
        let mut conf = Confidence::Unresolved;
        let mut span = None;
        let mut by_name = None;
        for &ri in &refs {
            let r = &fi.refs[ri as usize];
            if span.is_some_and(|s| s != r.span) {
                break;
            }
            span = Some(r.span);
            match &fr.res[ri as usize] {
                Res::Exact(d) => {
                    defs.push(*d);
                    conf = Confidence::Exact;
                }
                Res::ExactMany(ds) => {
                    defs.extend(ds.iter().copied());
                    conf = Confidence::Exact;
                }
                Res::Candidate {
                    narrowed: Some(ds), ..
                } => {
                    defs.extend(ds.iter().copied());
                    if conf != Confidence::Exact {
                        conf = Confidence::Candidate;
                    }
                }
                Res::Candidate {
                    kind,
                    narrowed: None,
                } => {
                    let name = fi.slice(r.span).to_owned();
                    defs.extend(self.candidate_defs(*kind, &name, file));
                    by_name = Some((*kind, name));
                    if conf != Confidence::Exact {
                        conf = Confidence::Candidate;
                    }
                }
                _ => {}
            }
        }
        if let Some(span) = span {
            defs.sort();
            defs.dedup();
            return Some(Targets {
                span,
                defs,
                confidence: conf,
                is_decl: false,
                by_name,
                file,
            });
        }
        let d = fi.def_name_at(offset)?;
        let def = &fi.defs[d as usize];
        Some(Targets {
            span: def.name,
            defs: vec![DefId { file, idx: d }],
            confidence: Confidence::Exact,
            is_decl: true,
            by_name: None,
            file,
        })
    }

    // ---- diagnostics and symbols ----

    pub fn diagnostics(&self, path: &Path) -> Vec<DiagData> {
        let Some(fi) = self.id_of(path).and_then(|f| self.file(f)) else {
            return Vec::new();
        };
        fi.errors
            .iter()
            .map(|(s, m)| DiagData {
                span: *s,
                message: m.clone(),
            })
            .collect()
    }

    pub fn document_symbols(&self, path: &Path) -> Vec<SymbolNode> {
        let Some(fi) = self.id_of(path).and_then(|f| self.file(f)) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for c in fi.children(0) {
            self.symbol_rec(fi, c, &mut out, 0);
        }
        out
    }

    fn symbol_rec(&self, fi: &FileIndex, idx: u32, out: &mut Vec<SymbolNode>, depth: u32) {
        let d = &fi.defs[idx as usize];
        if depth > 200 {
            return;
        }
        if d.kind.is_local() {
            return;
        }
        let Some(kind) = kind_of(fi, d) else { return };
        let (name, selection) = if d.kind == DefKind::Impl {
            let head = fi.slice(Span::new(d.sig.start, d.sig.end));
            (
                collapse(head),
                Span::new(d.sig.start, (d.sig.start + 4).min(d.range.end)),
            )
        } else {
            (fi.slice(d.name).to_owned(), d.name)
        };
        if name.is_empty() {
            return;
        }
        let selection = if d.range.encloses(selection) {
            selection
        } else {
            Span::new(d.range.start, d.range.start)
        };
        let detail = match d.kind {
            DefKind::Fn => {
                let mut s = collapse(fi.slice(d.sig));
                if s.len() > 120 {
                    s.truncate(s.floor_char_boundary(120));
                }
                Some(s)
            }
            _ => None,
        };
        let mut children = Vec::new();
        for c in fi.children(idx) {
            self.symbol_rec(fi, c, &mut children, depth + 1);
        }
        out.push(SymbolNode {
            name,
            detail,
            kind,
            range: d.range,
            selection,
            children,
        });
    }

    fn symbols(&self) -> &Vec<SymbolEntry> {
        self.symbols.get_or_init(|| {
            let mut v = Vec::new();
            for (i, f) in self.files.iter().enumerate() {
                let Some(fi) = f else { continue };
                for (di, d) in fi.defs.iter().enumerate() {
                    if d.kind.is_local()
                        || d.name.is_empty()
                        || matches!(d.kind, DefKind::Field | DefKind::Impl | DefKind::Ghost)
                    {
                        continue;
                    }
                    let Some(kind) = kind_of(fi, d) else { continue };
                    let name = fi.slice(d.name).to_owned();
                    let container = container_name(fi, d.parent);
                    v.push(SymbolEntry {
                        lower: name.to_lowercase().chars().collect(),
                        name,
                        kind,
                        container,
                        file: FileId(i as u32),
                        span: d.name,
                    });
                    let _ = di;
                }
            }
            v
        })
    }

    /// Fuzzy (subsequence) search over every named item of the workspace.
    pub fn workspace_symbols(&self, query: &str, cap: usize) -> Vec<WsSymbol> {
        let q: Vec<char> = query
            .to_lowercase()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let mut scored: Vec<(u32, &SymbolEntry)> = Vec::new();
        for e in self.symbols() {
            if let Some(s) = fuzzy_score(&q, &e.lower) {
                scored.push((s, e));
            }
        }
        scored.sort_by(|a, b| {
            (a.0, a.1.name.len(), &a.1.name, a.1.file, a.1.span.start).cmp(&(
                b.0,
                b.1.name.len(),
                &b.1.name,
                b.1.file,
                b.1.span.start,
            ))
        });
        scored
            .into_iter()
            .take(cap)
            .filter_map(|(_, e)| {
                Some(WsSymbol {
                    name: e.name.clone(),
                    kind: e.kind,
                    container: e.container.clone(),
                    loc: Loc {
                        path: self.path(e.file)?.to_path_buf(),
                        span: e.span,
                    },
                })
            })
            .collect()
    }

    // ---- definition and references ----

    pub fn definition(&self, path: &Path, offset: u32) -> Vec<Loc> {
        let Some(t) = self.targets_at(path, offset) else {
            return Vec::new();
        };
        let mut out: Vec<Loc> = Vec::new();
        for d in t.defs {
            if let Some(l) = self.def_loc(d) {
                if !out.contains(&l) {
                    out.push(l);
                }
            }
        }
        out
    }

    /// All references to what is at `offset`: exact ones, and candidates by name.
    pub fn references(&self, path: &Path, offset: u32, include_decl: bool) -> Vec<RefLoc> {
        let Some(t) = self.targets_at(path, offset) else {
            return Vec::new();
        };
        self.references_of(&t.defs, include_decl)
    }

    pub fn references_of(&self, defs: &[DefId], include_decl: bool) -> Vec<RefLoc> {
        let mut found: HashMap<(FileId, Span), Confidence> = HashMap::new();
        let want: HashSet<DefId> = defs.iter().copied().collect();
        // Names whose by-name candidates could reach one of these members.
        let mut names: HashMap<String, Vec<(CandKind, Option<usize>)>> = HashMap::new();
        for &d in defs {
            let Some(fi) = self.file(d.file) else {
                continue;
            };
            let def = &fi.defs[d.idx as usize];
            if def.has(flags::MEMBER) && !def.name.is_empty() {
                let k = match def.kind {
                    DefKind::Field => CandKind::Field,
                    DefKind::Fn => CandKind::Method,
                    _ => CandKind::Assoc,
                };
                names
                    .entry(fi.slice(def.name).to_owned())
                    .or_default()
                    .push((k, self.crate_of(d.file)));
            }
            if include_decl && !def.name.is_empty() {
                found.insert((d.file, def.name), Confidence::Exact);
            }
        }
        for (i, fr) in self.res.iter().enumerate() {
            let (Some(fr), Some(fi)) = (fr, &self.files[i]) else {
                continue;
            };
            let file = FileId(i as u32);
            for d in &want {
                if let Some(v) = fr.by_target.get(d) {
                    for &r in v {
                        found.insert((file, fi.refs[r as usize].span), Confidence::Exact);
                    }
                }
                if let Some(v) = fr.by_cand_target.get(d) {
                    for &r in v {
                        found
                            .entry((file, fi.refs[r as usize].span))
                            .or_insert(Confidence::Candidate);
                    }
                }
            }
            for (name, kinds) in &names {
                let Some(v) = fr.by_cand_name.get(name.as_str()) else {
                    continue;
                };
                let my_crate = self.crate_of(file);
                for &r in v {
                    let Res::Candidate { kind, .. } = &fr.res[r as usize] else {
                        continue;
                    };
                    let ok = kinds.iter().any(|(k, dc)| {
                        let compat = *k == *kind
                            || (*kind == CandKind::Assoc && *k != CandKind::Field)
                            || (*k == CandKind::Assoc && *kind == CandKind::Method);
                        let vis = match (my_crate, dc) {
                            (Some(a), Some(b)) => self.tables.crate_sees(a, *b),
                            _ => true,
                        };
                        compat && vis
                    });
                    if ok {
                        found
                            .entry((file, fi.refs[r as usize].span))
                            .or_insert(Confidence::Candidate);
                    }
                }
            }
        }
        let mut out: Vec<RefLoc> = found
            .into_iter()
            .filter_map(|((f, span), confidence)| {
                Some(RefLoc {
                    loc: Loc {
                        path: self.path(f)?.to_path_buf(),
                        span,
                    },
                    confidence,
                })
            })
            .collect();
        out.sort_by(|a, b| (&a.loc.path, a.loc.span.start).cmp(&(&b.loc.path, b.loc.span.start)));
        out
    }

    // ---- hover ----

    pub fn hover(&self, path: &Path, offset: u32) -> Option<HoverData> {
        let t = self.targets_at(path, offset)?;
        if t.defs.is_empty() {
            return None;
        }
        let mut md = String::new();
        let shown: Vec<DefId> = t
            .defs
            .iter()
            .copied()
            .take(if t.confidence == Confidence::Exact {
                4
            } else {
                5
            })
            .collect();
        for (i, d) in shown.iter().enumerate() {
            if i > 0 {
                md.push_str("\n---\n");
            }
            self.describe(*d, &mut md);
        }
        if t.defs.len() > shown.len() {
            md.push_str(&format!("\n\n*and {} more*", t.defs.len() - shown.len()));
        }
        if t.confidence == Confidence::Candidate {
            md.push_str(&format!(
                "\n\n*Candidate resolution: {} possible definition{}, chosen by name because the type is not known.*",
                t.defs.len(),
                if t.defs.len() == 1 { "" } else { "s" }
            ));
        }
        Some(HoverData {
            markdown: md,
            range: t.span,
        })
    }

    fn describe(&self, d: DefId, md: &mut String) {
        let Some(fi) = self.file(d.file) else { return };
        let Some(def) = fi.defs.get(d.idx as usize) else {
            return;
        };
        let sig = collapse_keep_lines(fi.slice(def.sig));
        let elided = def.sig.end < def.range.end
            && !fi
                .slice(Span::new(def.sig.end, def.range.end))
                .trim_start()
                .starts_with(';');
        let body = if def.kind.is_local() {
            match def.kind {
                DefKind::Local => format!("let {}", fi.slice(def.name)),
                DefKind::Label => fi.slice(def.name).to_owned(),
                _ => collapse(fi.slice(def.range)),
            }
        } else if elided {
            format!("{sig} {{ .. }}")
        } else {
            sig
        };
        md.push_str("```rattle\n");
        md.push_str(&body);
        md.push_str("\n```\n");
        if def.kind.is_local() {
            return;
        }
        let doc = doc_comment(&fi.text, def.range.start);
        if !doc.is_empty() {
            md.push('\n');
            md.push_str(&doc);
            md.push('\n');
        }
        let clauses: Vec<&Span> = fi
            .contracts
            .iter()
            .filter(|(f, _)| *f == d.idx)
            .map(|(_, s)| s)
            .collect();
        if !clauses.is_empty() {
            md.push_str("\n**Contract**\n```rattle\n");
            for c in clauses {
                md.push_str(fi.slice(*c).trim());
                md.push('\n');
            }
            md.push_str("```\n");
        }
        if def.kind == DefKind::Fn {
            if let Some(c) = self.crate_of(d.file) {
                let name = fi.slice(def.name);
                let files = antt::mentioning_files(self, c, name);
                if !files.is_empty() {
                    md.push_str("\n**Spec and proof files that mention this name** (textual match, not resolved):\n");
                    for (shown, f) in files.iter().enumerate() {
                        if shown >= 12 {
                            md.push_str(&format!("- and {} more\n", files.len() - shown));
                            break;
                        }
                        md.push_str(&format!("- `{}`\n", self.display_path(f, c)));
                    }
                }
            }
        }
    }

    fn display_path(&self, p: &Path, c: usize) -> String {
        let base = self
            .tables
            .crates
            .get(c)
            .map(|c| c.pkg_dir.clone())
            .unwrap_or_default();
        p.strip_prefix(&base)
            .map(|r| r.display().to_string())
            .unwrap_or_else(|_| p.display().to_string())
    }

    // ---- call hierarchy ----

    fn call_item(&self, d: DefId, confidence: Confidence) -> Option<CallItemData> {
        let fi = self.file(d.file)?;
        let def = fi.defs.get(d.idx as usize)?;
        let kind = kind_of(fi, def)?;
        let crate_name = self
            .crate_of(d.file)
            .and_then(|c| self.tables.crates.get(c))
            .map(|c| c.name.clone());
        let mut detail = crate_name.unwrap_or_default();
        if confidence == Confidence::Candidate {
            if !detail.is_empty() {
                detail.push_str(" · ");
            }
            detail.push_str("candidate (resolved by name)");
        }
        Some(CallItemData {
            name: fi.slice(def.name).to_owned(),
            kind,
            detail: if detail.is_empty() {
                None
            } else {
                Some(detail)
            },
            path: self.path(d.file)?.to_path_buf(),
            range: def.range,
            selection: def.name,
        })
    }

    fn def_of_item(&self, item: &CallItemData) -> Option<DefId> {
        let file = self.file_of_path(&item.path)?;
        let fi = self.file(file)?;
        let idx = fi
            .defs
            .iter()
            .position(|d| d.name == item.selection && d.kind == DefKind::Fn)?;
        Some(DefId {
            file,
            idx: idx as u32,
        })
    }

    fn enclosing_fn(fi: &FileIndex, offset: u32) -> Option<u32> {
        let mut best: Option<(u32, u32)> = None;
        for (i, d) in fi.defs.iter().enumerate() {
            if d.kind == DefKind::Fn && d.range.contains(offset) {
                let size = d.range.end - d.range.start;
                if best.is_none_or(|(_, s)| size < s) {
                    best = Some((i as u32, size));
                }
            }
        }
        best.map(|(i, _)| i)
    }

    pub fn prepare_call_hierarchy(&self, path: &Path, offset: u32) -> Vec<CallItemData> {
        let mut out = Vec::new();
        if let Some(t) = self.targets_at(path, offset) {
            for d in &t.defs {
                if self
                    .file(d.file)
                    .is_some_and(|fi| fi.defs[d.idx as usize].kind == DefKind::Fn)
                {
                    out.extend(self.call_item(*d, t.confidence));
                }
            }
        }
        if out.is_empty() {
            if let Some(fi) = self.id_of(path).and_then(|f| self.file(f).map(|x| (f, x))) {
                if let Some(i) = Self::enclosing_fn(fi.1, offset) {
                    out.extend(self.call_item(DefId { file: fi.0, idx: i }, Confidence::Exact));
                }
            }
        }
        out
    }

    pub fn incoming_calls(&self, item: &CallItemData) -> Vec<CallEdgeData> {
        let Some(target) = self.def_of_item(item) else {
            return Vec::new();
        };
        let mut groups: HashMap<DefId, (Vec<Span>, bool, bool)> = HashMap::new();
        let refs = self.references_of(&[target], false);
        for r in refs {
            let Some(file) = self.id_of(&r.loc.path) else {
                continue;
            };
            let Some(fi) = self.file(file) else { continue };
            // Only call sites count.
            let Some(ri) = fi
                .refs_at(r.loc.span.start)
                .into_iter()
                .find(|&i| fi.refs[i as usize].span == r.loc.span)
            else {
                continue;
            };
            if fi.refs[ri as usize].flags & ref_flags::CALL == 0 {
                continue;
            }
            let Some(caller) = Self::enclosing_fn(fi, r.loc.span.start) else {
                continue;
            };
            let e = groups.entry(DefId { file, idx: caller }).or_default();
            e.0.push(r.loc.span);
            if r.confidence == Confidence::Exact {
                e.1 = true;
            } else {
                e.2 = true;
            }
        }
        let mut out: Vec<CallEdgeData> = groups
            .into_iter()
            .filter_map(|(caller, (sites, exact, _cand))| {
                let conf = if exact {
                    Confidence::Exact
                } else {
                    Confidence::Candidate
                };
                let item = self.call_item(caller, conf)?;
                let mut call_sites = sites;
                call_sites.sort_by_key(|s| s.start);
                Some(CallEdgeData {
                    item,
                    call_sites,
                    confidence: conf,
                })
            })
            .collect();
        out.sort_by(|a, b| {
            (&a.item.path, a.item.selection.start).cmp(&(&b.item.path, b.item.selection.start))
        });
        out
    }

    pub fn outgoing_calls(&self, item: &CallItemData) -> Vec<CallEdgeData> {
        let Some(me) = self.def_of_item(item) else {
            return Vec::new();
        };
        let (Some(fi), Some(fr)) = (self.file(me.file), self.file_res(me.file)) else {
            return Vec::new();
        };
        let range = fi.defs[me.idx as usize].range;
        let mut groups: HashMap<DefId, (Vec<Span>, Confidence)> = HashMap::new();
        for (i, r) in fi.refs.iter().enumerate() {
            if r.flags & ref_flags::CALL == 0 || !range.encloses(r.span) {
                continue;
            }
            if Self::enclosing_fn(fi, r.span.start) != Some(me.idx) {
                continue;
            }
            let (defs, conf): (Vec<DefId>, Confidence) = match &fr.res[i] {
                Res::Exact(d) => (vec![*d], Confidence::Exact),
                Res::ExactMany(ds) => (ds.to_vec(), Confidence::Exact),
                Res::Candidate {
                    narrowed: Some(ds), ..
                } => (ds.to_vec(), Confidence::Candidate),
                Res::Candidate {
                    kind,
                    narrowed: None,
                } => (
                    self.candidate_defs(*kind, fi.slice(r.span), me.file)
                        .into_iter()
                        .take(20)
                        .collect(),
                    Confidence::Candidate,
                ),
                _ => continue,
            };
            for d in defs {
                if self
                    .file(d.file)
                    .is_some_and(|f| f.defs[d.idx as usize].kind == DefKind::Fn)
                {
                    let e = groups.entry(d).or_insert((Vec::new(), conf));
                    e.0.push(r.span);
                    if conf == Confidence::Exact {
                        e.1 = Confidence::Exact;
                    }
                }
            }
        }
        let mut out: Vec<CallEdgeData> = groups
            .into_iter()
            .filter_map(|(callee, (mut sites, conf))| {
                let item = self.call_item(callee, conf)?;
                sites.sort_by_key(|s| s.start);
                sites.dedup();
                Some(CallEdgeData {
                    item,
                    call_sites: sites,
                    confidence: conf,
                })
            })
            .collect();
        out.sort_by(|a, b| {
            (&a.item.path, a.item.selection.start).cmp(&(&b.item.path, b.item.selection.start))
        });
        out
    }

    /// The definition whose name is at `offset` in `path`, for tools that start from a position.
    pub fn def_at(&self, path: &Path, offset: u32) -> Option<DefId> {
        let t = self.targets_at(path, offset)?;
        t.defs.first().copied()
    }
}

fn container_name(fi: &FileIndex, parent: u32) -> Option<String> {
    let p = fi.defs.get(parent as usize)?;
    match p.kind {
        DefKind::Impl => {
            let head = collapse(fi.slice(p.sig));
            Some(head)
        }
        _ if parent == 0 => None,
        _ => {
            let n = fi.slice(p.name);
            if n.is_empty() {
                None
            } else {
                Some(n.to_owned())
            }
        }
    }
}

fn collapse_keep_lines(s: &str) -> String {
    // Keep the author's line breaks but drop leading indentation common to all lines.
    let lines: Vec<&str> = s.lines().collect();
    let indent = lines
        .iter()
        .skip(1)
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let mut out = String::new();
    for (i, l) in lines.iter().enumerate() {
        if i > 0 {
            out.push('\n');
            out.push_str(
                l.get(indent.min(l.len() - l.trim_start().len())..)
                    .unwrap_or(l),
            );
        } else {
            out.push_str(l);
        }
    }
    out
}

/// The `///` lines directly above `start`.
pub fn doc_comment(text: &str, start: u32) -> String {
    let before = &text[..(start as usize).min(text.len())];
    let mut lines: Vec<&str> = Vec::new();
    for l in before
        .lines()
        .rev()
        .skip(if before.ends_with('\n') || before.is_empty() {
            0
        } else {
            1
        })
    {
        let t = l.trim_start();
        if let Some(rest) = t.strip_prefix("///") {
            lines.push(rest.strip_prefix(' ').unwrap_or(rest));
        } else if t.starts_with("#[") {
            continue;
        } else {
            break;
        }
    }
    lines.reverse();
    lines.join("\n")
}

/// Subsequence score: lower is better; `None` when `q` is not a subsequence of `name`.
fn fuzzy_score(q: &[char], name: &[char]) -> Option<u32> {
    if q.is_empty() {
        return Some(10);
    }
    if name == q {
        return Some(0);
    }
    if name.starts_with(q) {
        return Some(1);
    }
    if name.windows(q.len()).any(|w| w == q) {
        return Some(2);
    }
    let mut i = 0;
    let mut gaps = 0u32;
    let mut last: Option<usize> = None;
    for (k, c) in name.iter().enumerate() {
        if i < q.len() && *c == q[i] {
            if let Some(l) = last {
                gaps += (k - l - 1) as u32;
            }
            last = Some(k);
            i += 1;
        }
    }
    if i == q.len() {
        Some(3 + gaps.min(1000))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_ranks() {
        let q: Vec<char> = "rc".chars().collect();
        let a: Vec<char> = "rc".chars().collect();
        let b: Vec<char> = "rcvd".chars().collect();
        let c: Vec<char> = "xrcx".chars().collect();
        let d: Vec<char> = "reach".chars().collect();
        let e: Vec<char> = "abc".chars().collect();
        assert_eq!(fuzzy_score(&q, &a), Some(0));
        assert_eq!(fuzzy_score(&q, &b), Some(1));
        assert_eq!(fuzzy_score(&q, &c), Some(2));
        assert!(fuzzy_score(&q, &d).is_some_and(|s| s >= 3));
        assert_eq!(fuzzy_score(&q, &e), None);
    }

    #[test]
    fn doc_comment_reads_lines_above() {
        let t = "/// one\n/// two\n#[x]\nfn f() {}\n";
        let start = t.find("fn").unwrap() as u32;
        assert_eq!(doc_comment(t, start), "one\ntwo");
        assert_eq!(doc_comment("fn f() {}", 0), "");
    }
}
