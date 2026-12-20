//! Renaming over small workspaces written to a temp directory: successful
//! renames are checked by applying the edits and indexing the files again, and
//! every refusal has a case.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rattle_ide::resolve::Res;
use rattle_ide::{
    apply_edits, Confidence, Config, FileId, Ide, Refusal, RefusalKind, RenamePlan, Snapshot,
};

struct Ws {
    root: PathBuf,
}

impl Ws {
    fn new(name: &str) -> Ws {
        let root =
            std::env::temp_dir().join(format!("rattle-ide-rename-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let w = Ws { root };
        w.file("MODULE.bazel", "module(name = \"w\")\n");
        w
    }

    /// A library `base` and a binary `app` that depends on it.
    fn two_crates(name: &str, base_lib: &str, app_main: &str) -> Ws {
        let w = Ws::new(name);
        w.file("lib/base/BUILD.bazel", "rattle_library(name = \"base\")\n");
        w.file("lib/base/src/lib.rt", base_lib);
        w.file(
            "app/BUILD.bazel",
            "rattle_binary(name = \"app\", deps = [\"//lib/base\"])\n",
        );
        w.file("app/src/main.rt", app_main);
        w
    }

    fn file(&self, rel: &str, text: &str) -> &Ws {
        let p = self.root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
        self
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn text(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).unwrap()
    }

    fn ide(&self) -> Ide {
        self.ide_with(Config::default())
    }

    fn ide_with(&self, cfg: Config) -> Ide {
        let ide = Ide::new(cfg);
        ide.scan_blocking(std::slice::from_ref(&self.root));
        ide
    }
}

impl Drop for Ws {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The offset of the `n`th (from 0) occurrence of `needle` in a file's text.
fn at(w: &Ws, rel: &str, needle: &str, n: usize) -> u32 {
    w.text(rel)
        .match_indices(needle)
        .nth(n)
        .unwrap_or_else(|| panic!("{needle:?} #{n} not in {rel}"))
        .0 as u32
}

fn plan(
    w: &Ws,
    ide: &Ide,
    rel: &str,
    needle: &str,
    n: usize,
    new: &str,
) -> Result<RenamePlan, Refusal> {
    let off = at(w, rel, needle, n);
    ide.snapshot()
        .plan_rename(&w.path(rel), off, new, ide.config())
}

fn refused(w: &Ws, ide: &Ide, rel: &str, needle: &str, n: usize, new: &str) -> Refusal {
    match plan(w, ide, rel, needle, n, new) {
        Err(r) => r,
        Ok(p) => panic!("expected a refusal, got edits {p:?}"),
    }
}

fn kind_of(w: &Ws, ide: &Ide, rel: &str, needle: &str, n: usize, new: &str) -> RefusalKind {
    refused(w, ide, rel, needle, n, new).kind
}

/// What the references of a snapshot look like, keyed by file path.
struct Shape {
    errors: usize,
    exact: usize,
    candidate: usize,
    unresolved: usize,
    /// Per file: the resolution of each reference.
    res: BTreeMap<PathBuf, Vec<Res>>,
}

fn shape(snap: &Snapshot) -> Shape {
    let mut s = Shape {
        errors: 0,
        exact: 0,
        candidate: 0,
        unresolved: 0,
        res: BTreeMap::new(),
    };
    for (i, f) in snap.files.iter().enumerate() {
        let (Some(f), Some(fr)) = (f, snap.file_res(FileId(i as u32))) else {
            continue;
        };
        s.errors += f.errors.len();
        for r in &fr.res {
            match r.confidence() {
                Some(Confidence::Exact) => s.exact += 1,
                Some(Confidence::Candidate) => s.candidate += 1,
                Some(Confidence::Unresolved) => s.unresolved += 1,
                None => {}
            }
        }
        if let Some(p) = snap.path(FileId(i as u32)) {
            s.res.insert(p.to_path_buf(), fr.res.clone());
        }
    }
    s
}

/// Applies a plan to the files on disk, scans the workspace again and checks
/// the three properties: no syntax errors, every reference that resolved to the
/// definition still does, and the counts of Exact, Candidate and Unresolved are the same.
fn apply_and_check(w: &Ws, before: &Snapshot, plan: &RenamePlan) -> Arc<Snapshot> {
    let was = shape(before);
    assert_eq!(was.errors, 0, "the fixture has syntax errors");
    let def_path = before.path(plan.def.file).unwrap().to_path_buf();
    for fe in &plan.files {
        let text = fs::read_to_string(&fe.path).unwrap();
        // Sorted and not overlapping.
        for pair in fe.edits.windows(2) {
            assert!(pair[0].span.end <= pair[1].span.start, "{:?}", fe.edits);
        }
        assert!(fe.path.starts_with(&w.root));
        fs::write(&fe.path, apply_edits(&text, &fe.edits).unwrap()).unwrap();
    }
    let ide = w.ide();
    let after = ide.snapshot();
    let now = shape(&after);
    // (a)
    assert_eq!(now.errors, 0, "syntax errors after the rename");
    // (c)
    assert_eq!(
        (now.exact, now.candidate, now.unresolved),
        (was.exact, was.candidate, was.unresolved)
    );
    // (b)
    let new_def = rattle_ide::DefId {
        file: after.id_of(&def_path).unwrap(),
        idx: plan.def.idx,
    };
    assert_eq!(
        after.file(new_def.file).unwrap().def_name(new_def.idx),
        plan.new_name
    );
    let mut checked = 0;
    for (path, list) in &was.res {
        for (ri, r) in list.iter().enumerate() {
            if r.exact_defs().contains(&plan.def) {
                let got = &now.res[path][ri];
                assert_eq!(got.exact_defs(), &[new_def], "{} ref #{ri}", path.display());
                checked += 1;
            }
        }
    }
    assert!(checked > 0 || plan.files.iter().all(|f| f.edits.len() == 1));
    after
}

fn rename_ok(w: &Ws, rel: &str, needle: &str, n: usize, new: &str) -> RenamePlan {
    let ide = w.ide();
    let p = plan(w, &ide, rel, needle, n, new).unwrap_or_else(|r| panic!("{}", r.message()));
    apply_and_check(w, &ide.snapshot(), &p);
    p
}

fn edit_count(p: &RenamePlan) -> usize {
    p.files.iter().map(|f| f.edits.len()).sum()
}

// ---- successful renames ----

#[test]
fn local_binding_shadowing_only_renames_its_own_uses() {
    let w = Ws::new("shadow");
    w.file(
        "src/lib.rt",
        "pub fn f(x: u32) -> u32 {\n    let y = x + 1;\n    let x = y * 2;\n    let z = x + y;\n    z\n}\n",
    );
    // The parameter: its definition and the one use before the shadowing `let`.
    let p = rename_ok(&w, "src/lib.rt", "x: u32", 0, "input");
    assert_eq!(edit_count(&p), 2);
    assert!(w.text("src/lib.rt").contains("let y = input + 1;"));
    assert!(w.text("src/lib.rt").contains("let x = y * 2;"));
    // The shadowing binding: its definition and its use.
    let w = Ws::new("shadow2");
    w.file("src/lib.rt", "pub fn f(x: u32) -> u32 {\n    let y = x + 1;\n    let x = y * 2;\n    let z = x + y;\n    z\n}\n");
    let p = rename_ok(&w, "src/lib.rt", "x = y * 2", 0, "doubled");
    assert_eq!(edit_count(&p), 2);
    assert!(w.text("src/lib.rt").contains("let z = doubled + y;"));
    assert!(w.text("src/lib.rt").contains("let y = x + 1;"));
}

#[test]
fn closure_params_labels_and_generic_params() {
    let w = Ws::new("misc");
    w.file(
        "src/lib.rt",
        "pub fn g<T>(items: Vec<T>) -> usize {\n    let f = |item: T| item;\n    'outer: loop {\n        break 'outer;\n    }\n    items.len()\n}\n",
    );
    // `items.len()` is a method call by name: unrelated to the parameter.
    rename_ok(&w, "src/lib.rt", "item: T", 0, "element");
    let w2 = Ws::new("misc2");
    w2.file("src/lib.rt", "pub fn g<T>(a: T) -> T {\n    'outer: loop {\n        break 'outer;\n    }\n    let v: T = a;\n    v\n}\n");
    let p = rename_ok(&w2, "src/lib.rt", "'outer", 0, "'again");
    assert_eq!(edit_count(&p), 2);
    // A label may be given without the quote.
    let w3 = Ws::new("misc3");
    w3.file(
        "src/lib.rt",
        "pub fn g<T>(a: T) -> T {\n    let v: T = a;\n    v\n}\n",
    );
    let p = rename_ok(&w3, "src/lib.rt", "T>", 0, "Item");
    assert_eq!(edit_count(&p), 4);
    assert!(w3
        .text("src/lib.rt")
        .contains("fn g<Item>(a: Item) -> Item"));
}

#[test]
fn item_across_two_crates_with_use_and_reexport() {
    let w = Ws::two_crates(
        "item",
        "pub fn double(x: u32) -> u32 {\n    x + x\n}\n",
        "mod api {\n    pub use base::double;\n    pub use base::double as twice;\n}\nuse base::double;\n\nfn main() -> u32 {\n    let a = double(1);\n    let b = api::double(2);\n    let c = api::twice(3);\n    a + b + c\n}\n",
    );
    let p = rename_ok(&w, "lib/base/src/lib.rt", "double", 0, "dbl");
    let main = w.text("app/src/main.rt");
    // The alias stays and the uses through it are untouched.
    assert!(main.contains("pub use base::dbl as twice;"), "{main}");
    assert!(main.contains("api::twice(3)"), "{main}");
    assert!(main.contains("let a = dbl(1);"), "{main}");
    assert!(main.contains("api::dbl(2)"), "{main}");
    assert_eq!(p.files.len(), 2);
    assert!(p.files.iter().all(|f| !f.edits.is_empty()));
}

#[test]
fn rename_from_a_use_site_reaches_the_definition() {
    let w = Ws::two_crates(
        "usesite",
        "pub struct Point;\npub fn make() -> Point {\n    Point\n}\n",
        "use base::{make, Point};\n\nfn main() {\n    let p: Point = make();\n}\n",
    );
    let p = rename_ok(&w, "app/src/main.rt", "Point", 1, "Pt");
    assert!(edit_count(&p) >= 5);
    assert!(w.text("lib/base/src/lib.rt").contains("pub struct Pt;"));
}

#[test]
fn enum_variant_in_paths_patterns_and_globs() {
    let w = Ws::two_crates(
        "variant",
        "pub enum Shape {\n    Circle(u32),\n    Square,\n}\n",
        "use base::Shape;\nuse base::Shape::*;\n\nfn area(s: Shape) -> u32 {\n    match s {\n        Circle(r) => r,\n        Shape::Square => 4,\n    }\n}\n\nfn make() -> Shape {\n    Square\n}\n",
    );
    let p = rename_ok(&w, "lib/base/src/lib.rt", "Square", 0, "Quad");
    let main = w.text("app/src/main.rt");
    assert!(main.contains("Shape::Quad => 4"), "{main}");
    assert!(main.contains("    Quad\n"), "{main}");
    assert_eq!(edit_count(&p), 3);
}

#[test]
fn field_with_expression_and_pattern_shorthand() {
    let w = Ws::two_crates(
        "field",
        "pub struct Point {\n    pub x: u32,\n    pub y: u32,\n}\n",
        "use base::Point;\n\nfn make(x: u32) -> Point {\n    Point { x, y: 0 }\n}\n\nfn take(p: Point) -> u32 {\n    let Point { x, y } = p;\n    x + y\n}\n\nfn plain(p: Point) -> u32 {\n    let Point { x: a, y: b } = p;\n    a + b\n}\n",
    );
    let p = rename_ok(&w, "lib/base/src/lib.rt", "x:", 0, "px");
    let main = w.text("app/src/main.rt");
    assert!(main.contains("Point { px: x, y: 0 }"), "{main}");
    assert!(main.contains("let Point { px: x, y } = p;"), "{main}");
    assert!(main.contains("let Point { px: a, y: b } = p;"), "{main}");
    assert_eq!(edit_count(&p), 4);
}

#[test]
fn local_bound_by_a_shorthand_expands_the_field() {
    let w = Ws::two_crates(
        "shorthand-local",
        "pub struct Point {\n    pub x: u32,\n    pub y: u32,\n}\n",
        "use base::Point;\n\nfn make(x: u32) -> Point {\n    Point { x, y: 0 }\n}\n\nfn take(p: Point) -> u32 {\n    let Point { x, y } = p;\n    x + y\n}\n\nfn modifiers(p: Point) -> u32 {\n    let Point { mut x, y } = p;\n    x += y;\n    x\n}\n",
    );
    // The parameter used in `Point { x, y: 0 }`.
    rename_ok(&w, "app/src/main.rt", "x: u32", 0, "px");
    let main = w.text("app/src/main.rt");
    assert!(main.contains("fn make(px: u32)"), "{main}");
    assert!(main.contains("Point { x: px, y: 0 }"), "{main}");
    // The binding of the pattern shorthand.
    let w = Ws::two_crates(
        "shorthand-local2",
        "pub struct Point {\n    pub x: u32,\n    pub y: u32,\n}\n",
        "use base::Point;\n\nfn take(p: Point) -> u32 {\n    let Point { x, y } = p;\n    x + y\n}\n\nfn modifiers(p: Point) -> u32 {\n    let Point { mut x, y } = p;\n    x += y;\n    x\n}\n",
    );
    rename_ok(&w, "app/src/main.rt", "x + y", 0, "nx");
    let main = w.text("app/src/main.rt");
    assert!(main.contains("let Point { x: nx, y } = p;"), "{main}");
    assert!(main.contains("nx + y"), "{main}");
    rename_ok(&w, "app/src/main.rt", "x += y", 0, "total");
    let main = w.text("app/src/main.rt");
    assert!(
        main.contains("let Point { x: mut total, y } = p;"),
        "{main}"
    );
    assert!(main.contains("total += y;"), "{main}");
}

#[test]
fn a_module_declared_inline_is_renamed() {
    let w = Ws::two_crates("mod", "pub mod shapes {\n    pub fn area() -> u32 {\n        1\n    }\n}\n", "use base::shapes;\nuse base::shapes::area;\n\nfn main() -> u32 {\n    shapes::area() + area()\n}\n");
    rename_ok(&w, "lib/base/src/lib.rt", "shapes", 0, "figures");
    assert!(w
        .text("app/src/main.rt")
        .contains("figures::area() + area()"));
}

#[test]
fn consts_statics_aliases_traits_and_assoc_fns() {
    let w = Ws::two_crates(
        "kinds",
        "pub const LIMIT: u32 = 3;\npub static NAME: u32 = 4;\npub type Id = u32;\npub trait Shape {}\npub struct S;\nimpl S {\n    pub fn make() -> S {\n        S\n    }\n}\n",
        "use base::{Id, Shape, S, LIMIT, NAME};\n\nfn f<T: Shape>(a: Id) -> u32 {\n    let s = S::make();\n    LIMIT + NAME + a\n}\n",
    );
    for (needle, new) in [
        ("LIMIT", "CAP"),
        ("NAME", "TITLE"),
        ("Id", "Ident"),
        ("Shape", "Form"),
        ("make", "build"),
    ] {
        let w2 = Ws::two_crates(
            "kinds-x",
            &w.text("lib/base/src/lib.rt"),
            &w.text("app/src/main.rt"),
        );
        rename_ok(&w2, "lib/base/src/lib.rt", needle, 0, new);
    }
}

// ---- refusals ----

const BASE: &str = "pub fn double(x: u32) -> u32 {\n    x + x\n}\n";
const APP: &str = "use base::double;\n\nfn main() -> u32 {\n    double(2)\n}\n";

#[test]
fn nothing_to_rename_and_not_a_name() {
    let w = Ws::two_crates("names", BASE, APP);
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "+ x", 0, "y"),
        RefusalKind::NothingToRename
    );
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "fn double", 0, "y"),
        RefusalKind::NotAName
    );
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "u32", 0, "y"),
        RefusalKind::UnresolvedName
    );
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "fn double", 0, "y");
    assert!(
        r.message().starts_with("Rename refused: `fn` is a keyword"),
        "{}",
        r.message()
    );
    // An unknown file.
    let snap = ide.snapshot();
    let r = snap.rename_target(&w.path("nope.rt"), 0).unwrap_err();
    assert_eq!(r.kind, RefusalKind::NothingToRename);
    // Crate names, `use .. as` aliases and the self parameter.
    let w = Ws::two_crates(
        "names2",
        "pub struct S;\nimpl S {\n    pub fn m(&self) -> u32 {\n        1\n    }\n}\n",
        "use base::S as T;\nfn main(s: T) -> u32 {\n    s.m();\n    1\n}\n",
    );
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "app/src/main.rt", "base", 0, "other"),
        RefusalKind::UnsupportedTarget
    );
    assert_eq!(
        kind_of(&w, &ide, "app/src/main.rt", "T;", 0, "U"),
        RefusalKind::NotAName
    );
    let r = refused(&w, &ide, "app/src/main.rt", "T)", 0, "U");
    assert_eq!(r.kind, RefusalKind::NotAName);
    assert!(r.cause.contains("another name"), "{}", r.cause);
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "&self", 0, "x"),
        RefusalKind::NothingToRename
    );
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "self", 0, "x"),
        RefusalKind::NotAName
    );
}

