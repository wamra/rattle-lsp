//! Why renaming a definition would not be safe. Renaming itself is not done.

use std::collections::HashSet;
use std::path::PathBuf;

use crate::antt;
use crate::layout::NotAnalysedReason;
use crate::model::*;
use crate::resolve::{Confidence, Res};
use crate::snapshot::Snapshot;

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
    let Some(fi) = snap.file(def.file) else { return out };
    let Some(d) = fi.defs.get(def.idx as usize) else { return out };
    let Some(def_path) = snap.path(def.file).map(|p| p.to_path_buf()) else { return out };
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
        let (Some(f), Some(fr)) = (f, snap.file_res(FileId(i as u32))) else { continue };
        let file = FileId(i as u32);
        if !sees_def(file) {
            continue;
        }
        let Some(path) = snap.path(file) else { continue };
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
        let under = snap
            .tables
            .crates
            .iter()
            .enumerate()
            .any(|(ci, c)| !c.standalone && s.path.starts_with(&c.pkg_dir) && (affected_crates.contains(&ci) || Some(ci) == def_crate));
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
