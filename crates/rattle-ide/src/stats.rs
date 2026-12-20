//! Counting how references resolved, for measuring against a corpus.

use std::collections::BTreeMap;

use crate::model::*;
use crate::resolve::{Cause, Res};
use crate::snapshot::Snapshot;

#[derive(Clone, Debug, Default)]
pub struct Counts {
    pub total: u64,
    pub exact_local: u64,
    pub exact_item: u64,
    pub candidate: u64,
    pub unresolved: BTreeMap<Cause, u64>,
}

impl Counts {
    fn add(&mut self, r: &Res, local: bool) {
        match r {
            Res::Skipped => return,
            Res::Exact(_) | Res::ExactMany(_) => {
                if local {
                    self.exact_local += 1
                } else {
                    self.exact_item += 1
                }
            }
            Res::Candidate { .. } => self.candidate += 1,
            Res::Unresolved(c) => *self.unresolved.entry(*c).or_default() += 1,
        }
        self.total += 1;
    }

    pub fn unresolved_total(&self) -> u64 {
        self.unresolved.values().sum()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Table {
    pub overall: Counts,
    pub use_paths: Counts,
    /// Unresolved path refs (not use paths, not members) by name, for finding the big classes.
    pub not_found_names: BTreeMap<String, u64>,
    pub not_found_use_names: BTreeMap<String, u64>,
    pub macro_scope_derive_only: u64,
    pub files: u64,
    pub refs: u64,
}

pub fn resolution_table(snap: &Snapshot) -> Table {
    let mut t = Table::default();
    for (i, f) in snap.files.iter().enumerate() {
        let (Some(fi), Some(fr)) = (f, snap.file_res(FileId(i as u32))) else {
            continue;
        };
        t.files += 1;
        for (ri, r) in fi.refs.iter().enumerate() {
            let res = &fr.res[ri];
            let local = match res {
                Res::Exact(d) => snap
                    .file(d.file)
                    .is_some_and(|f| f.defs[d.idx as usize].kind.is_local()),
                _ => false,
            };
            t.overall.add(res, local);
            t.refs += 1;
            let is_use = r.path != NONE && fi.paths[r.path as usize].ctx == PathCtx::Use;
            if is_use {
                t.use_paths.add(res, local);
            }
            if let Res::Unresolved(Cause::NotFound) = res {
                *t.not_found_names
                    .entry(fi.slice(r.span).to_owned())
                    .or_default() += 1;
                if is_use {
                    *t.not_found_use_names
                        .entry(fi.slice(r.span).to_owned())
                        .or_default() += 1;
                }
            }
            if let Res::Unresolved(Cause::MacroScope) = res {
                let sc = &fi.scopes[r.scope as usize];
                if !sc.incomplete_macro {
                    t.macro_scope_derive_only += 1;
                }
            }
        }
    }
    t
}

/// 1-based line and column (in characters) of a byte offset.
pub fn line_col(text: &str, offset: u32) -> (usize, usize) {
    let end = (offset as usize).min(text.len());
    let end = (0..=end)
        .rev()
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(0);
    let before = &text[..end];
    let line = before.matches('\n').count() + 1;
    let col = before
        .rsplit('\n')
        .next()
        .map(|l| l.chars().count())
        .unwrap_or(0)
        + 1;
    (line, col)
}