#[test]
fn names_inside_macros_and_contracts_cannot_be_renamed() {
    let w = Ws::two_crates(
        "inside",
        "pub fn double(x: u32) -> u32\n    requires { x > 0 }\n{\n    println!(x);\n    x + x\n}\n",
        APP,
    );
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "x > 0", 0, "y"),
        RefusalKind::InsideMacroOrContract
    );
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "x)", 0, "y"),
        RefusalKind::InsideMacroOrContract
    );
    // Renaming the parameter itself is refused because the contract and the macro mention it.
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "x: u32", 0, "y");
    assert_eq!(r.kind, RefusalKind::TextualMention);
    assert_eq!(r.total, 2);
    assert!(
        r.message().contains("lib/base/src/lib.rt:2"),
        "{}",
        r.message()
    );
}

#[test]
fn ambiguous_shorthand_and_unresolved_names() {
    let w = Ws::two_crates(
        "ambig",
        "pub struct Point {\n    pub x: u32,\n}\n",
        "use base::Point;\n\nfn make(x: u32) -> Point {\n    Point { x }\n}\n\nfn other() -> u32 {\n    missing()\n}\n",
    );
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "app/src/main.rt", "x }", 0, "y"),
        RefusalKind::AmbiguousTarget
    );
    let r = refused(&w, &ide, "app/src/main.rt", "missing", 0, "found");
    assert_eq!(r.kind, RefusalKind::UnresolvedName);
}

