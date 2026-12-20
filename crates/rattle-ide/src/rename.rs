//! Why renaming a definition would not be safe. Renaming itself is not done.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rattle_syntax::SyntaxKind;

use crate::antt;
use crate::layout::{Config, NotAnalysedReason};
use crate::model::*;
use crate::resolve::{Confidence, Res};
use crate::snapshot::{index_text, resolve_many, Loaded, Snapshot, SnapshotInput};
use crate::tables::{ns_of, BuildInput, FileRes, Tables};
use crate::words;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MentionPlace {
    /// Inside a macro call, an attribute or a `macro_rules!`.
    TokenTree,
    /// Inside a contract clause or a `ghost` item.
    ContractBody,
    /// In an `.antt` file.
    Antt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockerKind {
    /// A use that is resolved by name only, because it needs the type.
    CandidateReference,
    /// A use of the same name that did not resolve, in a crate that can see the definition.
    UnresolvedSameName,
    /// The name appears as text where names are not resolved.
    TextualMention(MentionPlace),
    /// A file that could hide uses is not analysed.
    FileNotAnalysed(NotAnalysedReason),
    /// A file that could hide uses has syntax errors.
    FileHasSyntaxErrors(usize),
    /// The workspace scan is still running.
    IndexingIncomplete,
    /// A scope with an item-position macro call could define or use the name.
    IncompleteScope,
    /// The definition is not in a workspace root.
    DefinitionOutsideWorkspace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blocker {
    pub kind: BlockerKind,
    pub path: Option<PathBuf>,
    pub span: Option<Span>,
    pub message: String,
}

/// The reasons a rename of `def` would be unsafe. Empty means none was found.
pub fn rename_blockers(snap: &Snapshot, def: DefId) -> Vec<Blocker> {
    let mut out = Vec::new();
    let Some(fi) = snap.file(def.file) else {
        return out;
    };
    let Some(d) = fi.defs.get(def.idx as usize) else {
        return out;
    };
    let Some(def_path) = snap.path(def.file).map(|p| p.to_path_buf()) else {
        return out;
    };
    let name = fi.slice(d.name).to_owned();
    if !snap.indexing_complete {
        out.push(Blocker {
            kind: BlockerKind::IndexingIncomplete,
            path: None,
            span: None,
            message: "the workspace is still being indexed, so uses may be missing".into(),
        });
    }
    if !snap.layout.roots.iter().any(|r| def_path.starts_with(r)) {
        out.push(Blocker {
            kind: BlockerKind::DefinitionOutsideWorkspace,
            path: Some(def_path.clone()),
            span: Some(d.name),
            message: "the definition is outside the workspace roots".into(),
        });
    }
    if name.is_empty() {
        return out;
    }
    let def_crate = snap.crate_of(def.file);
    let sees_def = |f: FileId| match (snap.crate_of(f), def_crate) {
        (Some(a), Some(b)) => snap.tables.crate_sees(a, b),
        _ => f == def.file,
    };
    // Candidate references.
    for r in snap.references_of(&[def], false) {
        if r.confidence == Confidence::Candidate {
            out.push(Blocker {
                kind: BlockerKind::CandidateReference,
                path: Some(r.loc.path.clone()),
                span: Some(r.loc.span),
                message: format!("`{name}` is used here but only by name; the type is not known"),
            });
        }
    }
    let mut affected_crates: HashSet<usize> = HashSet::new();
    for (i, f) in snap.files.iter().enumerate() {
        let (Some(f), Some(fr)) = (f, snap.file_res(FileId(i as u32))) else {
            continue;
        };
        let file = FileId(i as u32);
        if !sees_def(file) {
            continue;
        }
        let Some(path) = snap.path(file) else {
            continue;
        };
        if let Some(c) = snap.crate_of(file) {
            affected_crates.insert(c);
        }
        for (ri, r) in f.refs.iter().enumerate() {
            if f.slice(r.span) == name && matches!(fr.res[ri], Res::Unresolved(_)) {
                out.push(Blocker {
                    kind: BlockerKind::UnresolvedSameName,
                    path: Some(path.to_path_buf()),
                    span: Some(r.span),
                    message: format!("`{name}` is used here but did not resolve"),
                });
            }
        }
        for m in &f.mentions {
            if f.slice(m.span) == name {
                let place = match m.kind {
                    MentionKind::TokenTree => MentionPlace::TokenTree,
                    MentionKind::Contract => MentionPlace::ContractBody,
                };
                out.push(Blocker {
                    kind: BlockerKind::TextualMention(place.clone()),
                    path: Some(path.to_path_buf()),
                    span: Some(m.span),
                    message: match place {
                        MentionPlace::ContractBody => format!("`{name}` is mentioned in a contract, which is not resolved"),
                        _ => format!("`{name}` is mentioned inside a macro or attribute, which is not resolved"),
                    },
                });
            }
        }
        for (si, s) in f.scopes.iter().enumerate() {
            let same_file_derive = file == def.file && s.incomplete_derive;
            if s.incomplete_macro || same_file_derive {
                let _ = si;
                out.push(Blocker {
                    kind: BlockerKind::IncompleteScope,
                    path: Some(path.to_path_buf()),
                    span: Some(Span::new(s.span.start, s.span.start)),
                    message: "an item macro here could define or use the name".into(),
                });
            }
        }
        if !f.errors.is_empty() {
            out.push(Blocker {
                kind: BlockerKind::FileHasSyntaxErrors(f.errors.len()),
                path: Some(path.to_path_buf()),
                span: None,
                message: format!("{} syntax errors; uses may be hidden", f.errors.len()),
            });
        }
    }
    // Files that are not analysed, in the crates that could use the name.
    for s in &snap.skipped {
        let under = snap.tables.crates.iter().enumerate().any(|(ci, c)| {
            !c.standalone
                && s.path.starts_with(&c.pkg_dir)
                && (affected_crates.contains(&ci) || Some(ci) == def_crate)
        });
        if under || s.path == def_path {
            out.push(Blocker {
                kind: BlockerKind::FileNotAnalysed(s.reason.clone()),
                path: Some(s.path.clone()),
                span: None,
                message: format!("not analysed: {}", s.reason),
            });
        }
    }
    if let Some(c) = def_crate {
        for f in antt::crate_antt_files(snap, c) {
            if let Some(text) = antt::read_text(snap, &f) {
                for sp in antt::word_ranges(&text, &name) {
                    out.push(Blocker {
                        kind: BlockerKind::TextualMention(MentionPlace::Antt),
                        path: Some(f.clone()),
                        span: Some(sp),
                        message: format!("`{name}` is mentioned in a spec or proof file"),
                    });
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Renaming: a rename is planned only when every use is known; otherwise it is
// refused with a reason. The plan is then checked by applying it to the texts,
// indexing them again and comparing how every reference resolves.
// ---------------------------------------------------------------------------

/// How many example locations a refusal names.
pub const EXAMPLE_CAP: usize = 3;

/// A place named by a refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    pub path: PathBuf,
    pub span: Span,
    /// 1-based; 0 when the whole file is meant.
    pub line: u32,
    /// `path:line`, with the path relative to its workspace root.
    pub shown: String,
}

/// The distinct reasons a rename is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RefusalKind {
    /// The position is not on a name, or the file is unknown.
    NothingToRename,
    /// A keyword, built-in, `self`, `Self`, `crate`, `super`, a lifetime or an alias.
    NotAName,
    /// A kind of definition that is not renamed (impl, macro, crate root, entry point).
    UnsupportedTarget,
    /// A spelling or a syntax shape that is not handled (raw identifier, odd shorthand).
    UnsupportedForm,
    /// The name is inside a macro call, an attribute or a contract body.
    InsideMacroOrContract,
    /// The name does not resolve to a definition.
    UnresolvedName,
    /// The position stands for more than one definition.
    AmbiguousTarget,
    /// The definition, or a file to edit, is outside the workspace roots.
    OutsideWorkspace,
    IndexingIncomplete,
    /// Files that could use the name are not analysed.
    FilesNotAnalysed,
    /// Files that could use the name have syntax errors.
    SyntaxErrors,
    /// Uses that are matched by name only.
    CandidateUses,
    /// Uses of the same name that did not resolve.
    UnresolvedSameName,
    /// The name appears as text in a macro, attribute, contract or `.antt` file.
    TextualMention,
    /// An item macro could define or use names in a scope that sees the item.
    IncompleteScope,
    InvalidName,
    UnchangedName,
    /// The new name is already defined in the same scope.
    Collision,
    /// The new name would change what some use refers to.
    Capture,
    /// `mod name;`, or a module that holds one.
    FileBackedModule,
    LoneCarriageReturn,
    /// The item takes part in a trait, so the impls would have to change with it.
    TraitMember,
    /// A file to edit is also indexed under another path (a symbolic link).
    AliasedFile,
    /// The edited text does not index as expected.
    VerificationFailed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub kind: RefusalKind,
    /// The cause, one clause without a leading "Rename refused:" or a final period.
    pub cause: String,
    /// Up to [`EXAMPLE_CAP`] places.
    pub sites: Vec<Site>,
    /// How many places there are in all.
    pub total: usize,
}

impl Refusal {
    /// One sentence: `Rename refused: <cause> (e.g. a.rt:3, b.rt:9 and 4 more).`
    pub fn message(&self) -> String {
        let mut s = format!("Rename refused: {}", self.cause);
        if !self.sites.is_empty() {
            let shown: Vec<&str> = self.sites.iter().map(|x| x.shown.as_str()).collect();
            s.push_str(&format!(" (e.g. {}", shown.join(", ")));
            if self.total > self.sites.len() {
                s.push_str(&format!(" and {} more", self.total - self.sites.len()));
            }
            s.push(')');
        }
        s.push('.');
        s
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

/// A place before it is turned into a [`Site`]: file, range and, when the file
/// is not an indexed one, its line.
type RawSite = (PathBuf, Span, Option<u32>);

/// What a position stands on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameTarget {
    pub def: DefId,
    pub file: FileId,
    /// The name token at the position.
    pub span: Span,
    /// The current name, as written.
    pub placeholder: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEditData {
    pub span: Span,
    pub new_text: String,
}

/// The edits of one file: sorted by position, none overlapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEdits {
    pub path: PathBuf,
    pub edits: Vec<TextEditData>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenamePlan {
    pub def: DefId,
    pub old_name: String,
    pub new_name: String,
    /// Sorted by path.
    pub files: Vec<FileEdits>,
}

/// Everything known about a rename before the new name is looked at.
struct Prep {
    def: DefId,
    old: String,
    local: bool,
    /// Uses to rename: file and ref index (the text is the old name).
    uses: Vec<(FileId, u32)>,
    /// Files whose text changes.
    files: Vec<FileId>,
}

fn line_of(text: &str, offset: u32) -> u32 {
    text.as_bytes()
        .get(..offset as usize)
        .map(|b| b.iter().filter(|&&c| c == b'\n').count() as u32 + 1)
        .unwrap_or(1)
}

/// Applies sorted, non-overlapping edits to `text`.
pub fn apply_edits(text: &str, edits: &[TextEditData]) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 16 * edits.len());
    let mut at = 0usize;
    for e in edits {
        let (s, t) = (e.span.start as usize, e.span.end as usize);
        if s < at || t < s || !text.is_char_boundary(s) || !text.is_char_boundary(t) {
            return None;
        }
        out.push_str(text.get(at..s)?);
        out.push_str(&e.new_text);
        at = t;
    }
    out.push_str(text.get(at..)?);
    Some(out)
}

fn has_lone_cr(text: &str) -> bool {
    let b = text.as_bytes();
    b.iter()
        .enumerate()
        .any(|(i, &c)| c == b'\r' && b.get(i + 1) != Some(&b'\n'))
}

/// The syntax kind and range of the token at `offset`; a name that ends at
/// `offset` counts.
fn token_at(text: &str, offset: u32) -> Option<(SyntaxKind, Span)> {
    let off = offset as usize;
    let mut at: Option<(SyntaxKind, Span)> = None;
    let mut before: Option<(SyntaxKind, Span)> = None;
    for t in rattle_syntax::lex(text) {
        let (s, e) = (u32::from(t.range.start()), u32::from(t.range.end()));
        if s as usize > off {
            break;
        }
        if (off as u64) < e as u64 {
            at = Some((t.kind, Span::new(s, e)));
            break;
        }
        if e as usize == off {
            before = Some((t.kind, Span::new(s, e)));
        }
    }
    let name_like =
        |k: SyntaxKind| k == SyntaxKind::IDENT || k == SyntaxKind::LIFETIME || k.is_keyword();
    match (at, before) {
        (Some((k, s)), _) if name_like(k) => Some((k, s)),
        (_, Some((k, s))) if name_like(k) => Some((k, s)),
        (Some(a), _) => Some(a),
        _ => None,
    }
}

/// Whether `name` is a plain identifier that is not a keyword; for a label,
/// a lifetime token.
fn name_problem(name: &str, label: bool) -> Option<String> {
    let toks = rattle_syntax::lex(name);
    let [t] = toks.as_slice() else {
        return Some(format!("`{name}` is not a single identifier"));
    };
    let whole = u32::from(t.range.start()) == 0 && u32::from(t.range.end()) as usize == name.len();
    if t.error.is_some() || !whole {
        return Some(format!("`{name}` is not a valid identifier"));
    }
    if label {
        return if t.kind == SyntaxKind::LIFETIME && name != "'static" && name != "'_" {
            None
        } else {
            Some(format!(
                "`{name}` is not a valid label (a quote and an identifier)"
            ))
        };
    }
    if t.kind.is_keyword() {
        return Some(format!("`{name}` is a keyword or reserved word"));
    }
    if t.kind != SyntaxKind::IDENT || name.starts_with("r#") {
        return Some(format!("`{name}` is not a valid identifier"));
    }
    None
}

impl Snapshot {
    // ---- refusals ----

    fn rel_path(&self, p: &Path) -> String {
        let mut best: Option<&Path> = None;
        for r in &self.layout.roots {
            if p.starts_with(r) && best.is_none_or(|b| r.as_os_str().len() > b.as_os_str().len()) {
                best = Some(r.as_path());
            }
        }
        match best.and_then(|r| p.strip_prefix(r).ok()) {
            Some(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
            _ => p.display().to_string(),
        }
    }

    fn site(&self, path: &Path, span: Span, line: Option<u32>) -> Site {
        let line = line.unwrap_or_else(|| {
            let text = self
                .id_of(path)
                .and_then(|f| self.file(f))
                .map(|f| f.text.clone())
                .or_else(|| self.other_text.get(path).cloned());
            text.map(|t| line_of(&t, span.start)).unwrap_or(1)
        });
        let rel = self.rel_path(path);
        let shown = if line == 0 {
            rel
        } else {
            format!("{rel}:{line}")
        };
        Site {
            path: path.to_path_buf(),
            span,
            line,
            shown,
        }
    }

    fn refusal(
        &self,
        kind: RefusalKind,
        cause: impl Into<String>,
        mut raw: Vec<RawSite>,
    ) -> Refusal {
        raw.sort_by(|a, b| (&a.0, a.1.start, a.1.end).cmp(&(&b.0, b.1.start, b.1.end)));
        raw.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        let total = raw.len();
        let sites = raw
            .iter()
            .take(EXAMPLE_CAP)
            .map(|(p, s, l)| self.site(p, *s, *l))
            .collect();
        Refusal {
            kind,
            cause: cause.into(),
            sites,
            total,
        }
    }

    fn refuse(&self, kind: RefusalKind, cause: impl Into<String>) -> Refusal {
        Refusal {
            kind,
            cause: cause.into(),
            sites: Vec::new(),
            total: 0,
        }
    }

    fn raw(&self, file: FileId, span: Span) -> Option<RawSite> {
        Some((self.path(file)?.to_path_buf(), span, None))
    }

    fn in_workspace(&self, p: &Path) -> bool {
        self.layout.roots.iter().any(|r| p.starts_with(r))
    }

    // ---- the position ----

    /// What the name at `offset` in `path` stands for, if it is one definition.
    pub fn rename_target(&self, path: &Path, offset: u32) -> Result<RenameTarget, Refusal> {
        let Some(file) = self.id_of(path) else {
            return Err(self.refuse(
                RefusalKind::NothingToRename,
                "the file is not part of the workspace",
            ));
        };
        let (Some(fi), Some(fr)) = (self.file(file), self.file_res(file)) else {
            return Err(self.refusal(
                RefusalKind::FilesNotAnalysed,
                "the file is not analysed",
                vec![(path.to_path_buf(), Span::default(), Some(0))],
            ));
        };
        let Some((kind, span)) = token_at(&fi.text, offset) else {
            return Err(self.refuse(
                RefusalKind::NothingToRename,
                "there is no name at this position",
            ));
        };
        let text = fi.slice(span).to_owned();
        if kind.is_keyword() {
            return Err(self.refuse(
                RefusalKind::NotAName,
                format!("`{text}` is a keyword or reserved word"),
            ));
        }
        if kind != SyntaxKind::IDENT && kind != SyntaxKind::LIFETIME {
            return Err(self.refuse(
                RefusalKind::NothingToRename,
                "there is no name at this position",
            ));
        }
        if text.starts_with("r#") {
            return Err(self.refuse(
                RefusalKind::UnsupportedForm,
                "raw identifiers are not renamed",
            ));
        }
        if let Some(m) = fi.mentions.iter().find(|m| m.span.encloses(span)) {
            let what = match m.kind {
                MentionKind::TokenTree => "a macro call, macro definition or attribute",
                MentionKind::Contract => "a contract body",
            };
            return Err(self.refusal(
                RefusalKind::InsideMacroOrContract,
                format!("`{text}` is inside {what}, where names are not resolved"),
                self.raw(file, span).into_iter().collect(),
            ));
        }
        if fi.imports.iter().any(|i| i.alias == Some(span)) {
            return Err(self.refuse(RefusalKind::NotAName, format!("`{text}` is an alias introduced by `use ... as`; rename the definition instead")));
        }
        let mut defs: Vec<DefId> = Vec::new();
        let mut problem: Option<Refusal> = None;
        for (i, d) in fi.defs.iter().enumerate() {
            if d.name == span && !d.name.is_empty() {
                defs.push(DefId {
                    file,
                    idx: i as u32,
                });
            }
        }
        for ri in fi.refs_at(span.start) {
            let r = &fi.refs[ri as usize];
            if r.span != span {
                continue;
            }
            match &fr.res[ri as usize] {
                Res::Exact(d) => defs.push(*d),
                Res::ExactMany(_) => {
                    problem = Some(self.refusal(
                        RefusalKind::AmbiguousTarget,
                        format!("`{text}` names more than one definition here"),
                        self.raw(file, span).into_iter().collect(),
                    ));
                }
                Res::Candidate { .. } => {
                    problem = Some(self.refusal(
                        RefusalKind::CandidateUses,
                        format!("`{text}` is matched by name only here, because the type it is used on is not known"),
                        self.raw(file, span).into_iter().collect(),
                    ));
                }
                Res::Unresolved(c) => {
                    problem = Some(self.refusal(
                        RefusalKind::UnresolvedName,
                        if *c == crate::resolve::Cause::Builtin {
                            format!("`{text}` is a built-in name")
                        } else {
                            format!("`{text}` does not resolve to a definition in the workspace ({c:?})")
                        },
                        self.raw(file, span).into_iter().collect(),
                    ));
                }
                Res::Skipped => {}
            }
        }
        if let Some(p) = problem {
            return Err(p);
        }
        defs.sort();
        defs.dedup();
        match defs.as_slice() {
            [] => {
                if text == "'static" {
                    return Err(self.refuse(RefusalKind::NotAName, "`'static` is not a renameable name"));
                }
                Err(self.refusal(
                    RefusalKind::UnresolvedName,
                    format!("`{text}` does not resolve to a definition"),
                    self.raw(file, span).into_iter().collect(),
                ))
            }
            [def] => {
                let def_name = self.file(def.file).map(|f| f.def_name(def.idx).to_owned()).unwrap_or_default();
                if def_name != text && !def_name.is_empty() {
                    return Err(self.refuse(
                        RefusalKind::NotAName,
                        format!("`{text}` is another name for `{def_name}` (introduced by `use ... as`); rename the definition instead"),
                    ));
                }
                Ok(RenameTarget { def: *def, file, span, placeholder: text })
            }
            _ => Err(self.refusal(
                RefusalKind::AmbiguousTarget,
                format!("`{text}` is both a field and a binding here (a shorthand); place the cursor on another use"),
                self.raw(file, span).into_iter().collect(),
            )),
        }
    }

    /// Checks that the name at `offset` can be renamed to something; the new name is not known yet.
    pub fn prepare_rename(&self, path: &Path, offset: u32) -> Result<RenameTarget, Refusal> {
        let t = self.rename_target(path, offset)?;
        self.prepare_def(t.def)?;
        Ok(t)
    }

    /// Plans renaming the name at `offset` in `path` to `new_name`.
    pub fn plan_rename(
        &self,
        path: &Path,
        offset: u32,
        new_name: &str,
        cfg: &Config,
    ) -> Result<RenamePlan, Refusal> {
        let t = self.rename_target(path, offset)?;
        self.plan_rename_def(t.def, new_name, cfg)
    }

    /// Plans renaming a definition.
    pub fn plan_rename_def(
        &self,
        def: DefId,
        new_name: &str,
        cfg: &Config,
    ) -> Result<RenamePlan, Refusal> {
        let prep = self.prepare_def(def)?;
        if !prep.local {
            self.check_aliases(&prep)?;
        }
        let new = self.check_new_name(&prep, new_name)?;
        if !prep.local {
            self.check_unparsed(&new, true)?;
        }
        let plan = self.build_edits(&prep, &new)?;
        self.verify(&prep, &plan, cfg)?;
        Ok(plan)
    }

    /// Refuses when a file to edit is also indexed under another path (a symbolic
    /// link): the other path has its own definitions, so uses seen through it are
    /// not tied to this one and the same file would be edited twice.
    fn check_aliases(&self, prep: &Prep) -> Result<(), Refusal> {
        if self.layout.symlinks.is_empty() {
            return Ok(());
        }
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let mut groups: HashMap<PathBuf, Vec<FileId>> = HashMap::new();
        for (i, p) in self.table.paths.iter().enumerate() {
            let id = FileId(i as u32);
            if self.file(id).is_some() {
                groups.entry(canon(p)).or_default().push(id);
            }
        }
        let mut sites: Vec<RawSite> = Vec::new();
        for &f in &prep.files {
            let Some(p) = self.path(f) else { continue };
            if let Some(g) = groups.get(&canon(p)) {
                if g.len() > 1 {
                    sites.extend(
                        g.iter()
                            .filter_map(|&o| self.path(o))
                            .map(|q| (q.to_path_buf(), Span::default(), Some(0))),
                    );
                }
            }
        }
        if sites.is_empty() {
            return Ok(());
        }
        Err(self.refusal(
            RefusalKind::AliasedFile,
            format!("`{}` is used in a file that is indexed under more than one path (a symbolic link), so uses through the other path could be missed or the file edited twice", prep.old),
            sites,
        ))
    }

    // ---- the definition ----

    fn prepare_def(&self, def: DefId) -> Result<Prep, Refusal> {
        let (Some(fi), Some(path)) = (self.file(def.file), self.path(def.file)) else {
            return Err(self.refuse(
                RefusalKind::NothingToRename,
                "the definition is not in an analysed file",
            ));
        };
        let Some(d) = fi.defs.get(def.idx as usize) else {
            return Err(self.refuse(RefusalKind::NothingToRename, "the definition is unknown"));
        };
        let old = fi.slice(d.name).to_owned();
        let here = || self.raw(def.file, d.name).into_iter().collect::<Vec<_>>();
        if d.has(flags::FILE_ROOT) {
            return Err(self.refuse(
                RefusalKind::UnsupportedTarget,
                "a crate or file root takes its name from BUILD.bazel or the file system",
            ));
        }
        if d.name.is_empty() || old.is_empty() {
            return Err(self.refuse(RefusalKind::UnsupportedTarget, "the definition has no name"));
        }
        if old.starts_with("r#") {
            return Err(self.refuse(
                RefusalKind::UnsupportedForm,
                "raw identifiers are not renamed",
            ));
        }
        if !self.in_workspace(path) {
            return Err(self.refusal(
                RefusalKind::OutsideWorkspace,
                format!("`{old}` is defined outside the workspace roots"),
                here(),
            ));
        }
        match d.kind {
            DefKind::Impl | DefKind::Macro | DefKind::Ghost | DefKind::ExternCrate => {
                return Err(self.refusal(
                    RefusalKind::UnsupportedTarget,
                    format!("`{old}` is a {:?} definition, which is not renamed", d.kind)
                        .to_lowercase(),
                    here(),
                ));
            }
            DefKind::Param if old == "self" => {
                return Err(self.refuse(RefusalKind::NotAName, "`self` is a keyword"));
            }
            DefKind::Module => {
                if d.has(flags::OUT_OF_LINE) {
                    return Err(self.refusal(
                        RefusalKind::FileBackedModule,
                        "file-backed module rename not supported",
                        here(),
                    ));
                }
                let nested: Vec<RawSite> = fi
                    .defs
                    .iter()
                    .enumerate()
                    .filter(|(_, x)| x.kind == DefKind::Module && x.has(flags::OUT_OF_LINE))
                    .filter(|(i, _)| {
                        let mut p = fi.defs[*i].parent;
                        let mut guard = 0;
                        while p != NONE && guard < 512 {
                            if p == def.idx {
                                return true;
                            }
                            p = fi.defs.get(p as usize).map(|x| x.parent).unwrap_or(NONE);
                            guard += 1;
                        }
                        false
                    })
                    .filter_map(|(_, x)| self.raw(def.file, x.name))
                    .collect();
                if !nested.is_empty() {
                    return Err(self.refusal(
                        RefusalKind::FileBackedModule,
                        format!("module `{old}` holds file-backed modules whose paths follow its name; file-backed module rename not supported"),
                        nested,
                    ));
                }
            }
            DefKind::Fn
                if old == "main"
                    && d.parent == 0
                    && self
                        .crate_of(def.file)
                        .and_then(|c| self.tables.crates.get(c))
                        .is_some_and(|c| c.root_file == Some(def.file)) =>
            {
                return Err(self.refusal(
                    RefusalKind::UnsupportedTarget,
                    "`main` is the entry point of the crate",
                    here(),
                ));
            }
            _ => {}
        }
        if d.kind.is_local() {
            self.prepare_local(def, fi, d, old)
        } else {
            self.prepare_item(def, fi, d, old)
        }
    }

    fn lone_cr_and_roots(&self, prep: &Prep) -> Result<(), Refusal> {
        for &f in &prep.files {
            let (Some(fi), Some(p)) = (self.file(f), self.path(f)) else {
                continue;
            };
            if !self.in_workspace(p) {
                return Err(self.refusal(
                    RefusalKind::OutsideWorkspace,
                    "the rename would edit a file outside the workspace roots",
                    vec![(p.to_path_buf(), Span::default(), Some(0))],
                ));
            }
            if has_lone_cr(&fi.text) {
                return Err(self.refusal(
                    RefusalKind::LoneCarriageReturn,
                    "a file has a lone carriage return as a line ending",
                    vec![(p.to_path_buf(), Span::default(), Some(0))],
                ));
            }
        }
        Ok(())
    }

    fn prepare_local(
        &self,
        def: DefId,
        fi: &FileIndex,
        d: &Def,
        old: String,
    ) -> Result<Prep, Refusal> {
        let file = def.file;
        let region = match fi.defs.get(d.parent as usize) {
            Some(p) if d.parent != 0 => p.range,
            _ => Span::new(0, fi.text.len() as u32),
        };
        let touches = |s: Span| s.start <= region.end && region.start <= s.end;
        let errs: Vec<RawSite> = fi
            .errors
            .iter()
            .filter(|(s, _)| touches(*s))
            .filter_map(|(s, _)| self.raw(file, *s))
            .collect();
        if !errs.is_empty() {
            return Err(self.refusal(
                RefusalKind::SyntaxErrors,
                format!("the function around `{old}` has syntax errors, so uses may be hidden"),
                errs,
            ));
        }
        let kinds = |k: MentionKind| match k {
            MentionKind::TokenTree => "a macro call or attribute",
            MentionKind::Contract => "a contract body",
        };
        if let Some(m) = fi
            .mentions
            .iter()
            .find(|m| region.encloses(m.span) && fi.slice(m.span) == old)
        {
            return Err(self.refusal(
                RefusalKind::TextualMention,
                format!(
                    "`{old}` is mentioned inside {}, where names are not resolved",
                    kinds(m.kind)
                ),
                fi.mentions
                    .iter()
                    .filter(|m| region.encloses(m.span) && fi.slice(m.span) == old)
                    .filter_map(|m| self.raw(file, m.span))
                    .collect(),
            ));
        }
        if d.kind == DefKind::Label {
            // A label named inside a macro call is not a reference the index sees.
            let known: HashSet<Span> = fi
                .defs
                .iter()
                .filter(|x| x.kind == DefKind::Label)
                .map(|x| x.name)
                .chain(
                    fi.refs
                        .iter()
                        .filter(|r| r.kind == RefKind::Label)
                        .map(|r| r.span),
                )
                .collect();
            let region_text = fi
                .text
                .get(region.start as usize..region.end as usize)
                .unwrap_or("");
            let stray: Vec<RawSite> = rattle_syntax::lex(region_text)
                .into_iter()
                .filter(|t| t.kind == SyntaxKind::LIFETIME)
                .map(|t| {
                    Span::new(
                        region.start + u32::from(t.range.start()),
                        region.start + u32::from(t.range.end()),
                    )
                })
                .filter(|sp| fi.slice(*sp) == old && !known.contains(sp))
                .filter_map(|sp| self.raw(file, sp))
                .collect();
            if !stray.is_empty() {
                return Err(self.refusal(RefusalKind::TextualMention, format!("`{old}` is also written where it is not resolved (a macro call or a lifetime)"), stray));
            }
        }
        let mut uses = Vec::new();
        if let Some(fr) = self.file_res(file) {
            for &ri in fr.by_target.get(&def).map(Vec::as_slice).unwrap_or(&[]) {
                if fi.slice(fi.refs[ri as usize].span) == old {
                    uses.push((file, ri));
                }
            }
        }
        uses.sort();
        let prep = Prep {
            def,
            old,
            local: true,
            uses,
            files: vec![file],
        };
        self.lone_cr_and_roots(&prep)?;
        Ok(prep)
    }

    fn prepare_item(
        &self,
        def: DefId,
        fi: &FileIndex,
        d: &Def,
        old: String,
    ) -> Result<Prep, Refusal> {
        if !self.indexing_complete {
            return Err(self.refuse(
                RefusalKind::IndexingIncomplete,
                "the workspace is still being indexed, so uses may be missing",
            ));
        }
        // A lowercase name in a pattern is indexed as a new binding, so uses of these kinds cannot be found.
        let pattern_kind = matches!(d.kind, DefKind::Const | DefKind::Static | DefKind::Variant)
            || (d.kind == DefKind::Struct && d.has(flags::VALUE_CTOR));
        if pattern_kind && !old.chars().next().is_some_and(char::is_uppercase) {
            return Err(self.refusal(
                RefusalKind::UnsupportedForm,
                format!("`{old}` does not start with an uppercase letter, so its uses in patterns cannot be told from new bindings"),
                self.raw(def.file, d.name).into_iter().collect(),
            ));
        }
        // Files read as text: not analysed, with syntax errors, specs. They block only when they could mention the name.
        self.check_unparsed_skipped(&old, false)?;
        self.check_unparsed_errors(&old, false)?;
        let seeing: Vec<FileId> = (0..self.files.len() as u32)
            .map(FileId)
            .filter(|&f| self.file(f).is_some())
            .collect();
        // Trait and impl members must change together.
        if d.has(flags::MEMBER) {
            let parent = fi.defs.get(d.parent as usize);
            let is_assoc = matches!(
                d.kind,
                DefKind::Fn | DefKind::Const | DefKind::TypeAlias | DefKind::Static
            );
            if is_assoc {
                if let Some(p) = parent {
                    if p.kind == DefKind::Impl
                        && fi
                            .impls
                            .iter()
                            .any(|im| im.def == d.parent && im.trait_path != NONE)
                    {
                        return Err(self.refusal(
                            RefusalKind::TraitMember,
                            format!(
                                "`{old}` implements a trait item, so it must keep the trait's name"
                            ),
                            self.raw(def.file, d.name).into_iter().collect(),
                        ));
                    }
                    if p.kind == DefKind::Trait {
                        let mut impls: Vec<RawSite> = Vec::new();
                        for o in self
                            .tables
                            .members_by_name
                            .get(old.as_str())
                            .map(Vec::as_slice)
                            .unwrap_or(&[])
                        {
                            if *o == def {
                                continue;
                            }
                            let Some(of) = self.file(o.file) else {
                                continue;
                            };
                            let od = &of.defs[o.idx as usize];
                            let in_trait_impl = of
                                .defs
                                .get(od.parent as usize)
                                .is_some_and(|x| x.kind == DefKind::Impl)
                                && of
                                    .impls
                                    .iter()
                                    .any(|im| im.def == od.parent && im.trait_path != NONE);
                            if in_trait_impl {
                                impls.extend(self.raw(o.file, od.name));
                            }
                        }
                        if !impls.is_empty() {
                            return Err(self.refusal(RefusalKind::TraitMember, format!("trait item `{old}` is also defined in impls, which would have to change with it"), impls));
                        }
                    }
                }
            }
        }
        // Uses.
        let mut uses: Vec<(FileId, u32)> = Vec::new();
        let mut ambiguous: Vec<RawSite> = Vec::new();
        for &f in &seeing {
            let (Some(file), Some(fr)) = (self.file(f), self.file_res(f)) else {
                continue;
            };
            let Some(list) = fr.by_target.get(&def) else {
                continue;
            };
            for &ri in list {
                let r = &file.refs[ri as usize];
                if matches!(fr.res[ri as usize], Res::ExactMany(_)) {
                    ambiguous.extend(self.raw(f, r.span));
                } else if file.slice(r.span) == old {
                    uses.push((f, ri));
                }
            }
        }
        if !ambiguous.is_empty() {
            return Err(self.refusal(
                RefusalKind::AmbiguousTarget,
                format!("`{old}` is used where it stands for more than one definition"),
                ambiguous,
            ));
        }
        uses.sort();
        // Uses that are matched by name only.
        let mut cands: Vec<RawSite> = self
            .references_of(&[def], false)
            .into_iter()
            .filter(|r| r.confidence == Confidence::Candidate)
            .map(|r| (r.loc.path, r.loc.span, None))
            .collect();
        if d.has(flags::MEMBER) {
            for (i, fr) in self.res.iter().enumerate() {
                let (Some(fr), Some(file)) = (fr, &self.files[i]) else {
                    continue;
                };
                let Some(p) = self.path(FileId(i as u32)) else {
                    continue;
                };
                if let Some(v) = fr.by_cand_name.get(old.as_str()) {
                    cands.extend(
                        v.iter()
                            .map(|&r| (p.to_path_buf(), file.refs[r as usize].span, None)),
                    );
                }
                for (t, v) in &fr.by_cand_target {
                    if self
                        .file(t.file)
                        .is_some_and(|tf| tf.def_name(t.idx) == old)
                    {
                        cands.extend(
                            v.iter()
                                .map(|&r| (p.to_path_buf(), file.refs[r as usize].span, None)),
                        );
                    }
                }
            }
        }
        if !cands.is_empty() {
            return Err(self.refusal(
                RefusalKind::CandidateUses,
                format!("`{old}` is used by name only in places where the type is not known, so the uses cannot be told apart"),
                cands,
            ));
        }
        // Uses of the same name that did not resolve.
        let want: &[RefKind] = match d.kind {
            DefKind::Field => &[RefKind::RecordField],
            _ => &[RefKind::Path, RefKind::IdentPat],
        };
        let mut unresolved: Vec<RawSite> = Vec::new();
        for &f in &seeing {
            let (Some(file), Some(fr)) = (self.file(f), self.file_res(f)) else {
                continue;
            };
            for (ri, r) in file.refs.iter().enumerate() {
                if let Res::Unresolved(c) = &fr.res[ri] {
                    if *c != crate::resolve::Cause::Builtin
                        && want.contains(&r.kind)
                        && file.slice(r.span) == old
                    {
                        unresolved.extend(self.raw(f, r.span));
                    }
                }
            }
        }
        if !unresolved.is_empty() {
            return Err(self.refusal(RefusalKind::UnresolvedSameName, format!("`{old}` is used in places where it did not resolve, so they may be uses of this definition"), unresolved));
        }
        // Scopes with item macros, and derives that could use field and variant names.
        let mut scopes: Vec<(FileId, u32)> = Vec::new();
        let chain = |f: FileId, mut s: u32, out: &mut Vec<(FileId, u32)>| {
            let Some(file) = self.file(f) else { return };
            let mut guard = 0;
            while let Some(sc) = file.scopes.get(s as usize) {
                out.push((f, s));
                if sc.kind == ScopeKind::Module || sc.parent == NONE || guard > 64 {
                    break;
                }
                s = sc.parent;
                guard += 1;
            }
        };
        chain(def.file, d.scope, &mut scopes);
        for &(f, ri) in &uses {
            if let Some(file) = self.file(f) {
                chain(f, file.refs[ri as usize].scope, &mut scopes);
            }
        }
        scopes.sort();
        scopes.dedup();
        let mut incomplete: Vec<RawSite> = Vec::new();
        for (f, s) in scopes {
            if let Some(sc) = self.file(f).and_then(|x| x.scopes.get(s as usize)) {
                if sc.incomplete_macro {
                    incomplete.extend(self.raw(f, Span::new(sc.span.start, sc.span.start)));
                }
            }
        }
        if matches!(d.kind, DefKind::Field | DefKind::Variant) {
            let mut p = d.parent;
            let mut guard = 0;
            while let Some(pd) = fi.defs.get(p as usize) {
                if pd.has(flags::HAS_DERIVE) {
                    incomplete.extend(self.raw(def.file, pd.name));
                    break;
                }
                if p == 0 || guard > 8 {
                    break;
                }
                p = pd.parent;
                guard += 1;
            }
        }
        if !incomplete.is_empty() {
            return Err(self.refusal(
                RefusalKind::IncompleteScope,
                "an item macro or derive in a scope that sees this item could define or use names",
                incomplete,
            ));
        }
        // Text in macros, attributes and contracts.
        let mut mentions: Vec<RawSite> = Vec::new();
        let mut any_contract = false;
        for &f in &seeing {
            let Some(file) = self.file(f) else { continue };
            for m in &file.mentions {
                if file.slice(m.span) == old {
                    any_contract |= m.kind == MentionKind::Contract;
                    mentions.extend(self.raw(f, m.span));
                }
            }
        }
        if !mentions.is_empty() {
            let what = if any_contract {
                "a macro, attribute or contract"
            } else {
                "a macro or attribute"
            };
            return Err(self.refusal(
                RefusalKind::TextualMention,
                format!("`{old}` is mentioned inside {what}, where names are not resolved"),
                mentions,
            ));
        }
        self.check_unparsed_antt(&old, false)?;
        let mut files: Vec<FileId> = uses.iter().map(|u| u.0).collect();
        files.push(def.file);
        files.sort();
        files.dedup();
        let prep = Prep {
            def,
            old,
            local: false,
            uses,
            files,
        };
        self.lone_cr_and_roots(&prep)?;
        Ok(prep)
    }

    /// The files that are not analysed and could mention `name`: those whose
    /// words include it, and those that cannot be scanned at all.
    fn skipped_mentioning(&self, name: &str) -> Vec<RawSite> {
        let mut out: Vec<RawSite> = Vec::new();
        for sk in &self.skipped {
            let site = (sk.path.clone(), Span::default(), Some(0));
            if matches!(sk.reason, NotAnalysedReason::DepthCap) {
                // A directory that was not entered: nothing in it was read.
                out.push(site);
                continue;
            }
            // An open buffer is read from memory, any other file from disk.
            let mentions = match self.other_text.get(&sk.path) {
                Some(t) => words::has_word(t, name),
                None => match words::file_words(&sk.path) {
                    Ok(set) => set.contains(name),
                    Err(_) => true,
                },
            };
            if mentions {
                out.push(site);
            }
        }
        out
    }

    /// Refuses when a file that is not analysed could mention `name`. `new` says which name it is, for the message.
    fn check_unparsed_skipped(&self, name: &str, new: bool) -> Result<(), Refusal> {
        let blocking = self.skipped_mentioning(name);
        if blocking.is_empty() {
            return Ok(());
        }
        let what = if new { "the new name " } else { "" };
        Err(self.refusal(
            RefusalKind::FilesNotAnalysed,
            format!("files that are not analysed could use {what}`{name}`"),
            blocking,
        ))
    }

    /// Refuses when an analysed file with syntax errors mentions `name`.
    fn check_unparsed_errors(&self, name: &str, new: bool) -> Result<(), Refusal> {
        let mut errs: Vec<RawSite> = Vec::new();
        for i in 0..self.files.len() {
            let f = FileId(i as u32);
            if let Some(file) = self.file(f) {
                if let Some((span, _)) = file.errors.first() {
                    if words::has_word(&file.text, name) {
                        errs.extend(self.raw(f, *span));
                    }
                }
            }
        }
        if errs.is_empty() {
            return Ok(());
        }
        let what = if new { "the new name " } else { "" };
        Err(self.refusal(
            RefusalKind::SyntaxErrors,
            format!("files with syntax errors could use {what}`{name}`"),
            errs,
        ))
    }

    /// Refuses when a `.antt` file of the workspace mentions `name` as a word, or cannot be read.
    fn check_unparsed_antt(&self, name: &str, new: bool) -> Result<(), Refusal> {
        let found = self.antt_mentions(name);
        if found.is_empty() {
            return Ok(());
        }
        let what = if new { "the new name " } else { "" };
        Err(self.refusal(
            RefusalKind::TextualMention,
            format!("{what}`{name}` is mentioned in a spec or proof file (.antt), which is not resolved"),
            found,
        ))
    }

    /// The checks on text that is not parsed, for one name.
    fn check_unparsed(&self, name: &str, new: bool) -> Result<(), Refusal> {
        self.check_unparsed_skipped(name, new)?;
        self.check_unparsed_errors(name, new)?;
        self.check_unparsed_antt(name, new)
    }

    /// Whole-word mentions of `name` in the `.antt` files of the workspace.
    fn antt_mentions(&self, name: &str) -> Vec<RawSite> {
        let mut paths: Vec<PathBuf> = self.layout.antt_files.clone();
        for p in self.other_text.keys() {
            if p.extension().is_some_and(|e| e == "antt") && !paths.contains(p) {
                paths.push(p.clone());
            }
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let found: std::sync::Mutex<Vec<RawSite>> = std::sync::Mutex::new(Vec::new());
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(16);
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(p) = paths.get(i) else { break };
                    let mut local: Vec<RawSite> = Vec::new();
                    // The cached word set rules out most files; the rest are read for the exact places.
                    let may_mention = self.other_text.contains_key(p)
                        || words::file_words(p)
                            .map(|set| set.contains(name))
                            .unwrap_or(true);
                    if may_mention {
                        match antt::read_text(self, p) {
                            Some(text) => {
                                for sp in antt::word_ranges(&text, name) {
                                    local.push((p.clone(), sp, Some(line_of(&text, sp.start))));
                                }
                            }
                            // A file that cannot be read may mention the name.
                            None => local.push((p.clone(), Span::default(), Some(0))),
                        }
                    }
                    if !local.is_empty() {
                        if let Ok(mut g) = found.lock() {
                            g.extend(local);
                        }
                    }
                });
            }
        });
        found.into_inner().unwrap_or_default()
    }

    // ---- the new name ----

    fn check_new_name(&self, prep: &Prep, new_name: &str) -> Result<String, Refusal> {
        let Some(fi) = self.file(prep.def.file) else {
            return Err(self.refuse(RefusalKind::NothingToRename, "the definition is gone"));
        };
        let d = &fi.defs[prep.def.idx as usize];
        let label = d.kind == DefKind::Label;
        let mut new = new_name.to_owned();
        if label && !new.starts_with('\'') && !new.is_empty() {
            new.insert(0, '\'');
        }
        if let Some(why) = name_problem(&new, label) {
            return Err(self.refuse(RefusalKind::InvalidName, why));
        }
        if new == prep.old {
            return Err(self.refuse(
                RefusalKind::UnchangedName,
                format!("the new name is the same as the old one, `{}`", prep.old),
            ));
        }
        if matches!(d.kind, DefKind::Local | DefKind::Param)
            && new.chars().next().is_some_and(char::is_uppercase)
        {
            return Err(self.refuse(RefusalKind::InvalidName, format!("`{new}` starts with an uppercase letter, which makes a pattern name a constant or variant")));
        }
        if prep.local {
            // The new name in a macro or contract of this function could be captured by the binding.
            let region = match fi.defs.get(d.parent as usize) {
                Some(p) if d.parent != 0 => p.range,
                _ => Span::new(0, fi.text.len() as u32),
            };
            let clash: Vec<RawSite> = fi
                .mentions
                .iter()
                .filter(|m| region.encloses(m.span) && fi.slice(m.span) == new)
                .filter_map(|m| self.raw(prep.def.file, m.span))
                .collect();
            if !clash.is_empty() {
                return Err(self.refusal(RefusalKind::Capture, format!("`{new}` is already mentioned inside a macro or contract of this function, where it cannot be resolved"), clash));
            }
            // Another binding of the same declaration (a parameter list or a pattern) with that name.
            let mut dup: Vec<RawSite> = Vec::new();
            for c in fi.children(d.parent) {
                let cd = &fi.defs[c as usize];
                if c != prep.def.idx && cd.kind == d.kind && fi.def_name(c) == new {
                    let (a, b) = if cd.name.start < d.name.start {
                        (cd.name.end, d.name.start)
                    } else {
                        (d.name.end, cd.name.start)
                    };
                    let between = fi.text.get(a as usize..b as usize).unwrap_or(";");
                    if !between.contains([';', '{', '}']) {
                        dup.extend(self.raw(prep.def.file, cd.name));
                    }
                }
            }
            if !dup.is_empty() {
                return Err(self.refusal(
                    RefusalKind::Collision,
                    format!("`{new}` is already bound in the same parameter list or pattern"),
                    dup,
                ));
            }
            // A constant, static or variant of that name would turn a pattern binding into a match.
            if matches!(d.kind, DefKind::Local | DefKind::Param) {
                let found = self
                    .ctx()
                    .lookup_lexical(prep.def.file, d.scope, &new, ns::VALUES);
                let hit: Vec<RawSite> = found
                    .into_iter()
                    .filter(|x| {
                        self.file(x.file)
                            .and_then(|f| f.defs.get(x.idx as usize))
                            .is_some_and(|x| {
                                matches!(
                                    x.kind,
                                    DefKind::Const | DefKind::Static | DefKind::Variant
                                ) || (x.kind == DefKind::Struct && x.has(flags::VALUE_CTOR))
                            })
                    })
                    .filter_map(|x| self.def_loc(x).map(|l| (l.path, l.span, None)))
                    .collect();
                if !hit.is_empty() {
                    return Err(self.refusal(RefusalKind::Capture, format!("`{new}` names a constant or variant there, so a pattern binding with that name would match it"), hit));
                }
            }
            return Ok(new);
        }
        let clash = self.collisions(prep, d, &new);
        if !clash.is_empty() {
            return Err(self.refusal(
                RefusalKind::Collision,
                format!("`{new}` is already defined in the same scope"),
                clash,
            ));
        }
        Ok(new)
    }

    fn collisions(&self, prep: &Prep, d: &Def, new: &str) -> Vec<RawSite> {
        let def = prep.def;
        let Some(fi) = self.file(def.file) else {
            return Vec::new();
        };
        let mut out: Vec<RawSite> = Vec::new();
        if d.has(flags::MEMBER) {
            for c in fi.children(d.parent) {
                if c != def.idx && !fi.defs[c as usize].kind.is_local() && fi.def_name(c) == new {
                    out.extend(self.raw(def.file, fi.defs[c as usize].name));
                }
            }
            if matches!(
                d.kind,
                DefKind::Fn | DefKind::Const | DefKind::TypeAlias | DefKind::Static
            ) && fi
                .defs
                .get(d.parent as usize)
                .is_some_and(|p| p.kind == DefKind::Impl)
            {
                let me = DefId {
                    file: def.file,
                    idx: d.parent,
                };
                let mine = self.tables.impl_self.get(&me).cloned().unwrap_or_default();
                for (other, targets) in &self.tables.impl_self {
                    if *other == me {
                        continue;
                    }
                    let overlap = mine.is_empty()
                        || targets.is_empty()
                        || targets.iter().any(|t| mine.contains(t));
                    if !overlap {
                        continue;
                    }
                    let Some(of) = self.file(other.file) else {
                        continue;
                    };
                    for c in of.children(other.idx) {
                        if of.def_name(c) == new
                            && matches!(
                                of.defs[c as usize].kind,
                                DefKind::Fn | DefKind::Const | DefKind::TypeAlias | DefKind::Static
                            )
                        {
                            out.extend(self.raw(other.file, of.defs[c as usize].name));
                        }
                    }
                }
            }
        } else {
            // Every scope that holds the item under its name: where it is defined and where it is imported.
            let mine = ns_of(d);
            let old = prep.old.as_str();
            for m in self.tables.names.values() {
                if !m.get(old).is_some_and(|bs| bs.iter().any(|b| b.def == def)) {
                    continue;
                }
                for b in m.get(new).map(Vec::as_slice).unwrap_or(&[]) {
                    if b.def != def && b.ns & mine != 0 {
                        if let Some(l) = self.def_loc(b.def) {
                            out.push((l.path, l.span, None));
                        }
                    }
                }
            }
        }
        out
    }

    // ---- the edits ----

    fn build_edits(&self, prep: &Prep, new: &str) -> Result<RenamePlan, Refusal> {
        let old = &prep.old;
        let mut per_file: BTreeMap<FileId, BTreeMap<(u32, u32), String>> = BTreeMap::new();
        let mut put = |f: FileId, s: Span, text: String| -> Result<(), Refusal> {
            let slot = per_file.entry(f).or_default();
            match slot.get(&(s.start, s.end)) {
                Some(prev) if *prev != text => Err(self.refuse(
                    RefusalKind::VerificationFailed,
                    "two different edits fall on the same name",
                )),
                _ => {
                    slot.insert((s.start, s.end), text);
                    Ok(())
                }
            }
        };
        let unsupported = |why: &str| self.refuse(RefusalKind::UnsupportedForm, why.to_owned());
        let Some(dfi) = self.file(prep.def.file) else {
            return Err(unsupported("the definition is gone"));
        };
        let dd = &dfi.defs[prep.def.idx as usize];
        // A pattern field shorthand `S { a }`: where the binding starts, after checking the modifiers before the name.
        let shorthand_pat_start = |fi: &FileIndex, name: Span| -> Result<Option<u32>, Refusal> {
            let Some(ld) = fi.defs.iter().find(|x| x.kind.is_local() && x.name == name) else {
                return Ok(None);
            };
            let is_shorthand = fi.refs_at(name.start).into_iter().any(|j| {
                fi.refs[j as usize].span == name && fi.refs[j as usize].kind == RefKind::RecordField
            });
            if !is_shorthand {
                return Ok(None);
            }
            let start = ld.range.start.min(name.start);
            let lead = fi
                .text
                .get(start as usize..name.start as usize)
                .unwrap_or("x");
            if lead.split_whitespace().all(|w| w == "ref" || w == "mut") {
                Ok(Some(start))
            } else {
                Err(unsupported(
                    "a shorthand field pattern with a modifier this rename does not handle",
                ))
            }
        };
        // The definition's own name.
        if dd.kind.is_local() {
            match shorthand_pat_start(dfi, dd.name)? {
                Some(start) if start == dd.name.start => {
                    put(prep.def.file, dd.name, format!("{old}: {new}"))?
                }
                Some(start) => {
                    put(prep.def.file, Span::new(start, start), format!("{old}: "))?;
                    put(prep.def.file, dd.name, new.to_owned())?;
                }
                None => put(prep.def.file, dd.name, new.to_owned())?,
            }
        } else {
            put(prep.def.file, dd.name, new.to_owned())?;
        }
        for &(f, ri) in &prep.uses {
            let Some(fi) = self.file(f) else { continue };
            let r = &fi.refs[ri as usize];
            let others: Vec<&Ref> = fi
                .refs_at(r.span.start)
                .into_iter()
                .filter(|&j| j != ri && fi.refs[j as usize].span == r.span)
                .map(|j| &fi.refs[j as usize])
                .collect();
            if r.kind == RefKind::RecordField {
                if others.iter().any(|o| o.kind != RefKind::RecordField) {
                    // `S { a }` in an expression: the field keeps being read from the variable.
                    put(f, r.span, format!("{new}: {old}"))?;
                } else if let Some(start) = shorthand_pat_start(fi, r.span)? {
                    // `S { a }` in a pattern: the binding keeps its name.
                    put(f, Span::new(start, start), format!("{new}: "))?;
                } else {
                    put(f, r.span, new.to_owned())?;
                }
            } else if others.iter().any(|o| o.kind == RefKind::RecordField) {
                put(f, r.span, format!("{old}: {new}"))?;
            } else {
                put(f, r.span, new.to_owned())?;
            }
        }
        let mut files = Vec::new();
        for (f, map) in per_file {
            let Some(path) = self.path(f) else { continue };
            let mut edits: Vec<TextEditData> = map
                .into_iter()
                .map(|((s, e), t)| TextEditData {
                    span: Span::new(s, e),
                    new_text: t,
                })
                .collect();
            edits.sort_by_key(|e| (e.span.start, e.span.end));
            for w in edits.windows(2) {
                if w[1].span.start < w[0].span.end || w[1].span.start == w[0].span.start {
                    return Err(self.refusal(
                        RefusalKind::UnsupportedForm,
                        "two edits would overlap",
                        vec![(path.to_path_buf(), w[1].span, None)],
                    ));
                }
            }
            files.push(FileEdits {
                path: path.to_path_buf(),
                edits,
            });
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(RenamePlan {
            def: prep.def,
            old_name: old.clone(),
            new_name: new.to_owned(),
            files,
        })
    }

    // ---- verification ----

    /// The files of this snapshot with the edited ones indexed again from the edited text.
    fn reindexed(
        &self,
        plan: &RenamePlan,
        cfg: &Config,
    ) -> Result<Vec<Option<Arc<FileIndex>>>, Refusal> {
        let mut files = self.files.clone();
        for fe in &plan.files {
            let bad = |why: &str| {
                self.refusal(
                    RefusalKind::VerificationFailed,
                    why.to_owned(),
                    vec![(fe.path.clone(), Span::default(), Some(0))],
                )
            };
            let Some(id) = self.id_of(&fe.path) else {
                return Err(bad("an edited file is unknown"));
            };
            let Some(fi) = self.file(id) else {
                return Err(bad("an edited file is not analysed"));
            };
            let Some(text) = apply_edits(&fi.text, &fe.edits) else {
                return Err(bad("the edits do not fit the text"));
            };
            match index_text(Arc::from(text), fi.ext, cfg) {
                Loaded::Indexed(i) => files[id.0 as usize] = Some(i),
                Loaded::Skipped(_) => {
                    return Err(bad("the edited file would no longer be analysed"))
                }
            }
        }
        Ok(files)
    }

    /// The snapshot that results from applying `plan`: the edited files indexed again.
    pub fn apply_plan(&self, plan: &RenamePlan, cfg: &Config) -> Result<Snapshot, Refusal> {
        let files = self.reindexed(plan, cfg)?;
        Ok(Snapshot::build(
            Some(self),
            SnapshotInput {
                files,
                table: &self.table,
                layout: self.layout.clone(),
                skipped: self.skipped.clone(),
                indexing_complete: self.indexing_complete,
                other_text: self.other_text.clone(),
            },
            cfg,
        ))
    }

    /// The workspace after `plan`, resolved only where the edit can show: the
    /// edited files and the files that mention the old or the new name. A name
    /// is looked up by its text, so every other file resolves as before. The
    /// tables are rebuilt in full, since names move; that is cheap next to
    /// resolving every file.
    fn apply_plan_checked(
        &self,
        prep: &Prep,
        plan: &RenamePlan,
        cfg: &Config,
    ) -> Result<After, Refusal> {
        let files = self.reindexed(plan, cfg)?;
        let edited: HashSet<FileId> = plan
            .files
            .iter()
            .filter_map(|f| self.id_of(&f.path))
            .collect();
        // What other files can depend on is the skeleton of a file. Where no edited file changed it, the tables
        // stay and no other file can resolve differently (the rule `Snapshot::build` reuses results by).
        let same_skeleton = edited.iter().all(|f| {
            match (
                self.file(*f),
                files.get(f.0 as usize).and_then(|x| x.as_ref()),
            ) {
                (Some(a), Some(b)) => a.skeleton == b.skeleton,
                _ => false,
            }
        });
        let (tables, touched): (Arc<Tables>, Vec<FileId>) = if same_skeleton {
            let mut touched: Vec<FileId> = edited.iter().copied().collect();
            touched.sort();
            (self.tables.clone(), touched)
        } else {
            let skipped: HashSet<PathBuf> = self.skipped.iter().map(|s| s.path.clone()).collect();
            let tables = Tables::build(&BuildInput {
                files: &files,
                paths: &self.table.paths,
                path_to_id: &self.table.ids,
                skipped: &skipped,
                crates: &self.layout.crates,
            });
            let touched = (0..files.len() as u32)
                .map(FileId)
                .filter(|f| {
                    edited.contains(f)
                        || files[f.0 as usize].as_ref().is_some_and(|x| {
                            words::has_word(&x.text, &prep.old)
                                || words::has_word(&x.text, &plan.new_name)
                        })
                })
                .collect();
            (Arc::new(tables), touched)
        };
        let todo: Vec<usize> = touched
            .iter()
            .filter(|f| files[f.0 as usize].is_some())
            .map(|f| f.0 as usize)
            .collect();
        let computed = resolve_many(&files, &tables, &todo, cfg);
        let res: HashMap<FileId, FileRes> = todo
            .iter()
            .map(|&i| FileId(i as u32))
            .zip(computed)
            .collect();
        Ok(After {
            files,
            tables,
            touched,
            edited,
            res,
        })
    }

    /// Applies the plan and checks that nothing but the names changed: the same
    /// definitions and references, and every reference resolving exactly as before.
    fn verify(&self, prep: &Prep, plan: &RenamePlan, cfg: &Config) -> Result<(), Refusal> {
        let after = self.apply_plan_checked(prep, plan, cfg)?;
        let mut changed: Vec<RawSite> = Vec::new();
        let structural = |why: String, f: FileId| -> Refusal {
            self.refusal(
                RefusalKind::VerificationFailed,
                format!(
                    "renaming to `{}` would change how the code parses ({why})",
                    plan.new_name
                ),
                self.raw(f, Span::default())
                    .map(|(p, _, _)| (p, Span::default(), Some(0)))
                    .into_iter()
                    .collect(),
            )
        };
        for &f in &after.touched {
            let i = f.0 as usize;
            let (Some(a), Some(b)) = (self.file(f), after.files.get(i).and_then(|x| x.as_ref()))
            else {
                if self.file(f).is_some() != after.files.get(i).is_some_and(|x| x.is_some()) {
                    return Err(structural("a file is no longer analysed".into(), f));
                }
                continue;
            };
            if after.edited.contains(&f) {
                if a.errors.len() != b.errors.len() {
                    return Err(structural("syntax errors appear or go".into(), f));
                }
                // A different shape is not a capture: the names, definitions and references must line up one by one.
                let same_shape = a.defs.len() == b.defs.len()
                    && a.refs.len() == b.refs.len()
                    && a.imports.len() == b.imports.len()
                    && a.scopes.len() == b.scopes.len()
                    && a.defs.iter().zip(&b.defs).all(|(x, y)| {
                        x.kind == y.kind
                            && x.parent == y.parent
                            && x.scope == y.scope
                            && x.flags == y.flags
                    })
                    && a.refs
                        .iter()
                        .zip(&b.refs)
                        .all(|(x, y)| x.kind == y.kind && x.seg == y.seg);
                if !same_shape {
                    return Err(structural(
                        "the names, definitions or references no longer line up".into(),
                        f,
                    ));
                }
                // A reference that is bound to a local on one side only has been captured, or is capturing.
                for (ri, (x, y)) in a.refs.iter().zip(&b.refs).enumerate() {
                    if x.local != y.local {
                        changed.extend(self.raw(f, a.refs[ri].span));
                    }
                }
            }
            if f == prep.def.file && b.def_name(prep.def.idx) != plan.new_name {
                return Err(structural(
                    "the definition's name did not change as planned".into(),
                    f,
                ));
            }
            let (Some(ra), Some(rb)) = (self.file_res(f), after.res.get(&f)) else {
                continue;
            };
            if ra.res.len() != rb.res.len() {
                return Err(structural("the references no longer line up".into(), f));
            }
            for (ri, (x, y)) in ra.res.iter().zip(&rb.res).enumerate() {
                if x != y {
                    changed.extend(self.raw(f, a.refs[ri].span));
                }
            }
        }
        if self.tables.unresolved_imports.len() != after.tables.unresolved_imports.len()
            && changed.is_empty()
        {
            return Err(self.refuse(
                RefusalKind::Capture,
                format!(
                    "renaming to `{}` would change which imports resolve",
                    plan.new_name
                ),
            ));
        }
        if !changed.is_empty() {
            return Err(self.refusal(
                RefusalKind::Capture,
                format!("`{}` would change what some uses refer to: it already resolves to something else there, or the old name now would", plan.new_name),
                changed,
            ));
        }
        Ok(())
    }
}

/// The workspace after a rename plan, resolved for the files the edit can affect.
struct After {
    files: Vec<Option<Arc<FileIndex>>>,
    tables: Arc<Tables>,
    /// The files that were edited or mention the old or new name, in id order.
    touched: Vec<FileId>,
    edited: HashSet<FileId>,
    res: HashMap<FileId, FileRes>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_checked_with_the_lexer() {
        for ok in ["a", "_a", "a1", "Ab_c", "type_"] {
            assert_eq!(name_problem(ok, false), None, "{ok}");
        }
        for bad in [
            "", "1a", "a b", "a-b", "fn", "self", "Self", "_", "r#fn", "'a", "é", "true", "ghost",
            "a.b",
        ] {
            assert!(name_problem(bad, false).is_some(), "{bad:?}");
        }
        assert_eq!(name_problem("'a", true), None);
        assert!(name_problem("a", true).is_some());
        assert!(name_problem("'static", true).is_some());
        assert!(name_problem("'a b", true).is_some());
    }

    #[test]
    fn edits_apply_in_order_and_reject_bad_ranges() {
        let e = |s: u32, t: u32, x: &str| TextEditData {
            span: Span::new(s, t),
            new_text: x.into(),
        };
        assert_eq!(
            apply_edits("abcdef", &[e(0, 1, "X"), e(2, 4, ""), e(6, 6, "!")]).as_deref(),
            Some("Xbef!")
        );
        assert_eq!(apply_edits("abc", &[]).as_deref(), Some("abc"));
        assert_eq!(apply_edits("abc", &[e(2, 3, "x"), e(0, 1, "y")]), None);
        assert_eq!(apply_edits("abc", &[e(0, 9, "x")]), None);
        assert_eq!(apply_edits("é", &[e(1, 2, "x")]), None);
    }

    #[test]
    fn tokens_at_a_position_prefer_names() {
        let t = "let abc = 1;";
        assert_eq!(token_at(t, 5).map(|(_, s)| s), Some(Span::new(4, 7)));
        // Just after the name.
        assert_eq!(token_at(t, 7).map(|(_, s)| s), Some(Span::new(4, 7)));
        // On a keyword.
        assert!(token_at(t, 1).is_some_and(|(k, _)| k.is_keyword()));
        // Between two non-names.
        assert!(
            token_at("a  + b", 3).is_some_and(|(k, _)| !k.is_keyword() && k != SyntaxKind::IDENT)
        );
        assert_eq!(token_at("", 0), None);
    }

    #[test]
    fn lone_carriage_returns_are_found() {
        assert!(has_lone_cr("a\rb"));
        assert!(has_lone_cr("a\r"));
        assert!(!has_lone_cr("a\r\nb\r\n"));
        assert!(!has_lone_cr("a\nb"));
    }

    #[test]
    fn a_refusal_is_one_sentence_with_examples() {
        let site = |n: u32| Site {
            path: PathBuf::from("a.rt"),
            span: Span::default(),
            line: n,
            shown: format!("a.rt:{n}"),
        };
        let r = Refusal {
            kind: RefusalKind::Collision,
            cause: "it clashes".into(),
            sites: vec![site(1), site(2)],
            total: 5,
        };
        assert_eq!(
            r.message(),
            "Rename refused: it clashes (e.g. a.rt:1, a.rt:2 and 3 more)."
        );
        let r = Refusal {
            kind: RefusalKind::NotAName,
            cause: "`fn` is a keyword".into(),
            sites: vec![],
            total: 0,
        };
        assert_eq!(r.to_string(), "Rename refused: `fn` is a keyword.");
    }
}
