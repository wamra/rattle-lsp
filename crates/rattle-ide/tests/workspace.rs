//! The features over a small two-crate workspace written to a temp directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rattle_ide::{rename_blockers, BlockerKind, Confidence, Config, Ide, SymKind};

const LIB: &str = "pub mod shapes;

/// Twice the number.
pub fn double(x: u32) -> u32
    requires { x > 0 }
{
    x + x
}
";

const SHAPES: &str = "pub struct Point {
    pub x: u32,
}

impl Point {
    pub fn new(x: u32) -> Point {
        Point { x }
    }

    pub fn get(&self) -> u32 {
        self.x
    }
}
";

const MAIN: &str = "use base::double;
use base::shapes::Point;

fn main() -> u32 {
    let p = Point::new(3);
    helper(double(p.x))
}

fn helper(v: u32) -> u32 {
    double(v)
}
";

struct Fixture {
    root: PathBuf,
    ide: Ide,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let root =
            std::env::temp_dir().join(format!("rattle-ide-ws-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let f = Fixture {
            root: root.clone(),
            ide: Ide::new(Config::default()),
        };
        f.write("MODULE.bazel", "module(name = \"w\")\n");
        f.write("lib/base/BUILD.bazel", "rattle_library(name = \"base\")\n");
        f.write("lib/base/src/lib.rt", LIB);
        f.write("lib/base/src/shapes.rt", SHAPES);
        f.write(
            "app/BUILD.bazel",
            "rattle_binary(name = \"app\", deps = [\"//lib/base\"])\n",
        );
        f.write("app/src/main.rt", MAIN);
        f.ide.scan_blocking(&[root]);
        f
    }

