//! The command-line side of the binary: `rename` and `check`.
//!
//! Positions are 1-based; the column counts UTF-16 code units, the unit the
//! language server uses on the wire (the LSP column plus one). Paths are
//! printed relative to the current directory when the file is under it,
//! otherwise absolute, with forward slashes.
//!
//! Exit codes of `rename`: 0 planned or applied, 2 refused, 1 usage or I/O
//! error. Exit codes of `check`: 0 no findings, 1 findings, 2 usage or I/O
//! error.

use std::collections::HashSet;
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use lsp_types::Position;
use rattle_ide::model::Ext;
use rattle_ide::snapshot::{index_text, Loaded};
use rattle_ide::{apply_edits, Config, Ide, Refusal, RefusalKind, RenamePlan};
use serde_json::{json, Value};

use crate::line_index::{LineIndex, PositionEncoding};

pub const RENAME_USAGE: &str =
    "rattle-lsp rename [--root DIR]... [--apply] [--json] FILE:LINE:COL NEW_NAME";
pub const CHECK_USAGE: &str = "rattle-lsp check [--root DIR]... [--json] FILE...";

pub const RENAME_HELP: &str =
    "Rename the item named at FILE:LINE:COL to NEW_NAME across the workspace.

USAGE:
    rattle-lsp rename [--root DIR]... [--apply] [--json] FILE:LINE:COL NEW_NAME

LINE and COL are 1-based; COL counts UTF-16 code units. The default is a dry
run that prints one `path:line:col-len old -> new` line per edit (len is the
length of the old name in UTF-16 units) and a summary, and writes nothing.
--apply writes the files. A rename that cannot be proven safe is refused:
the refusal sentence is printed and nothing is written.

OPTIONS:
    --root DIR   workspace root to index; repeatable. Default: the nearest
                 ancestor of FILE with MODULE.bazel, WORKSPACE or
                 WORKSPACE.bazel, else with .git, else the topmost ancestor
                 with a BUILD.bazel, else the directory of FILE.
    --apply      write the edits (each file replaced atomically)
    --json       print one JSON object instead of text

EXIT CODES:
    0  planned (dry run) or applied
    2  refused
    1  usage or I/O error
";

pub const CHECK_HELP: &str = "Print the syntax errors of .rt files.

USAGE:
    rattle-lsp check [--root DIR]... [--json] FILE...

Each finding is `path:line:col: error: message` (1-based, UTF-16 columns).
--root is accepted for symmetry with `rename`; syntax checks read one file at
a time and do not use it. --json prints one JSON object.

EXIT CODES:
    0  no findings
    1  findings
    2  usage or I/O error
";

struct Opts {
    roots: Vec<PathBuf>,
    apply: bool,
    json: bool,
    help: bool,
    positional: Vec<String>,
}

fn parse_opts(args: &[String], allow_apply: bool) -> Result<Opts, String> {
    let mut o = Opts {
        roots: Vec::new(),
        apply: false,
        json: false,
        help: false,
        positional: Vec::new(),
    };
    let mut i = 0;
    let mut flags_done = false;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if flags_done || !a.starts_with('-') || a == "-" {
            o.positional.push(a.clone());
            continue;
        }
        match a.as_str() {
            "--" => flags_done = true,
            "-h" | "--help" => o.help = true,
            "--json" => o.json = true,
            "--apply" if allow_apply => o.apply = true,
            "--root" => {
                let Some(v) = args.get(i) else {
                    return Err("--root needs a directory".into());
                };
                i += 1;
                o.roots.push(PathBuf::from(v));
            }
            s if s.starts_with("--root=") => o.roots.push(PathBuf::from(&s["--root=".len()..])),
            _ => return Err(format!("unknown option {a}")),
        }
    }
    Ok(o)
}

/// Makes `p` absolute and removes `.` and `..` components without touching the file system.
fn absolute(p: &Path) -> Result<PathBuf, String> {
    let base = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("cannot read the current directory: {e}"))?
            .join(p)
    };
    let mut out = PathBuf::new();
    for c in base.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    Ok(out)
}

/// The workspace root for a file when no `--root` is given.
fn find_root(file: &Path) -> PathBuf {
    let dir = file.parent().unwrap_or(file).to_path_buf();
    let has = |d: &Path, names: &[&str]| names.iter().any(|n| d.join(n).exists());
    for names in [
        &["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel"][..],
        &[".git"][..],
    ] {
        if let Some(a) = dir.ancestors().find(|a| has(a, names)) {
            return a.to_path_buf();
        }
    }
    dir.ancestors()
        .filter(|a| has(a, &["BUILD.bazel"]))
        .last()
        .map(Path::to_path_buf)
        .unwrap_or(dir)
}