#[test]
fn outside_the_workspace_and_indexing_incomplete() {
    let w = Ws::two_crates("outside", BASE, APP);
    let ide = w.ide();
    let other = std::env::temp_dir().join(format!(
        "rattle-ide-rename-outside-{}.rt",
        std::process::id()
    ));
    ide.set_file(
        &other,
        Some(Arc::from(
            "fn solo(a: u32) -> u32 {\n    a\n}\nfn user() -> u32 {\n    solo(1)\n}\n",
        )),
    );
    let snap = ide.snapshot();
    let r = snap.plan_rename(&other, 3, "g", ide.config()).unwrap_err();
    assert_eq!(r.kind, RefusalKind::OutsideWorkspace);
    let r = snap.plan_rename(&other, 29, "g", ide.config()).unwrap_err();
    assert_eq!(r.kind, RefusalKind::OutsideWorkspace);
    // A snapshot made before the scan finished.
    let snap = ide.snapshot();
    let partial = Snapshot::build(
        Some(&snap),
        rattle_ide::snapshot::SnapshotInput {
            files: snap.files.clone(),
            table: &snap.table,
            layout: snap.layout.clone(),
            skipped: snap.skipped.clone(),
            indexing_complete: false,
            other_text: snap.other_text.clone(),
        },
        ide.config(),
    );
    let off = at(&w, "lib/base/src/lib.rt", "double", 0);
    let r = partial
        .plan_rename(&w.path("lib/base/src/lib.rt"), off, "dbl", ide.config())
        .unwrap_err();
    assert_eq!(r.kind, RefusalKind::IndexingIncomplete);
    // A local needs no complete index.
    let off = at(&w, "lib/base/src/lib.rt", "x: u32", 0);
    assert!(partial
        .plan_rename(&w.path("lib/base/src/lib.rt"), off, "n", ide.config())
        .is_ok());
    let _ = fs::remove_file(other);
}