    fn write(&self, rel: &str, text: &str) {
        let p = self.root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The offset of the `n`th (from 0) occurrence of `needle`.
fn at(text: &str, needle: &str, n: usize) -> u32 {
    text.match_indices(needle)
        .nth(n)
        .unwrap_or_else(|| panic!("{needle:?} #{n} not in text"))
        .0 as u32
}

fn text_of(p: &Path, span: rattle_ide::Span) -> String {
    let t = fs::read_to_string(p).unwrap();
    t[span.start as usize..span.end as usize].to_owned()
}

#[test]
fn definition_crosses_files_and_crates() {
    let f = Fixture::new("def");
    let snap = f.ide.snapshot();
    assert!(snap.indexing_complete);
    let main = f.path("app/src/main.rt");
    let locs = snap.definition(&main, at(MAIN, "double", 0));
    assert_eq!(locs.len(), 1);
    assert_eq!(locs[0].path, f.path("lib/base/src/lib.rt"));
    assert_eq!(text_of(&locs[0].path, locs[0].span), "double");
    // `Point::new` goes through the type to the inherent function in another file.
    let locs = snap.definition(&main, at(MAIN, "new", 0));
    assert_eq!(locs.len(), 1);
    assert_eq!(locs[0].path, f.path("lib/base/src/shapes.rt"));
    assert_eq!(text_of(&locs[0].path, locs[0].span), "new");
    // `mod shapes;` goes to the file.
    let lib = f.path("lib/base/src/lib.rt");
    let locs = snap.definition(&lib, at(LIB, "shapes", 0));
    assert_eq!(locs.len(), 1);
    assert_eq!(locs[0].path, f.path("lib/base/src/shapes.rt"));
}

#[test]
fn references_include_every_use() {
    let f = Fixture::new("refs");
    let snap = f.ide.snapshot();
    let lib = f.path("lib/base/src/lib.rt");
    let refs = snap.references(&lib, at(LIB, "double", 0), true);
    let in_main = refs
        .iter()
        .filter(|r| r.loc.path == f.path("app/src/main.rt"))
        .count();
    assert_eq!(in_main, 3, "{refs:?}");
    assert!(refs.iter().any(|r| r.loc.path == lib));
    assert!(refs.iter().all(|r| r.confidence == Confidence::Exact));
    let without = snap.references(&lib, at(LIB, "double", 0), false);
    assert_eq!(without.len(), refs.len() - 1);
}

#[test]
fn a_method_call_is_a_candidate() {
    let f = Fixture::new("cand");
    let main = f.path("app/src/main.rt");
    let text = format!("{MAIN}\nfn other(p: Point) -> u32 {{\n    p.get()\n}}\n");
    f.ide.set_file(&main, Some(Arc::from(text.as_str())));
    let snap = f.ide.snapshot();
    let shapes = f.path("lib/base/src/shapes.rt");
    let refs = snap.references(&shapes, at(SHAPES, "get", 0), false);
    assert!(
        refs.iter()
            .any(|r| r.loc.path == main && r.confidence == Confidence::Candidate),
        "{refs:?}"
    );
    let def = snap.def_at(&shapes, at(SHAPES, "get", 0)).unwrap();
    let blockers = rename_blockers(&snap, def);
    assert!(
        blockers
            .iter()
            .any(|b| b.kind == BlockerKind::CandidateReference),
        "{blockers:?}"
    );
}

#[test]
fn hover_shows_signature_docs_and_contract() {
    let f = Fixture::new("hover");
    let snap = f.ide.snapshot();
    let h = snap
        .hover(&f.path("app/src/main.rt"), at(MAIN, "double", 1))
        .unwrap();
    assert!(
        h.markdown.contains("pub fn double(x: u32) -> u32"),
        "{}",
        h.markdown
    );
    assert!(h.markdown.contains("Twice the number."), "{}", h.markdown);
    assert!(h.markdown.contains("requires { x > 0 }"), "{}", h.markdown);
    assert!(!h.markdown.to_lowercase().contains("candidate"));
    // A candidate says so.
    let main = f.path("app/src/main.rt");
    let text = format!("{MAIN}\nfn other(p: Point) -> u32 {{\n    p.get()\n}}\n");
    f.ide.set_file(&main, Some(Arc::from(text.as_str())));
    let snap = f.ide.snapshot();
    let h = snap.hover(&main, at(&text, ".get", 0) + 1).unwrap();
    assert!(
        h.markdown.to_lowercase().contains("candidate"),
        "{}",
        h.markdown
    );
}

#[test]
fn workspace_symbols_are_fuzzy_and_capped() {
    let f = Fixture::new("ws");
    let snap = f.ide.snapshot();
    let hits = snap.workspace_symbols("dbl", 10);
    assert!(
        hits.iter()
            .any(|s| s.name == "double" && s.kind == SymKind::Function),
        "{hits:?}"
    );
    let all = snap.workspace_symbols("", 2);
    assert!(all.len() <= 2);
    let hits = snap.workspace_symbols("Point", 10);
    assert_eq!(hits.first().map(|s| s.name.as_str()), Some("Point"));
}

#[test]
fn document_symbols_nest_members() {
    let f = Fixture::new("syms");
    let snap = f.ide.snapshot();
    let syms = snap.document_symbols(&f.path("lib/base/src/shapes.rt"));
    let point = syms
        .iter()
        .find(|s| s.name == "Point" && s.kind == SymKind::Struct)
        .unwrap();
    assert!(point
        .children
        .iter()
        .any(|c| c.name == "x" && c.kind == SymKind::Field));
    let imp = syms.iter().find(|s| s.kind == SymKind::Impl).unwrap();
    assert!(imp
        .children
        .iter()
        .any(|c| c.name == "new" && c.kind == SymKind::Method));
}

#[test]
fn call_hierarchy_follows_calls_across_files() {
    let f = Fixture::new("calls");
    let snap = f.ide.snapshot();
    let lib = f.path("lib/base/src/lib.rt");
    let items = snap.prepare_call_hierarchy(&lib, at(LIB, "double", 0));
    assert_eq!(items.len(), 1);
    let incoming = snap.incoming_calls(&items[0]);
    let names: Vec<&str> = incoming.iter().map(|e| e.item.name.as_str()).collect();
    assert!(
        names.contains(&"main") && names.contains(&"helper"),
        "{names:?}"
    );
    let helper = incoming.iter().find(|e| e.item.name == "helper").unwrap();
    assert_eq!(helper.call_sites.len(), 1);
    // And back down from `main`.
    let main = f.path("app/src/main.rt");
    let items = snap.prepare_call_hierarchy(&main, at(MAIN, "main", 0));
    let outgoing = snap.outgoing_calls(&items[0]);
    let names: Vec<&str> = outgoing.iter().map(|e| e.item.name.as_str()).collect();
    assert!(
        names.contains(&"helper") && names.contains(&"double") && names.contains(&"new"),
        "{names:?}"
    );
}

#[test]
fn edits_reindex_one_file() {
    let f = Fixture::new("edit");
    let main = f.path("app/src/main.rt");
    let before = f.ide.snapshot();
    let renamed = MAIN
        .replace("fn helper", "fn assist")
        .replace("helper(", "assist(");
    f.ide.set_file(&main, Some(Arc::from(renamed.as_str())));
    let after = f.ide.snapshot();
    assert!(!Arc::ptr_eq(&before, &after));
    assert!(after
        .workspace_symbols("assist", 5)
        .iter()
        .any(|s| s.name == "assist"));
    assert!(!after
        .workspace_symbols("helper", 5)
        .iter()
        .any(|s| s.name == "helper"));
    // Closing the buffer goes back to the disk text.
    f.ide.set_file(&main, None);
    let back = f.ide.snapshot();
    assert!(back
        .workspace_symbols("helper", 5)
        .iter()
        .any(|s| s.name == "helper"));
}

#[test]
fn syntax_errors_are_diagnostics() {
    let f = Fixture::new("diag");
    let main = f.path("app/src/main.rt");
    f.ide.set_file(&main, Some(Arc::from("fn main( {")));
    let snap = f.ide.snapshot();
    assert!(!snap.diagnostics(&main).is_empty());
    assert!(snap.diagnostics(&f.path("lib/base/src/lib.rt")).is_empty());
}

#[test]
fn rename_blockers_report_textual_mentions_and_unresolved_uses() {
    let f = Fixture::new("blockers");
    let main = f.path("app/src/main.rt");
    let text = format!("{MAIN}\nfn noisy() {{\n    trace!(double);\n    double_it(2);\n    crate::nowhere::double(1);\n}}\n");
    f.ide.set_file(&main, Some(Arc::from(text.as_str())));
    let snap = f.ide.snapshot();
    let lib = f.path("lib/base/src/lib.rt");
    let def = snap.def_at(&lib, at(LIB, "double", 0)).unwrap();
    let blockers = rename_blockers(&snap, def);
    assert!(
        blockers
            .iter()
            .any(|b| matches!(b.kind, BlockerKind::TextualMention(_))
                && b.path.as_deref() == Some(main.as_path())),
        "{blockers:?}"
    );
    assert!(
        blockers
            .iter()
            .any(|b| b.kind == BlockerKind::UnresolvedSameName),
        "{blockers:?}"
    );
    // A plain item with only exact uses has no use-site blockers.
    let helper = snap.def_at(&main, at(&text, "helper", 1)).unwrap();
    let blockers = rename_blockers(&snap, helper);
    assert!(
        !blockers.iter().any(|b| matches!(
            b.kind,
            BlockerKind::CandidateReference | BlockerKind::UnresolvedSameName
        )),
        "{blockers:?}"
    );
}

#[test]
fn indexing_flag_goes_up_after_the_scan() {
    let f = Fixture::new("incomplete");
    let ide = Ide::new(Config::default());
    // Before any scan the flag is down.
    assert!(!ide.indexing_complete());
    ide.scan_blocking(std::slice::from_ref(&f.root));
    assert!(ide.indexing_complete());
}

#[test]
fn truncated_files_never_panic() {
    let f = Fixture::new("fuzz");
    let files = [
        ("lib/base/src/lib.rt", LIB),
        ("lib/base/src/shapes.rt", SHAPES),
        ("app/src/main.rt", MAIN),
    ];
    for (rel, text) in files {
        let p = f.path(rel);
        let mut cut = 0;
        while cut <= text.len() {
            if text.is_char_boundary(cut) {
                let prefix = &text[..cut];
                f.ide.set_file(&p, Some(Arc::from(prefix)));
                let snap = f.ide.snapshot();
                let step = (cut / 7).max(1);
                let mut off = 0;
                while off <= prefix.len() {
                    snap.definition(&p, off as u32);
                    snap.references(&p, off as u32, true);
                    snap.hover(&p, off as u32);
                    snap.prepare_call_hierarchy(&p, off as u32);
                    off += step;
                }
                snap.diagnostics(&p);
                snap.document_symbols(&p);
                snap.workspace_symbols("d", 5);
            }
            cut += 3;
        }
        f.ide.set_file(&p, None);
    }
    // Offsets past the end and inside multi-byte characters are tolerated too.
    let p = f.path("app/src/main.rt");
    f.ide
        .set_file(&p, Some(Arc::from("fn \u{e9}\u{e9}() {}\n")));
    let snap = f.ide.snapshot();
    for off in 0..40 {
        snap.definition(&p, off);
        snap.hover(&p, off);
        snap.references(&p, off, true);
    }
}