fn display(p: &Path) -> String {
    let shown = std::env::current_dir()
        .ok()
        .and_then(|cwd| p.strip_prefix(&cwd).ok().map(Path::to_path_buf))
        .filter(|r| !r.as_os_str().is_empty())
        .unwrap_or_else(|| p.to_path_buf());
    shown.to_string_lossy().replace('\\', "/")
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

fn kebab(kind: RefusalKind) -> String {
    let name = format!("{kind:?}");
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Splits `FILE:LINE:COL` from the right, so a drive letter or a colon in the path is fine.
fn split_position(s: &str) -> Result<(String, u32, u32), String> {
    let bad = || format!("expected FILE:LINE:COL, got `{s}`");
    let mut it = s.rsplitn(3, ':');
    let col = it.next().ok_or_else(bad)?;
    let line = it.next().ok_or_else(bad)?;
    let file = it.next().ok_or_else(bad)?;
    let col: u32 = col.parse().map_err(|_| bad())?;
    let line: u32 = line.parse().map_err(|_| bad())?;
    if file.is_empty() || line == 0 || col == 0 {
        return Err(format!("{}: line and column start at 1", bad()));
    }
    Ok((file.to_owned(), line, col))
}

fn fail_text(json: bool, msg: &str) -> i32 {
    if json {
        println!("{}", json!({ "status": "error", "error": msg }));
    } else {
        eprintln!("rattle-lsp: {msg}");
    }
    1
}

// ---- rename ----

pub fn rename(args: &[String]) -> i32 {
    let o = match parse_opts(args, true) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("rattle-lsp: {e}\nusage: {RENAME_USAGE}");
            return 1;
        }
    };
    if o.help {
        print!("{RENAME_HELP}");
        return 0;
    }
    if o.positional.len() != 2 {
        eprintln!("rattle-lsp: expected FILE:LINE:COL and NEW_NAME\nusage: {RENAME_USAGE}");
        return 1;
    }
    match run_rename(&o) {
        Ok(code) => code,
        Err(e) => fail_text(o.json, &e),
    }
}

fn run_rename(o: &Opts) -> Result<i32, String> {
    let (file_arg, line, col) = split_position(&o.positional[0])?;
    let new_name = &o.positional[1];
    let file = absolute(Path::new(&file_arg))?;
    let roots: Vec<PathBuf> = if o.roots.is_empty() {
        vec![find_root(&file)]
    } else {
        o.roots
            .iter()
            .map(|r| absolute(r))
            .collect::<Result<_, _>>()?
    };
    for r in &roots {
        if !r.is_dir() {
            return Err(format!("root {} is not a directory", display(r)));
        }
    }
    let bytes = fs::read(&file).map_err(|e| format!("cannot read {}: {e}", display(&file)))?;
    let text: Arc<str> = Arc::from(
        String::from_utf8(bytes).map_err(|_| format!("{} is not valid UTF-8", display(&file)))?,
    );
    let li = LineIndex::new(text, PositionEncoding::Utf16);
    let pos = Position::new(line - 1, col - 1);
    let offset = li.offset(pos);
    if li.position(offset) != pos {
        return Err(format!(
            "{line}:{col} is outside {} (a position past the end of a line or file)",
            display(&file)
        ));
    }

    let ide = Ide::new(Config::default());
    ide.scan_blocking(&roots);
    let snap = ide.snapshot();
    let plan = match snap.plan_rename(&file, offset, new_name, ide.config()) {
        Ok(p) => p,
        Err(r) => return Ok(print_refusal(&r, o.json)),
    };

    // Lines of the report.
    let mut edits_json: Vec<Value> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut n_edits = 0usize;
    for fe in &plan.files {
        let text = snap
            .id_of(&fe.path)
            .and_then(|id| snap.file(id))
            .map(|f| f.text.clone())
            .ok_or_else(|| format!("{} is not indexed", display(&fe.path)))?;
        let li = LineIndex::new(text.clone(), PositionEncoding::Utf16);
        for e in &fe.edits {
            let p = li.position(e.span.start);
            let old = text
                .get(e.span.start as usize..e.span.end as usize)
                .unwrap_or("");
            let len = utf16_len(old);
            let (l, c) = (p.line + 1, p.character + 1);
            lines.push(format!(
                "{}:{l}:{c}-{len} {old} -> {}",
                display(&fe.path),
                e.new_text
            ));
            edits_json.push(json!({
                "path": display(&fe.path),
                "line": l,
                "col": c,
                "len": len,
                "old": old,
                "new": e.new_text,
            }));
            n_edits += 1;
        }
    }
    let n_files = plan.files.len();

    if o.apply {
        apply_plan(&ide, &plan, &roots)?;
    }
    if o.json {
        println!(
            "{}",
            json!({
                "status": if o.apply { "applied" } else { "planned" },
                "applied": o.apply,
                "old": plan.old_name,
                "new": plan.new_name,
                "edit_count": n_edits,
                "file_count": n_files,
                "edits": edits_json,
            })
        );
    } else {
        for l in &lines {
            println!("{l}");
        }
        let unit = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
        if o.apply {
            println!(
                "applied: {} in {}",
                unit(n_edits, "edit"),
                unit(n_files, "file")
            );
        } else {
            println!(
                "{} in {} (dry run; pass --apply to write)",
                unit(n_edits, "edit"),
                unit(n_files, "file")
            );
        }
    }
    Ok(0)
}