#[test]
fn files_that_are_not_analysed_or_have_errors_block_items_only_when_they_mention_a_name() {
    let w = Ws::two_crates("skipped", BASE, APP);
    w.file(
        "lib/base/src/big.rt",
        &format!("fn filler() {{}}\n// {}\n", "x".repeat(4000)),
    );
    let ide = w.ide_with(Config {
        max_file_bytes: 1000,
        ..Config::default()
    });
    assert_eq!(ide.not_analysed().len(), 1);
    // The over-cap file is scanned: it mentions neither name, so it does not block.
    assert!(plan(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl").is_ok());
    // It mentions the old name.
    w.file(
        "lib/base/src/big.rt",
        &format!("fn filler() {{}}\n// double {}\n", "x".repeat(4000)),
    );
    let ide = w.ide_with(Config {
        max_file_bytes: 1000,
        ..Config::default()
    });
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl");
    assert_eq!(r.kind, RefusalKind::FilesNotAnalysed);
    assert!(
        r.message().contains("lib/base/src/big.rt"),
        "{}",
        r.message()
    );
    // A longer word that merely contains the name does not count.
    w.file(
        "lib/base/src/big.rt",
        &format!(
            "fn filler() {{}}\n// doubled double_it {}\n",
            "x".repeat(4000)
        ),
    );
    let ide = w.ide_with(Config {
        max_file_bytes: 1000,
        ..Config::default()
    });
    assert!(plan(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl").is_ok());
    // It mentions the new name.
    w.file(
        "lib/base/src/big.rt",
        &format!("fn filler() {{}}\n// dbl {}\n", "x".repeat(4000)),
    );
    let ide = w.ide_with(Config {
        max_file_bytes: 1000,
        ..Config::default()
    });
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl");
    assert_eq!(r.kind, RefusalKind::FilesNotAnalysed);
    assert!(
        r.message().contains("new name `dbl`") && r.message().contains("lib/base/src/big.rt"),
        "{}",
        r.message()
    );
    // A file that cannot be scanned blocks.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        w.file(
            "lib/base/src/big.rt",
            &format!("fn filler() {{}}\n// {}\n", "x".repeat(4000)),
        );
        let p = w.path("lib/base/src/big.rt");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = fs::read(&p).is_err();
        let ide = w.ide_with(Config {
            max_file_bytes: 1000,
            ..Config::default()
        });
        let blocked = plan(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl").is_err();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        // Running as root reads anything; then there is nothing to check.
        assert!(!unreadable || blocked, "an unreadable file did not block");
    }
    // The local is only about its own function.
    w.file(
        "lib/base/src/big.rt",
        &format!("fn filler() {{}}\n// double {}\n", "x".repeat(4000)),
    );
    let ide = w.ide_with(Config {
        max_file_bytes: 1000,
        ..Config::default()
    });
    assert!(plan(&w, &ide, "lib/base/src/lib.rt", "x: u32", 0, "n").is_ok());

    // A `.rs` file with syntax errors is not analysed; the text of a skipped file that is open is scanned too.
    let w = Ws::two_crates("rs-errors", BASE, APP);
    w.file("lib/base/src/other.rs", "fn broken( {\n");
    let ide = w.ide();
    assert_eq!(ide.not_analysed().len(), 1);
    assert!(plan(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl").is_ok());
    ide.set_file(
        &w.path("lib/base/src/other.rs"),
        Some(Arc::from("fn broken( { double(1)\n")),
    );
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl");
    assert_eq!(r.kind, RefusalKind::FilesNotAnalysed);
    assert!(
        r.message().contains("lib/base/src/other.rs"),
        "{}",
        r.message()
    );

    let w = Ws::two_crates("errors", BASE, APP);
    w.file("app/src/main.rt", &format!("mod extra;\n{APP}"));
    w.file("app/src/extra.rt", "fn broken( {\n");
    let ide = w.ide();
    // The broken file mentions neither name.
    assert!(plan(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl").is_ok());
    w.file("app/src/extra.rt", "fn broken( { double\n");
    let ide = w.ide();
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl");
    assert_eq!(r.kind, RefusalKind::SyntaxErrors);
    assert!(r.message().contains("app/src/extra.rt"), "{}", r.message());
    w.file("app/src/extra.rt", "fn broken( { dbl\n");
    let ide = w.ide();
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl");
    assert_eq!(r.kind, RefusalKind::SyntaxErrors);
    assert!(r.message().contains("new name `dbl`"), "{}", r.message());
    assert!(plan(&w, &ide, "lib/base/src/lib.rt", "x: u32", 0, "n").is_ok());
    // A syntax error inside the function blocks the local.
    let w = Ws::new("errors2");
    w.file(
        "src/lib.rt",
        "pub fn f(a: u32) -> u32 {\n    let b = (a;\n    b\n}\n",
    );
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "src/lib.rt", "a: u32", 0, "c"),
        RefusalKind::SyntaxErrors
    );
}

#[test]
fn uses_matched_by_name_block_methods_and_fields() {
    let w = Ws::two_crates(
        "cand",
        "pub struct S {\n    pub n: u32,\n}\nimpl S {\n    pub fn get(&self) -> u32 {\n        self.n\n    }\n}\n",
        "use base::S;\n\nfn f(s: S) -> u32 {\n    s.get() + s.n\n}\n",
    );
    let ide = w.ide();
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "get", 0, "fetch");
    assert_eq!(r.kind, RefusalKind::CandidateUses);
    assert!(r.message().contains("app/src/main.rt:4"), "{}", r.message());
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "n:", 0, "count"),
        RefusalKind::CandidateUses
    );
    // The cursor on the use itself says the same.
    assert_eq!(
        kind_of(&w, &ide, "app/src/main.rt", "get", 0, "fetch"),
        RefusalKind::CandidateUses
    );
    // Without any use of the name by type, a method can go.
    let w = Ws::two_crates(
        "cand2",
        "pub struct S;\nimpl S {\n    pub fn get(&self) -> u32 {\n        1\n    }\n}\n",
        "fn main() {}\n",
    );
    rename_ok(&w, "lib/base/src/lib.rt", "get", 0, "fetch");
}

#[test]
fn unresolved_uses_of_the_same_name_block_items() {
    let w = Ws::two_crates(
        "unres",
        BASE,
        "mod m {\n    fn t() -> u32 {\n        double(1)\n    }\n}\nuse base::double;\n",
    );
    let ide = w.ide();
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl");
    assert_eq!(r.kind, RefusalKind::UnresolvedSameName);
    assert!(r.message().contains("app/src/main.rt:3"), "{}", r.message());
}

#[test]
fn text_in_macros_attributes_contracts_and_antt_files_blocks_items() {
    let ws = [
        ("macro", "mod m {\n    fn t() -> u32 {\n        println!(double);\n        1\n    }\n}\nuse base::double;\n"),
        ("attr", "#[note(double)]\nfn t() {}\nuse base::double;\n"),
        ("contract", "fn t() -> u32\n    requires { double > 0 }\n{\n    1\n}\nuse base::double;\n"),
    ];
    for (name, app) in ws {
        let w = Ws::two_crates(name, BASE, app);
        let ide = w.ide();
        let r = refused(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl");
        assert_eq!(
            r.kind,
            RefusalKind::TextualMention,
            "{name}: {}",
            r.message()
        );
        assert!(r.message().contains("app/src/main.rt"), "{}", r.message());
    }
    let w = Ws::two_crates("antt", BASE, APP);
    w.file(
        "lib/base/specs/double.antt",
        "lemma double_ok\n  double x = x + x\n",
    );
    let ide = w.ide();
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl");
    assert_eq!(r.kind, RefusalKind::TextualMention);
    assert!(
        r.message().contains("lib/base/specs/double.antt:2"),
        "{}",
        r.message()
    );
    // A spec file of a crate that cannot see the definition counts too: the workspace is the scope.
    let w = Ws::two_crates("antt2", BASE, APP);
    w.file("solo/BUILD.bazel", "rattle_library(name = \"solo\")\n");
    w.file("solo/src/lib.rt", "pub fn nothing() {}\n");
    w.file("solo/specs/other.antt", "double\n");
    let ide = w.ide();
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl");
    assert_eq!(r.kind, RefusalKind::TextualMention);
    // A spec file that mentions neither name does not block, and the new name counts like the old one.
    let w = Ws::two_crates("antt3", BASE, APP);
    w.file("lib/base/specs/other.antt", "lemma other\n  double_ok x\n");
    let ide = w.ide();
    assert!(plan(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl").is_ok());
    w.file("lib/base/specs/other.antt", "lemma other\n  dbl x\n");
    let ide = w.ide();
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl");
    assert_eq!(r.kind, RefusalKind::TextualMention);
    assert!(
        r.message().contains("new name `dbl`")
            && r.message().contains("lib/base/specs/other.antt:2"),
        "{}",
        r.message()
    );
}

#[test]
fn item_macros_in_the_scope_block_items() {
    let w = Ws::two_crates(
        "incomplete",
        "make_things!();\npub fn double(x: u32) -> u32 {\n    x + x\n}\n",
        APP,
    );
    let ide = w.ide();
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl");
    assert_eq!(r.kind, RefusalKind::IncompleteScope);
    assert!(
        r.message().contains("lib/base/src/lib.rt:1"),
        "{}",
        r.message()
    );
    // A derive on a struct stops its field and variant names from being renamed.
    let w = Ws::two_crates(
        "derive",
        "#[derive(Debug)]\npub struct P {\n    pub a: u32,\n}\n",
        "use base::P;\nfn f() -> P {\n    P { a: 1 }\n}\n",
    );
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "a:", 0, "b"),
        RefusalKind::IncompleteScope
    );
    // The struct itself can go.
    rename_ok(&w, "lib/base/src/lib.rt", "P ", 0, "Q");
}

#[test]
fn new_names_must_be_identifiers() {
    let w = Ws::two_crates("invalid", BASE, APP);
    let ide = w.ide();
    for bad in [
        "fn", "self", "Self", "crate", "1x", "a b", "", "a-b", "_", "r#fn", "'a", "ünï", "true",
        "ghost", "requires",
    ] {
        assert_eq!(
            kind_of(&w, &ide, "lib/base/src/lib.rt", "double", 0, bad),
            RefusalKind::InvalidName,
            "{bad:?}"
        );
    }
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "double", 0, "double"),
        RefusalKind::UnchangedName
    );
    // Locals and labels have their own rules.
    let w = Ws::new("invalid2");
    w.file(
        "src/lib.rt",
        "pub fn f(a: u32) -> u32 {\n    'l: loop {\n        break 'l;\n    }\n    a\n}\n",
    );
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "src/lib.rt", "a: u32", 0, "Upper"),
        RefusalKind::InvalidName
    );
    assert_eq!(
        kind_of(&w, &ide, "src/lib.rt", "'l:", 0, "'static"),
        RefusalKind::InvalidName
    );
    assert_eq!(
        kind_of(&w, &ide, "src/lib.rt", "'l:", 0, "'l"),
        RefusalKind::UnchangedName
    );
    assert!(plan(&w, &ide, "src/lib.rt", "a: u32", 0, "_a").is_ok());
}

