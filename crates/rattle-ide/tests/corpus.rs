//! Oracle test: index the upstream `rattle/` tree as one workspace and report
//! how its references resolved. Skipped when `RATTLE_CORPUS` is not set. It
//! fails only on panics: upstream compiles, so what stays unresolved here is
//! this analysis's gap, to be read and not asserted.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use rattle_ide::resolve::{Cause, Res};
use rattle_ide::stats::{line_col, resolution_table};
use rattle_ide::{Config, FileId, Ide};

fn peak_rss_kb() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    s.lines().find(|l| l.starts_with("VmHWM:"))?.split_whitespace().nth(1)?.parse().ok()
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn row(name: &str, all: u64, used: u64) -> String {
    format!("{name:<34}{all:>10}{used:>12}")
}

#[test]
fn index_upstream_tree() {
    let Ok(corpus) = std::env::var("RATTLE_CORPUS") else {
        eprintln!("RATTLE_CORPUS is not set; skipping");
        return;
    };
    let root = PathBuf::from(corpus).join("rattle");
    if !root.is_dir() {
        eprintln!("{} is not a directory; skipping", root.display());
        return;
    }
    let ide = Ide::new(Config::default());
    let start = Instant::now();
    ide.scan_blocking(&[root.clone()]);
    let elapsed = start.elapsed();
    assert!(ide.indexing_complete());
    let snap = ide.snapshot();
    let profile = if cfg!(debug_assertions) { "debug" } else { "release" };
    let real_crates = snap.tables.crates.iter().filter(|c| !c.standalone).count();
    let standalone = snap.tables.crates.iter().filter(|c| c.standalone).count();
    let unrooted = snap.tables.crates.iter().filter(|c| !c.standalone && c.root_file.is_none()).count();
    let shared = snap.tables.crates.iter().filter(|c| c.shared_with.is_some()).count();
    let in_crate = snap.tables.file_crate.iter().filter(|&&c| c != u32::MAX).count();
    println!("== index ({profile}) ==");
    println!("files indexed: {} (rt {}, rs {})", snap.indexed_files(),
        snap.files.iter().flatten().filter(|f| f.ext == rattle_ide::model::Ext::Rt).count(),
        snap.files.iter().flatten().filter(|f| f.ext == rattle_ide::model::Ext::Rs).count());
    println!("files not analysed: {}", snap.skipped.len());
    let mut reasons: BTreeMap<String, u64> = BTreeMap::new();
    for s in &snap.skipped {
        let k = match &s.reason {
            rattle_ide::NotAnalysedReason::SyntaxErrors(_) => "syntax errors (.rs)".to_owned(),
            rattle_ide::NotAnalysedReason::TooLarge(_) => "too large".to_owned(),
            other => other.to_string(),
        };
        *reasons.entry(k).or_default() += 1;
    }
    println!("  by reason: {reasons:?}");
    println!("crates from BUILD files: {real_crates} (root file missing: {unrooted}, sharing a root: {shared}); stand-alone single-file crates: {standalone}");
    println!("files placed in a crate: {in_crate}");
    println!("rt files with syntax errors: {}", snap.files.iter().flatten().filter(|f| f.ext == rattle_ide::model::Ext::Rt && !f.errors.is_empty()).count());
    println!("unresolved imports: {}", snap.tables.unresolved_imports.len());
    println!("wall time, scan + index + resolve: {:.2?}", elapsed);
    match peak_rss_kb() {
        Some(kb) => println!("peak RSS: {} MiB", kb / 1024),
        None => println!("peak RSS: unavailable"),
    }

    let t = resolution_table(&snap);
    println!("\n== resolution of {} references in {} files ==", t.refs, t.files);
    println!("{:<34}{:>10}{:>12}", "", "all uses", "use paths");
    println!("{}", row("total", t.overall.total, t.use_paths.total));
    println!("{}", row("Exact (local binding)", t.overall.exact_local, t.use_paths.exact_local));
    println!("{}", row("Exact (item)", t.overall.exact_item, t.use_paths.exact_item));
    println!("{}", row("Candidate", t.overall.candidate, t.use_paths.candidate));
    println!("{}", row("Unresolved (all causes)", t.overall.unresolved_total(), t.use_paths.unresolved_total()));
    for c in [Cause::Builtin, Cause::MacroScope, Cause::InsideTokenTree, Cause::ExternalCrate, Cause::SyntaxError, Cause::NotAnalysed, Cause::OutsideCrate, Cause::NotFound] {
        println!("{}", row(&format!("  {c:?}"), t.overall.unresolved.get(&c).copied().unwrap_or(0), t.use_paths.unresolved.get(&c).copied().unwrap_or(0)));
    }
    println!("  (MacroScope where only a derive made the scope incomplete: {})", t.macro_scope_derive_only);
    let mut top: Vec<(&String, &u64)> = t.not_found_names.iter().collect();
    top.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    println!("\ntop NotFound names: {:?}", top.iter().take(25).collect::<Vec<_>>());
    let mut top: Vec<(&String, &u64)> = t.not_found_use_names.iter().collect();
    top.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    println!("top NotFound names in use paths: {:?}", top.iter().take(25).collect::<Vec<_>>());

    // 15 seeded Exact resolutions.
    let mut exact: Vec<(usize, usize)> = Vec::new();
    for (i, fr) in snap.res.iter().enumerate() {
        let Some(fr) = fr else { continue };
        for (ri, r) in fr.res.iter().enumerate() {
            if matches!(r, Res::Exact(_)) {
                exact.push((i, ri));
            }
        }
    }
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    println!("\n== 15 random Exact resolutions (of {}) ==", exact.len());
    let rel = |p: &std::path::Path| p.strip_prefix(&root).map(|r| r.display().to_string()).unwrap_or_else(|_| p.display().to_string());
    for _ in 0..15 {
        if exact.is_empty() {
            break;
        }
        let (fi_idx, ri) = exact[(rng.next() % exact.len() as u64) as usize];
        let fi = snap.files[fi_idx].as_ref().unwrap();
        let r = &fi.refs[ri];
        let Res::Exact(d) = &snap.res[fi_idx].as_ref().unwrap().res[ri] else { continue };
        let df = snap.file(d.file).unwrap();
        let def = &df.defs[d.idx as usize];
        let (l1, c1) = line_col(&fi.text, r.span.start);
        let (l2, c2) = line_col(&df.text, def.name.start);
        println!(
            "{}:{}:{} -> {}:{}:{} ({})",
            rel(snap.path(FileId(fi_idx as u32)).unwrap()),
            l1,
            c1,
            rel(snap.path(d.file).unwrap()),
            l2,
            c2,
            fi.slice(r.span)
        );
    }
}