fn print_refusal(r: &Refusal, json: bool) -> i32 {
    if json {
        let sites: Vec<Value> = r
            .sites
            .iter()
            .map(|s| json!({ "path": display(&s.path), "line": s.line, "shown": s.shown }))
            .collect();
        println!(
            "{}",
            json!({
                "status": "refused",
                "applied": false,
                "refusal": {
                    "kind": kebab(r.kind),
                    "message": r.message(),
                    "sites": sites,
                    "total": r.total,
                },
            })
        );
    } else {
        println!("{}", r.message());
    }
    2
}

/// Writes the plan. Every check runs before the first file is touched; each
/// file is replaced by a rename of a synced temporary file in its own
/// directory. A file reached through a link is written at its real path, and
/// no real file is written twice.
fn apply_plan(ide: &Ide, plan: &RenamePlan, roots: &[PathBuf]) -> Result<(), String> {
    let snap = ide.snapshot();
    let canon_roots: Vec<PathBuf> = roots
        .iter()
        .map(|r| {
            fs::canonicalize(r).map_err(|e| format!("cannot resolve root {}: {e}", display(r)))
        })
        .collect::<Result<_, _>>()?;

    struct Job {
        shown: String,
        real: PathBuf,
        old: Vec<u8>,
        new: Vec<u8>,
        tmp: PathBuf,
    }
    let mut jobs: Vec<Job> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for fe in &plan.files {
        let shown = display(&fe.path);
        let real =
            fs::canonicalize(&fe.path).map_err(|e| format!("cannot resolve {shown}: {e}"))?;
        if !canon_roots.iter().any(|r| real.starts_with(r)) {
            return Err(format!(
                "{shown} resolves outside the roots; nothing written"
            ));
        }
        if !seen.insert(real.clone()) {
            return Err(format!(
                "{shown} is the same file as another file of the plan; nothing written"
            ));
        }
        let indexed = snap
            .id_of(&fe.path)
            .and_then(|id| snap.file(id))
            .map(|f| f.text.clone())
            .ok_or_else(|| format!("{shown} is not indexed"))?;
        let on_disk = fs::read(&real).map_err(|e| format!("cannot read {shown}: {e}"))?;
        if on_disk != indexed.as_bytes() {
            return Err(format!(
                "{shown} changed on disk since it was indexed; nothing written"
            ));
        }
        let new = apply_edits(&indexed, &fe.edits)
            .ok_or_else(|| format!("the edits for {shown} do not fit its text; nothing written"))?;
        let errors_of = |t: &str| match index_text(Arc::from(t), Ext::Rt, ide.config()) {
            Loaded::Indexed(i) => Some(i.errors.len()),
            Loaded::Skipped(_) => None,
        };
        if let (Some(before), Some(after)) = (errors_of(&indexed), errors_of(&new)) {
            if after > before {
                return Err(format!(
                    "the edited {shown} would have more syntax errors ({after}) than before ({before}); nothing written"
                ));
            }
        }
        let name = real
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tmp = real.with_file_name(format!(".{name}.rattle-rename-{}", std::process::id()));
        jobs.push(Job {
            shown,
            real,
            old: on_disk,
            new: new.into_bytes(),
            tmp,
        });
    }

    let cleanup = |jobs: &[Job]| {
        for j in jobs {
            let _ = fs::remove_file(&j.tmp);
        }
    };
    for j in &jobs {
        let res = (|| -> std::io::Result<()> {
            let mut f = fs::File::create(&j.tmp)?;
            f.write_all(&j.new)?;
            f.sync_all()?;
            drop(f);
            fs::set_permissions(&j.tmp, fs::metadata(&j.real)?.permissions())
        })();
        if let Err(e) = res {
            cleanup(&jobs);
            return Err(format!("cannot stage {}: {e}; nothing written", j.shown));
        }
    }
    let mut done: Vec<&Job> = Vec::new();
    for j in &jobs {
        if let Err(e) = fs::rename(&j.tmp, &j.real) {
            let mut problems = Vec::new();
            for d in &done {
                let back = d.real.with_extension("rattle-restore");
                let r = fs::write(&back, &d.old).and_then(|_| fs::rename(&back, &d.real));
                if let Err(e2) = r {
                    problems.push(format!("{}: {e2}", d.shown));
                    let _ = fs::remove_file(&back);
                }
            }
            cleanup(&jobs);
            let mut msg = format!("cannot replace {}: {e}", j.shown);
            if problems.is_empty() {
                msg.push_str("; files already replaced were restored");
            } else {
                msg.push_str(&format!(
                    "; these files could not be restored: {}",
                    problems.join(", ")
                ));
            }
            return Err(msg);
        }
        done.push(j);
    }
    Ok(())
}

