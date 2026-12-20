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
    s.lines()
        .find(|l| l.starts_with("VmHWM:"))?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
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
    ide.scan_blocking(std::slice::from_ref(&root));
    let elapsed = start.elapsed();
    assert!(ide.indexing_complete());
    let snap = ide.snapshot();
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let real_crates = snap.tables.crates.iter().filter(|c| !c.standalone).count();
    let standalone = snap.tables.crates.iter().filter(|c| c.standalone).count();
    let unrooted = snap
        .tables
        .crates
        .iter()
        .filter(|c| !c.standalone && c.root_file.is_none())
        .count();
    let shared = snap
        .tables
        .crates
        .iter()
        .filter(|c| c.shared_with.is_some())
        .count();
    let in_crate = snap
        .tables
        .file_crate
        .iter()
        .filter(|&&c| c != u32::MAX)
        .count();
    println!("== index ({profile}) ==");
    println!(
        "files indexed: {} (rt {}, rs {})",
        snap.indexed_files(),
        snap.files
            .iter()
            .flatten()
            .filter(|f| f.ext == rattle_ide::model::Ext::Rt)
            .count(),
        snap.files
            .iter()
            .flatten()
            .filter(|f| f.ext == rattle_ide::model::Ext::Rs)
            .count()
    );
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
    println!(
        "rt files with syntax errors: {}",
        snap.files
            .iter()
            .flatten()
            .filter(|f| f.ext == rattle_ide::model::Ext::Rt && !f.errors.is_empty())
            .count()
    );
    println!(
        "unresolved imports: {}",
        snap.tables.unresolved_imports.len()
    );
    println!("wall time, scan + index + resolve: {:.2?}", elapsed);
    match peak_rss_kb() {
        Some(kb) => println!("peak RSS: {} MiB", kb / 1024),
        None => println!("peak RSS: unavailable"),
    }

    let t = resolution_table(&snap);
    println!(
        "\n== resolution of {} references in {} files ==",
        t.refs, t.files
    );
    println!("{:<34}{:>10}{:>12}", "", "all uses", "use paths");
    println!("{}", row("total", t.overall.total, t.use_paths.total));
    println!(
        "{}",
        row(
            "Exact (local binding)",
            t.overall.exact_local,
            t.use_paths.exact_local
        )
    );
    println!(
        "{}",
        row("Exact (item)", t.overall.exact_item, t.use_paths.exact_item)
    );
    println!(
        "{}",
        row("Candidate", t.overall.candidate, t.use_paths.candidate)
    );
    println!(
        "{}",
        row(
            "Unresolved (all causes)",
            t.overall.unresolved_total(),
            t.use_paths.unresolved_total()
        )
    );
    for c in [
        Cause::Builtin,
        Cause::MacroScope,
        Cause::InsideTokenTree,
        Cause::ExternalCrate,
        Cause::SyntaxError,
        Cause::NotAnalysed,
        Cause::OutsideCrate,
        Cause::NotFound,
    ] {
        println!(
            "{}",
            row(
                &format!("  {c:?}"),
                t.overall.unresolved.get(&c).copied().unwrap_or(0),
                t.use_paths.unresolved.get(&c).copied().unwrap_or(0)
            )
        );
    }
    println!(
        "  (MacroScope where only a derive made the scope incomplete: {})",
        t.macro_scope_derive_only
    );
    let mut top: Vec<(&String, &u64)> = t.not_found_names.iter().collect();
    top.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    println!(
        "\ntop NotFound names: {:?}",
        top.iter().take(25).collect::<Vec<_>>()
    );
    let mut top: Vec<(&String, &u64)> = t.not_found_use_names.iter().collect();
    top.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    println!(
        "top NotFound names in use paths: {:?}",
        top.iter().take(25).collect::<Vec<_>>()
    );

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
    let rel = |p: &std::path::Path| {
        p.strip_prefix(&root)
            .map(|r| r.display().to_string())
            .unwrap_or_else(|_| p.display().to_string())
    };
    for _ in 0..15 {
        if exact.is_empty() {
            break;
        }
        let (fi_idx, ri) = exact[(rng.next() % exact.len() as u64) as usize];
        let fi = snap.files[fi_idx].as_ref().unwrap();
        let r = &fi.refs[ri];
        let Res::Exact(d) = &snap.res[fi_idx].as_ref().unwrap().res[ri] else {
            continue;
        };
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

// ---- renaming ----

use rattle_ide::model::DefKind;
use rattle_ide::{DefId, Refusal, RefusalKind, RenamePlan, Snapshot};

fn is_item_kind(k: DefKind) -> bool {
    matches!(
        k,
        DefKind::Fn
            | DefKind::Struct
            | DefKind::Enum
            | DefKind::Trait
            | DefKind::TypeAlias
            | DefKind::Const
            | DefKind::Static
            | DefKind::Variant
            | DefKind::Field
            | DefKind::Module
    )
}

/// `n` distinct picks from `pool`, by a seeded generator.
fn pick(pool: &[DefId], n: usize, rng: &mut Rng) -> Vec<DefId> {
    let mut taken: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    while out.len() < n.min(pool.len()) {
        let i = (rng.next() % pool.len() as u64) as usize;
        if taken.insert(i) {
            out.push(pool[i]);
        }
    }
    out
}

type Outcome = Result<RenamePlan, Refusal>;

fn run_picks(snap: &Snapshot, cfg: &Config, picks: &[DefId]) -> Vec<Outcome> {
    picks
        .iter()
        .map(|&d| {
            let fi = snap.file(d.file).unwrap();
            let new = format!("{}_renamed", fi.def_name(d.idx));
            snap.plan_rename_def(d, &new, cfg)
        })
        .collect()
}

fn table(title: &str, results: &[Outcome]) -> String {
    let allowed = results.iter().filter(|r| r.is_ok()).count();
    let mut by: BTreeMap<RefusalKind, usize> = BTreeMap::new();
    for r in results {
        if let Err(e) = r {
            *by.entry(e.kind).or_default() += 1;
        }
    }
    let mut s = format!(
        "{title}: {} definitions, allowed {allowed}, refused {}\n",
        results.len(),
        results.len() - allowed
    );
    for (k, n) in &by {
        s.push_str(&format!("  {:<24}{n:>5}\n", format!("{k:?}")));
    }
    s
}

/// Applies a plan in memory, indexes the touched files again and checks, for those files only:
/// (a) no new syntax errors, (b) every reference that resolved to the definition still does, and
/// (c) the counts of Exact, Candidate and Unresolved references are unchanged.
fn check_plan(before: &Snapshot, cfg: &Config, plan: &RenamePlan) {
    let after = before
        .apply_plan(plan, cfg)
        .unwrap_or_else(|r| panic!("apply failed: {}", r.message()));
    let count = |snap: &Snapshot, f: FileId| -> (usize, usize, usize, usize) {
        let fr = snap.file_res(f).unwrap();
        let (mut e, mut c, mut u) = (0, 0, 0);
        for r in &fr.res {
            match r.confidence() {
                Some(rattle_ide::Confidence::Exact) => e += 1,
                Some(rattle_ide::Confidence::Candidate) => c += 1,
                Some(rattle_ide::Confidence::Unresolved) => u += 1,
                None => {}
            }
        }
        (snap.file(f).unwrap().errors.len(), e, c, u)
    };
    // The planner's own check looks only at the edited files and the files that mention a name. Every other
    // file must resolve exactly as before: compare all of them.
    for i in 0..before.files.len() {
        let f = FileId(i as u32);
        if let (Some(was), Some(now)) = (before.file_res(f), after.file_res(f)) {
            assert_eq!(
                was.res,
                now.res,
                "resolution changed in {}",
                before.path(f).unwrap().display()
            );
        }
    }
    let new_def = plan.def;
    assert_eq!(
        after.file(new_def.file).unwrap().def_name(new_def.idx),
        plan.new_name
    );
    for fe in &plan.files {
        let f = before.id_of(&fe.path).unwrap();
        assert_eq!(
            count(before, f),
            count(&after, f),
            "counts changed in {}",
            fe.path.display()
        );
        let (was, now) = (before.file_res(f).unwrap(), after.file_res(f).unwrap());
        for (ri, r) in was.res.iter().enumerate() {
            if r.exact_defs().contains(&plan.def) {
                assert_eq!(
                    now.res[ri].exact_defs(),
                    &[new_def],
                    "{} ref #{ri}",
                    fe.path.display()
                );
            }
        }
    }
}

#[test]
fn rename_upstream_sample() {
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
    ide.scan_blocking(std::slice::from_ref(&root));
    let snap = ide.snapshot();
    let cfg = ide.config().clone();
    let mut locals: Vec<DefId> = Vec::new();
    let mut items: Vec<DefId> = Vec::new();
    for (i, f) in snap.files.iter().enumerate() {
        let Some(fi) = f else { continue };
        for (di, d) in fi.defs.iter().enumerate() {
            if d.name.is_empty() {
                continue;
            }
            let id = DefId {
                file: FileId(i as u32),
                idx: di as u32,
            };
            if d.kind.is_local() {
                locals.push(id);
            } else if is_item_kind(d.kind) && !d.has(rattle_ide::model::flags::FILE_ROOT) {
                items.push(id);
            }
        }
    }
    println!(
        "\n== rename sample: {} local definitions and {} item definitions in the tree ==",
        locals.len(),
        items.len()
    );
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let local_picks = pick(&locals, 100, &mut rng);
    let item_picks = pick(&items, 200, &mut rng);
    let t = Instant::now();
    let local_res = run_picks(&snap, &cfg, &local_picks);
    println!("planning 100 locals: {:.2?}", t.elapsed());
    let t = Instant::now();
    let item_res = run_picks(&snap, &cfg, &item_picks);
    println!("planning 200 items: {:.2?}", t.elapsed());
    print!("{}", table("locals", &local_res));
    print!("{}", table("items", &item_res));
    let all: Vec<&Outcome> = local_res.iter().chain(item_res.iter()).collect();
    println!(
        "total: 300 definitions, allowed {}, refused {}",
        all.iter().filter(|r| r.is_ok()).count(),
        all.iter().filter(|r| r.is_err()).count()
    );
    // A refusal names a cause and at most three places, and a plan is sorted and not overlapping.
    for r in &all {
        match r {
            Err(e) => {
                assert!(e.message().starts_with("Rename refused: "));
                assert!(e.sites.len() <= rattle_ide::EXAMPLE_CAP);
            }
            Ok(p) => {
                for fe in &p.files {
                    assert!(fe
                        .edits
                        .windows(2)
                        .all(|w| w[0].span.end <= w[1].span.start));
                    assert!(snap.layout.roots.iter().any(|r| fe.path.starts_with(r)));
                }
            }
        }
    }
    println!("allowed items, first 8:");
    for (d, r) in item_picks
        .iter()
        .zip(&item_res)
        .filter(|(_, r)| r.is_ok())
        .take(8)
    {
        let (fi, p) = (snap.file(d.file).unwrap(), r.as_ref().unwrap());
        let n: usize = p.files.iter().map(|f| f.edits.len()).sum();
        println!(
            "  {:?} `{}` in {}: {n} edits in {} files",
            fi.defs[d.idx as usize].kind,
            fi.def_name(d.idx),
            snap.path(d.file)
                .unwrap()
                .strip_prefix(&root)
                .unwrap()
                .display(),
            p.files.len()
        );
    }
    // Planning an allowed item includes the verification; time those alone.
    let allowed_items: Vec<DefId> = item_picks
        .iter()
        .zip(&item_res)
        .filter(|(_, r)| r.is_ok())
        .map(|(d, _)| *d)
        .collect();
    if !allowed_items.is_empty() {
        let t = Instant::now();
        let again = run_picks(&snap, &cfg, &allowed_items);
        assert!(again.iter().all(|r| r.is_ok()));
        let per = t.elapsed() / allowed_items.len() as u32;
        println!(
            "planning the {} allowed items again (with verification): {:.2?} each",
            allowed_items.len(),
            per
        );
    }
    // The properties on 10 allowed locals and 10 allowed items.
    let mut checked_local = 0;
    for r in local_res.iter().flatten() {
        if checked_local < 10 {
            check_plan(&snap, &cfg, r);
            checked_local += 1;
        }
    }
    let mut checked_item = 0;
    for r in item_res.iter().flatten() {
        if checked_item < 10 {
            check_plan(&snap, &cfg, r);
            checked_item += 1;
        }
    }
    println!("properties (a)-(c) checked on {checked_local} locals and {checked_item} items");
}