#[test]
fn a_new_name_that_exists_in_the_scope_collides() {
    let w = Ws::two_crates(
        "collide",
        "pub fn double(x: u32) -> u32 {\n    x + x\n}\npub fn triple(x: u32) -> u32 {\n    x\n}\npub struct S {\n    pub a: u32,\n    pub b: u32,\n}\npub enum E {\n    A,\n    B,\n}\npub struct Tup(u32);\n",
        "fn main() {}\n",
    );
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "double", 0, "triple"),
        RefusalKind::Collision
    );
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "a:", 0, "b"),
        RefusalKind::Collision
    );
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "A,", 0, "B"),
        RefusalKind::Collision
    );
    // A tuple struct is also a value, so it clashes with a function.
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "double", 0, "Tup"),
        RefusalKind::Collision
    );
    // Another namespace is fine: a braced struct is only a type.
    let w = Ws::two_crates(
        "collide2",
        "pub fn double() {}\npub struct Named {\n    pub a: u32,\n}\n",
        "fn main() {}\n",
    );
    let ide = w.ide();
    assert!(plan(&w, &ide, "lib/base/src/lib.rt", "double", 0, "Named").is_ok());
}

#[test]
fn a_new_name_that_would_capture_or_be_captured_is_refused() {
    let w = Ws::new("capture");
    w.file(
        "src/lib.rs.rt",
        "pub fn f(x: u32) -> u32 {\n    let y = x;\n    let z = y + x;\n    z\n}\npub fn g(a: u32) -> u32 {\n    let b = a;\n    { let c = 1; a + b + c }\n}\n",
    );
    let ide = w.ide();
    // `x` to `y`: the later `y` in `y + x` would read the renamed parameter.
    let r = refused(&w, &ide, "src/lib.rs.rt", "x: u32", 0, "y");
    assert_eq!(r.kind, RefusalKind::Capture);
    assert!(r.message().contains("src/lib.rs.rt:3"), "{}", r.message());
    // `a` to `c`: the inner `c` would capture the use of `a` beside it.
    assert_eq!(
        kind_of(&w, &ide, "src/lib.rs.rt", "a: u32", 0, "c"),
        RefusalKind::Capture
    );
    // A sibling scope's name is no problem.
    assert!(plan(&w, &ide, "src/lib.rs.rt", "x: u32", 0, "fresh").is_ok());
    // Two parameters.
    let w = Ws::new("capture2");
    w.file(
        "src/lib.rt",
        "pub fn f(x: u32, y: u32) -> u32 {\n    x + y\n}\n",
    );
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "src/lib.rt", "x: u32", 0, "y"),
        RefusalKind::Collision
    );
    // A local that would take the name of an item used in its scope.
    let w = Ws::new("capture3");
    w.file(
        "src/lib.rt",
        "fn helper() -> u32 {\n    1\n}\npub fn f(x: u32) -> u32 {\n    x + helper()\n}\n",
    );
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "src/lib.rt", "x: u32", 0, "helper"),
        RefusalKind::Capture
    );
    // The new name is in a contract of the function.
    let w = Ws::new("capture4");
    w.file(
        "src/lib.rt",
        "pub fn f(x: u32, n: u32) -> u32\n    requires { n > 0 }\n{\n    x\n}\n",
    );
    let ide = w.ide();
    let r = refused(&w, &ide, "src/lib.rt", "x: u32", 0, "n");
    assert_eq!(r.kind, RefusalKind::Capture);
}