// ---- check ----

pub fn check(args: &[String]) -> i32 {
    let o = match parse_opts(args, false) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("rattle-lsp: {e}\nusage: {CHECK_USAGE}");
            return 2;
        }
    };
    if o.help {
        print!("{CHECK_HELP}");
        return 0;
    }
    if o.positional.is_empty() {
        eprintln!("rattle-lsp: expected at least one FILE\nusage: {CHECK_USAGE}");
        return 2;
    }
    match run_check(&o) {
        Ok(code) => code,
        Err(e) => {
            if o.json {
                println!("{}", json!({ "status": "error", "error": e }));
            } else {
                eprintln!("rattle-lsp: {e}");
            }
            2
        }
    }
}

fn run_check(o: &Opts) -> Result<i32, String> {
    let cfg = Config::default();
    let mut findings: Vec<(String, u32, u32, String)> = Vec::new();
    for arg in &o.positional {
        let path = absolute(Path::new(arg))?;
        if path.extension().is_none_or(|e| e != "rt") {
            return Err(format!("{} is not a .rt file", display(&path)));
        }
        let bytes = fs::read(&path).map_err(|e| format!("cannot read {}: {e}", display(&path)))?;
        let text: Arc<str> = Arc::from(
            String::from_utf8(bytes)
                .map_err(|_| format!("{} is not valid UTF-8", display(&path)))?,
        );
        let shown = display(&path);
        match index_text(text.clone(), Ext::Rt, &cfg) {
            Loaded::Indexed(idx) => {
                let li = LineIndex::new(text, PositionEncoding::Utf16);
                for (span, msg) in &idx.errors {
                    let p = li.position(span.start);
                    findings.push((shown.clone(), p.line + 1, p.character + 1, msg.clone()));
                }
            }
            Loaded::Skipped(reason) => {
                findings.push((shown, 1, 1, format!("file not analysed: {reason}")));
            }
        }
    }
    if o.json {
        let list: Vec<Value> = findings
            .iter()
            .map(|(p, l, c, m)| json!({ "path": p, "line": l, "col": c, "severity": "error", "message": m }))
            .collect();
        println!(
            "{}",
            json!({ "status": if findings.is_empty() { "clean" } else { "findings" }, "count": findings.len(), "diagnostics": list })
        );
    } else {
        for (p, l, c, m) in &findings {
            println!("{p}:{l}:{c}: error: {m}");
        }
    }
    Ok(if findings.is_empty() { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_split_from_the_right() {
        assert_eq!(
            split_position("a/b.rt:3:7").unwrap(),
            ("a/b.rt".to_owned(), 3, 7)
        );
        assert_eq!(
            split_position("C:\\x\\b.rt:3:7").unwrap(),
            ("C:\\x\\b.rt".to_owned(), 3, 7)
        );
        assert!(split_position("b.rt:3").is_err());
        assert!(split_position("b.rt:0:1").is_err());
        assert!(split_position("b.rt:x:1").is_err());
    }

    #[test]
    fn kebab_case_kinds() {
        assert_eq!(kebab(RefusalKind::AliasedFile), "aliased-file");
        assert_eq!(kebab(RefusalKind::CandidateUses), "candidate-uses");
    }

    #[test]
    fn absolute_removes_dots() {
        let p = absolute(Path::new("/a/./b/../c")).unwrap();
        assert_eq!(p, PathBuf::from("/a/c"));
    }
}
