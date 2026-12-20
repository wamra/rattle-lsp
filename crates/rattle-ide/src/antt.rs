//! Textual links to `.antt` files: specs, proofs and lemmas that mention a name.
//! These are not resolved references, only word matches.

use std::path::{Path, PathBuf};

use crate::model::Span;
use crate::snapshot::Snapshot;

const MAX_ANTT_BYTES: u64 = 8 << 20;

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The byte ranges of whole-word occurrences of `name` in `text`.
pub fn word_ranges(text: &str, name: &str) -> Vec<Span> {
    let mut out = Vec::new();
    if name.is_empty() {
        return out;
    }
    let mut from = 0;
    while let Some(i) = text[from..].find(name) {
        let s = from + i;
        let e = s + name.len();
        let before_ok = text[..s].chars().next_back().is_none_or(|c| !is_word(c));
        let after_ok = text[e..].chars().next().is_none_or(|c| !is_word(c));
        if before_ok && after_ok {
            out.push(Span::new(s as u32, e as u32));
        }
        from = e;
    }
    out
}

/// The `.antt` files of a crate's `specs/`, `proofs/` and `lemmas/` folders.
pub fn crate_antt_files(snap: &Snapshot, crate_idx: usize) -> Vec<PathBuf> {
    let Some(c) = snap.tables.crates.get(crate_idx) else {
        return Vec::new();
    };
    let dirs: Vec<PathBuf> = ["specs", "proofs", "lemmas"]
        .iter()
        .map(|d| c.pkg_dir.join(d))
        .collect();
    let mut out: Vec<PathBuf> = snap
        .layout
        .antt_files
        .iter()
        .filter(|f| dirs.iter().any(|d| f.starts_with(d)))
        .cloned()
        .collect();
    for p in snap.other_text.keys() {
        if p.extension().is_some_and(|e| e == "antt")
            && dirs.iter().any(|d| p.starts_with(d))
            && !out.contains(p)
        {
            out.push(p.clone());
        }
    }
    out.sort();
    out
}

pub fn read_text(snap: &Snapshot, p: &Path) -> Option<String> {
    if let Some(t) = snap.other_text.get(p) {
        return Some(t.to_string());
    }
    let meta = std::fs::metadata(p).ok()?;
    if meta.len() > MAX_ANTT_BYTES {
        return None;
    }
    String::from_utf8(std::fs::read(p).ok()?).ok()
}

/// The files of the crate's spec folders that mention `name` as a word.
pub fn mentioning_files(snap: &Snapshot, crate_idx: usize, name: &str) -> Vec<PathBuf> {
    crate_antt_files(snap, crate_idx)
        .into_iter()
        .filter(|f| read_text(snap, f).is_some_and(|t| !word_ranges(&t, name).is_empty()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_whole_words_only() {
        let t = "needs.max-needs max_of max (max)";
        let r = word_ranges(t, "max");
        // `needs.max-needs`, `max`, `(max)`; not `max_of`.
        assert_eq!(r.len(), 3, "{r:?}");
        assert!(word_ranges("", "x").is_empty());
        assert!(word_ranges("abc", "").is_empty());
    }
}