#[test]
fn file_backed_modules_and_lone_carriage_returns() {
    let w = Ws::two_crates(
        "backed",
        "pub mod shapes;\npub mod wrap {\n    pub mod inner;\n}\n",
        "fn main() {}\n",
    );
    w.file("lib/base/src/shapes.rt", "pub fn area() {}\n");
    w.file("lib/base/src/wrap/inner.rt", "pub fn f() {}\n");
    let ide = w.ide();
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "shapes", 0, "figures");
    assert_eq!(r.kind, RefusalKind::FileBackedModule);
    assert!(
        r.message()
            .contains("file-backed module rename not supported"),
        "{}",
        r.message()
    );
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "wrap", 0, "other"),
        RefusalKind::FileBackedModule
    );

    // A lone carriage return is a syntax error elsewhere in the file; a local only needs its own function to be sound,
    // but its edits would be positioned wrongly, so it is refused.
    let w = Ws::new("cr");
    w.file(
        "src/lib.rt",
        "fn other() {}\r\r\n\n\nfn f(a: u32) -> u32 {\n    a\n}\n",
    );
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "src/lib.rt", "a: u32", 0, "b"),
        RefusalKind::LoneCarriageReturn
    );
    // CRLF is fine.
    let w = Ws::two_crates(
        "crlf",
        BASE,
        "use base::double;\r\n\r\nfn main() -> u32 {\r\n    double(2)\r\n}\r\n",
    );
    rename_ok(&w, "lib/base/src/lib.rt", "double", 0, "dbl");
}

#[test]
fn trait_items_unsupported_kinds_and_forms() {
    let w = Ws::two_crates(
        "traits",
        "pub trait Shape {\n    fn area(&self) -> u32;\n}\npub struct S;\nimpl Shape for S {\n    fn area(&self) -> u32 {\n        1\n    }\n}\nmacro_rules! m { () => {} }\npub fn main() {}\n",
        "fn main() {}\n",
    );
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "area", 0, "size"),
        RefusalKind::TraitMember
    );
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "area", 1, "size"),
        RefusalKind::TraitMember
    );
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "m {", 0, "n"),
        RefusalKind::UnsupportedTarget
    );
    // `main` of the crate root.
    let w = Ws::two_crates("main", "pub fn f() {}\n", "fn main() {}\n");
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "app/src/main.rt", "main", 0, "start"),
        RefusalKind::UnsupportedTarget
    );
    // A raw identifier.
    let w = Ws::two_crates("raw", "pub fn r#type() {}\n", "fn main() {}\n");
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "r#type", 0, "kind"),
        RefusalKind::UnsupportedForm
    );
}

#[test]
fn a_rename_that_changes_how_patterns_parse_fails_verification() {
    let w = Ws::two_crates(
        "verify",
        "pub const FOO: u32 = 1;\npub fn f(a: u32) -> u32 {\n    match a {\n        FOO => 2,\n        _ => 3,\n    }\n}\n",
        "fn main() {}\n",
    );
    let ide = w.ide();
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "FOO", 0, "foo");
    assert_eq!(r.kind, RefusalKind::VerificationFailed, "{}", r.message());
    // Another uppercase name is fine.
    rename_ok(&w, "lib/base/src/lib.rt", "FOO", 0, "BAR");
}

#[test]
fn messages_are_one_sentence_with_at_most_three_examples() {
    let mut app = String::from("use base::get;\n");
    for i in 0..6 {
        app.push_str(&format!("fn t{i}(s: S) -> u32 {{\n    s.get()\n}}\n"));
    }
    let w = Ws::two_crates(
        "message",
        "pub struct S;\nimpl S {\n    pub fn get(&self) -> u32 {\n        1\n    }\n}\n",
        &app,
    );
    let ide = w.ide();
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "get", 0, "fetch");
    assert_eq!(r.total, 6);
    assert_eq!(r.sites.len(), 3);
    let m = r.message();
    assert!(m.starts_with("Rename refused: "), "{m}");
    assert!(m.ends_with("and 3 more)."), "{m}");
    assert_eq!(m.matches('\n').count(), 0);
    assert_eq!(m.matches("app/src/main.rt:").count(), 3, "{m}");
}

#[test]
fn prepare_reports_the_name_without_a_new_name() {
    let w = Ws::two_crates("prepare", BASE, APP);
    let ide = w.ide();
    let snap = ide.snapshot();
    let off = at(&w, "app/src/main.rt", "double", 1) + 2;
    let t = snap
        .prepare_rename(&w.path("app/src/main.rt"), off)
        .unwrap();
    assert_eq!(t.placeholder, "double");
    let text = w.text("app/src/main.rt");
    assert_eq!(&text[t.span.start as usize..t.span.end as usize], "double");
    assert_eq!(t.span.start, at(&w, "app/src/main.rt", "double", 1));
    // At the end of the name counts too.
    assert!(snap
        .prepare_rename(&w.path("app/src/main.rt"), t.span.end)
        .is_ok());
    assert_eq!(
        snap.prepare_rename(&w.path("app/src/main.rt"), 0)
            .unwrap_err()
            .kind,
        RefusalKind::NotAName
    );
    let _ = Path::new("");
}

#[test]
fn lowercase_pattern_names_duplicates_and_labels_in_macros() {
    // A lowercase constant used in a pattern is indexed as a binding, so its uses are unknown.
    let w = Ws::new("lower");
    w.file("src/lib.rt", "pub const limit: u32 = 1;\npub fn f(a: u32) -> u32 {\n    match a {\n        limit => 2,\n        _ => 3,\n    }\n}\n");
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "src/lib.rt", "limit", 0, "cap"),
        RefusalKind::UnsupportedForm
    );
    // A binding renamed to the name of a lowercase constant would start matching it.
    let w = Ws::new("lower2");
    w.file("src/lib.rt", "const limit: u32 = 1;\npub fn f(a: u32) -> u32 {\n    match a {\n        b => b,\n    }\n}\n");
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "src/lib.rt", "b =>", 0, "limit"),
        RefusalKind::Capture
    );
    // The same name where the new name is also bound by the same pattern or parameter list.
    let w = Ws::new("dups");
    w.file(
        "src/lib.rt",
        "pub fn f(x: u32, y: u32) {\n}\npub fn g(t: (u32, u32)) {\n    let (a, b) = t;\n}\n",
    );
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "src/lib.rt", "x: u32", 0, "y"),
        RefusalKind::Collision
    );
    assert_eq!(
        kind_of(&w, &ide, "src/lib.rt", "a, b", 0, "b"),
        RefusalKind::Collision
    );
    // A name imported into another scope that has its own item of the new name.
    let w = Ws::two_crates("dupimport", BASE, "use base::double;\n\nfn dbl() {}\n");
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "double", 0, "dbl"),
        RefusalKind::Collision
    );
    // A label named inside a macro call.
    let w = Ws::new("label");
    w.file(
        "src/lib.rt",
        "pub fn f() {\n    'a: loop {\n        helper!('a);\n        break 'a;\n    }\n}\n",
    );
    let ide = w.ide();
    assert_eq!(
        kind_of(&w, &ide, "src/lib.rt", "'a:", 0, "'b"),
        RefusalKind::TextualMention
    );
    // Two loops that carry the same label are separate definitions.
    let w = Ws::new("label2");
    w.file("src/lib.rt", "pub fn f() {\n    'a: loop {\n        break 'a;\n    }\n    'a: loop {\n        break 'a;\n    }\n}\n");
    let p = rename_ok(&w, "src/lib.rt", "'a:", 0, "'b");
    assert_eq!(edit_count(&p), 2);
}

#[test]
fn a_glob_import_is_captured_by_a_local_item_of_the_new_name() {
    let w = Ws::two_crates("glob", BASE, "use base::*;\n\nfn triple() -> u32 {\n    3\n}\n\nfn main() -> u32 {\n    double(2) + triple()\n}\n");
    let ide = w.ide();
    let r = refused(&w, &ide, "lib/base/src/lib.rt", "double", 0, "triple");
    assert_eq!(r.kind, RefusalKind::Capture, "{}", r.message());
    assert!(r.message().contains("app/src/main.rt:8"), "{}", r.message());
    // Another name goes through, glob and all.
    rename_ok(&w, "lib/base/src/lib.rt", "double", 0, "twice");
    assert!(w.text("app/src/main.rt").contains("twice(2) + triple()"));
}

#[test]
fn methods_and_assoc_items_collide_with_other_impls_of_the_type() {
    let w = Ws::two_crates(
        "assoc",
        "pub struct S;\nimpl S {\n    pub fn make() -> S {\n        S\n    }\n}\nimpl S {\n    pub fn build() -> S {\n        S\n    }\n}\npub struct T;\nimpl T {\n    pub fn build() -> T {\n        T\n    }\n}\n",
        "fn main() {}\n",
    );
    let ide = w.ide();
    // Another impl block of the same type has `build`.
    assert_eq!(
        kind_of(&w, &ide, "lib/base/src/lib.rt", "make", 0, "build"),
        RefusalKind::Collision
    );
    // A different type's `build` is a different item.
    let p = plan(&w, &ide, "lib/base/src/lib.rt", "make", 0, "create");
    assert!(p.is_ok());
}

/// A symbolic link makes one physical file visible under two paths, in two
/// crates. Without a check, a rename from either path misses the uses that
/// go through the other one (and verification passes on the stale copy).
#[cfg(unix)]
#[test]
fn symlinked_file_in_two_crates_is_refused_from_either_path() {
    let w = Ws::new("symlink");
    w.file("lib/base/BUILD.bazel", "rattle_library(name = \"base\")\n");
    w.file(
        "lib/base/src/lib.rt",
        "pub mod shapes;\n\npub fn use_it() -> u32 { shapes::helper() }\n",
    );
    w.file(
        "lib/base/src/shapes.rt",
        "pub fn helper() -> u32 { 1 }\n\npub fn again() -> u32 { helper() }\n",
    );
    w.file(
        "app/BUILD.bazel",
        "rattle_binary(name = \"app\", deps = [\"//lib/base\"])\n",
    );
    w.file(
        "app/src/main.rt",
        "mod util;\n\nfn main() -> u32 { util::helper() }\n",
    );
    std::os::unix::fs::symlink("../../lib/base/src/shapes.rt", w.path("app/src/util.rt")).unwrap();
    let ide = w.ide();
    for rel in ["lib/base/src/shapes.rt", "app/src/util.rt"] {
        let r = refused(&w, &ide, rel, "helper", 0, "assist");
        assert_eq!(r.kind, RefusalKind::AliasedFile, "{}", r.message());
        assert!(r.message().starts_with("Rename refused:"));
        assert!(
            r.message().contains("more than one path"),
            "{}",
            r.message()
        );
    }
    // A local variable lives in one text: still renamed, one path.
    w.file(
        "lib/base/src/shapes.rt",
        "pub fn helper() -> u32 { let a = 1; a }\n",
    );
    let ide = w.ide();
    let p = plan(&w, &ide, "lib/base/src/shapes.rt", "a = 1", 0, "b").unwrap();
    assert_eq!(p.files.len(), 1);
}
