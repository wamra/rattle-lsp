//! Modules, imports and confidence, over small workspaces in a temp directory.

use std::fs;
use std::path::{Path, PathBuf};

use rattle_ide::{Cause, Config, Ide, NotAnalysedReason, Res, Snapshot};

struct Ws {
    root: PathBuf,
}

impl Ws {
    fn new(name: &str) -> Ws {
        let root =
            std::env::temp_dir().join(format!("rattle-ide-res-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let w = Ws { root };
        w.file("MODULE.bazel", "module(name = \"w\")\n");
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

    fn scan(&self) -> (Ide, std::sync::Arc<Snapshot>) {
        self.scan_with(Config::default())
    }

    fn scan_with(&self, cfg: Config) -> (Ide, std::sync::Arc<Snapshot>) {
        let ide = Ide::new(cfg);
        ide.scan_blocking(std::slice::from_ref(&self.root));
        let snap = ide.snapshot();
        (ide, snap)
    }
}

impl Drop for Ws {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The resolution of the `n`th occurrence (from 0) of `needle` in a file.
fn res_of(snap: &Snapshot, p: &Path, needle: &str, n: usize) -> Res {
    let text = fs::read_to_string(p).unwrap();
    let off = text
        .match_indices(needle)
        .nth(n)
        .unwrap_or_else(|| panic!("{needle:?} #{n}"))
        .0 as u32;
    let id = snap
        .id_of(p)
        .unwrap_or_else(|| panic!("{} not indexed", p.display()));
    let fi = snap.file(id).unwrap();
    let fr = snap.file_res(id).unwrap();
    let ri = fi
        .refs
        .iter()
        .position(|r| r.span.start == off)
        .unwrap_or_else(|| panic!("no reference at {needle:?} #{n}"));
    fr.res[ri].clone()
}

/// Where an exact resolution points: file name and the text of its name.
fn target(snap: &Snapshot, r: &Res) -> (String, String) {
    let Res::Exact(d) = r else {
        panic!("not exact: {r:?}")
    };
    let fi = snap.file(d.file).unwrap();
    let name = fi.slice(fi.defs[d.idx as usize].name).to_owned();
    let file = snap
        .path(d.file)
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    (file, name)
}

#[test]
fn module_files_follow_the_three_layouts() {
    let w = Ws::new("modfiles");
    w.file("c/BUILD.bazel", "rattle_library(name = \"c\")\n");
    w.file(
        "c/src/lib.rt",
        "mod a;\nmod b;\nmod d;\npub use a::from_a;\nuse b::from_b;\nuse d::inner::from_inner;\n",
    );
    w.file("c/src/a.rt", "pub fn from_a() {}\n");
    w.file("c/src/b/mod.rs", "pub fn from_b() {}\n");
    w.file("c/src/d.rt", "pub mod inner;\n");
    w.file("c/src/d/inner.rs", "pub fn from_inner() {}\n");
    let (_ide, snap) = w.scan();
    let lib = w.path("c/src/lib.rt");
    assert_eq!(
        target(&snap, &res_of(&snap, &lib, "from_a", 0)),
        ("a.rt".into(), "from_a".into())
    );
    assert_eq!(
        target(&snap, &res_of(&snap, &lib, "from_b", 0)),
        ("mod.rs".into(), "from_b".into())
    );
    assert_eq!(
        target(&snap, &res_of(&snap, &lib, "from_inner", 0)),
        ("inner.rs".into(), "from_inner".into())
    );
    assert!(snap.tables.unresolved_imports.is_empty());
}

#[test]
fn imports_follow_reexports_renames_globs_and_super() {
    let w = Ws::new("imports");
    w.file("c/BUILD.bazel", "rattle_library(name = \"c\")\n");
    w.file(
        "c/src/lib.rt",
        "mod inner;\npub use inner::deep::Thing as Renamed;\npub use inner::*;\npub mod api { pub use super::Renamed as Again; }\nuse api::Again;\nuse self::inner::top;\nuse crate::inner::deep;\nfn user(a: Again, b: Renamed, c: Plain) { top(); }\n",
    );
    w.file(
        "c/src/inner.rt",
        "pub mod deep;\npub struct Plain;\npub fn top() {}\n",
    );
    w.file(
        "c/src/inner/deep.rs",
        "pub struct Thing;\nuse super::Plain;\nfn f(p: Plain) {}\n",
    );
    let (_ide, snap) = w.scan();
    let lib = w.path("c/src/lib.rt");
    // Renamed chains through `pub use`, a module in another file and `as`.
    assert_eq!(target(&snap, &res_of(&snap, &lib, "Again", 1)).1, "Thing");
    assert_eq!(target(&snap, &res_of(&snap, &lib, "Renamed", 2)).1, "Thing");
    // `Plain` arrives through a glob.
    assert_eq!(target(&snap, &res_of(&snap, &lib, "Plain", 0)).1, "Plain");
    assert_eq!(target(&snap, &res_of(&snap, &lib, "top", 1)).1, "top");
    let deep = w.path("c/src/inner/deep.rs");
    assert_eq!(target(&snap, &res_of(&snap, &deep, "Plain", 1)).1, "Plain");
    assert!(
        snap.tables.unresolved_imports.is_empty(),
        "{:?}",
        snap.tables.unresolved_imports
    );
}

#[test]
fn a_dependency_crate_is_reached_by_name_and_private_items_are_not() {
    let w = Ws::new("deps");
    w.file("base/BUILD.bazel", "rattle_library(name = \"base\")\n");
    w.file("base/src/lib.rt", "pub fn open() {}\nfn hidden() {}\n");
    w.file(
        "app/BUILD.bazel",
        "rattle_binary(name = \"app\", deps = [\"//base\", \"//missing:thing\"])\n",
    );
    w.file(
        "app/src/main.rt",
        "use base::open;\nuse base::hidden;\nuse thing::Gone;\nfn main() { open(); hidden(); }\n",
    );
    let (_ide, snap) = w.scan();
    let main = w.path("app/src/main.rt");
    assert_eq!(target(&snap, &res_of(&snap, &main, "open", 1)).1, "open");
    // A private item of another crate is not visible.
    assert!(matches!(
        res_of(&snap, &main, "hidden", 0),
        Res::Unresolved(_)
    ));
    // A crate named in BUILD but not in the workspace is an external crate, not a typo.
    assert!(matches!(
        res_of(&snap, &main, "thing", 0),
        Res::Unresolved(Cause::ExternalCrate)
    ));
}

#[test]
fn enum_variants_and_associated_items() {
    let w = Ws::new("enums");
    w.file("c/BUILD.bazel", "rattle_library(name = \"c\")\n");
    w.file(
        "c/src/lib.rt",
        "pub enum Color { Red, Green(u8) }\nuse Color::{Red as R, Green};\nuse Color::*;\nimpl Color {\n    pub fn new() -> Color { Color::Red }\n}\nfn f() -> Color { let c = Color::new(); R }\n",
    );
    let (_ide, snap) = w.scan();
    let lib = w.path("c/src/lib.rt");
    assert_eq!(target(&snap, &res_of(&snap, &lib, "Red", 1)).1, "Red");
    assert_eq!(target(&snap, &res_of(&snap, &lib, "R }", 0)).1, "Red");
    assert_eq!(target(&snap, &res_of(&snap, &lib, "new", 1)).1, "new");
    assert_eq!(target(&snap, &res_of(&snap, &lib, "Red", 2)).1, "Red");
}

#[test]
fn locals_shadow_and_scopes_nest() {
    let w = Ws::new("locals");
    w.file("c/BUILD.bazel", "rattle_library(name = \"c\")\n");
    w.file(
        "c/src/lib.rt",
        "fn f(x: u32) -> u32 {\n    let y = x;\n    let x = y + 1;\n    let g = |x: u32| x + y;\n    fn inner() -> u32 { 1 }\n    'a: loop { break 'a; }\n    inner() + x + g(2)\n}\n",
    );
    let (_ide, snap) = w.scan();
    let lib = w.path("c/src/lib.rt");
    let local = |n: usize, needle: &str| {
        let r = res_of(&snap, &lib, needle, n);
        let Res::Exact(d) = r else { panic!("{r:?}") };
        let fi = snap.file(d.file).unwrap();
        (
            fi.defs[d.idx as usize].kind,
            fi.defs[d.idx as usize].name.start,
        )
    };
    let text = fs::read_to_string(&lib).unwrap();
    let pos = |s: &str, n: usize| text.match_indices(s).nth(n).unwrap().0 as u32;
    // `let y = x;` uses the parameter; the later `x` uses the shadowing binding.
    assert_eq!(local(1, "x").1, pos("x: u32", 0));
    assert_eq!(local(5, "x").1, pos("x = y", 0));
    // The closure's own parameter wins inside it, the outer `y` is captured.
    assert_eq!(local(4, "x").1, pos("x: u32", 1));
    assert_eq!(local(2, "y").1, pos("y = x", 0));
    // The inner function and the label.
    assert_eq!(local(1, "inner").1, pos("inner()", 0));
    assert_eq!(local(1, "'a").1, pos("'a:", 0));
}

#[test]
fn items_in_blocks_and_the_prelude() {
    let w = Ws::new("blocks");
    w.file("c/BUILD.bazel", "rattle_library(name = \"c\")\n");
    w.file(
        "c/src/lib.rt",
        "fn f() -> u8 {\n    struct Local(u8);\n    let l = Local(1);\n    l.0\n}\nfn g() -> Option<u8> { None }\n",
    );
    let (_ide, snap) = w.scan();
    let lib = w.path("c/src/lib.rt");
    assert_eq!(target(&snap, &res_of(&snap, &lib, "Local", 1)).1, "Local");
    // Names from a prelude that is not in the tree stay unresolved, and say why.
    assert!(matches!(
        res_of(&snap, &lib, "Option", 0),
        Res::Unresolved(_)
    ));
}

#[test]
fn item_macros_and_derives_make_a_scope_incomplete() {
    let w = Ws::new("macros");
    w.file("c/BUILD.bazel", "rattle_library(name = \"c\")\n");
    w.file(
        "c/src/lib.rt",
        "make_things!(a, b);\nfn f() { made(); }\n#[derive(Debug)]\nstruct S;\n",
    );
    let (_ide, snap) = w.scan();
    let lib = w.path("c/src/lib.rt");
    assert!(matches!(
        res_of(&snap, &lib, "made", 0),
        Res::Unresolved(Cause::MacroScope)
    ));
}

#[test]
fn a_name_in_a_macro_is_a_mention_not_a_reference() {
    let w = Ws::new("tokens");
    w.file("c/BUILD.bazel", "rattle_library(name = \"c\")\n");
    w.file("c/src/lib.rt", "fn target() {}\nfn f() { log!(target); }\n");
    let (_ide, snap) = w.scan();
    let lib = w.path("c/src/lib.rt");
    let id = snap.id_of(&lib).unwrap();
    let fi = snap.file(id).unwrap();
    assert!(fi.mentions.iter().any(|m| fi.slice(m.span) == "target"));
    // Only the declaration and no resolved use of it.
    let refs = snap.references(&lib, 3, false);
    assert!(refs.is_empty(), "{refs:?}");
}

#[test]
fn a_file_outside_every_crate_is_analysed_on_its_own() {
    let w = Ws::new("alone");
    w.file(
        "loose/one.rt",
        "fn helper() {}\nfn main() { helper(); }\nuse sibling::Thing;\n",
    );
    let (_ide, snap) = w.scan();
    let p = w.path("loose/one.rt");
    assert_eq!(target(&snap, &res_of(&snap, &p, "helper", 1)).1, "helper");
    // Its siblings are not known, and that is the stated reason.
    assert!(matches!(
        res_of(&snap, &p, "sibling", 0),
        Res::Unresolved(Cause::OutsideCrate)
    ));
}

#[test]
fn rs_files_in_crates_are_indexed_and_broken_ones_are_reported() {
    let w = Ws::new("rs");
    w.file("c/BUILD.bazel", "rattle_library(name = \"c\")\n");
    w.file("c/src/lib.rt", "mod good;\nmod bad;\nuse good::ok;\n");
    w.file("c/src/good.rs", "pub fn ok() {}\n");
    w.file("c/src/bad.rs", "pub fn broken( {\n");
    let (ide, snap) = w.scan();
    let lib = w.path("c/src/lib.rt");
    assert_eq!(target(&snap, &res_of(&snap, &lib, "ok", 0)).1, "ok");
    let skipped = ide.not_analysed();
    assert!(
        skipped.iter().any(|s| s.path == w.path("c/src/bad.rs")
            && matches!(s.reason, NotAnalysedReason::SyntaxErrors(_))),
        "{skipped:?}"
    );
    // Paths through the broken file say it is not analysed.
    w.file(
        "c/src/lib.rt",
        "mod good;\nmod bad;\nuse bad::nope;\nfn f() { nope(); }\n",
    );
    let (_ide, snap) = w.scan();
    assert!(matches!(
        res_of(&snap, &lib, "nope", 0),
        Res::Unresolved(Cause::NotAnalysed)
    ));
}

#[test]
fn large_files_are_skipped_with_a_reason() {
    let w = Ws::new("large");
    w.file("c/BUILD.bazel", "rattle_library(name = \"c\")\n");
    w.file("c/src/lib.rt", "mod big;\n");
    w.file("c/src/big.rt", &"fn f() {}\n".repeat(100));
    let cfg = Config {
        max_file_bytes: 200,
        ..Config::default()
    };
    let (ide, _snap) = w.scan_with(cfg);
    let skipped = ide.not_analysed();
    assert!(
        skipped.iter().any(|s| s.path == w.path("c/src/big.rt")
            && matches!(s.reason, NotAnalysedReason::TooLarge(_))),
        "{skipped:?}"
    );
}

#[test]
fn deep_nesting_is_capped_not_fatal() {
    let w = Ws::new("deep");
    w.file("c/BUILD.bazel", "rattle_library(name = \"c\")\n");
    let mut text = String::from("fn f() ");
    for _ in 0..3000 {
        text.push('{');
    }
    for _ in 0..3000 {
        text.push('}');
    }
    w.file("c/src/lib.rt", &text);
    let (ide, _snap) = w.scan();
    assert!(ide.indexing_complete());
}

#[test]
fn symlinked_files_count_as_their_target() {
    let w = Ws::new("links");
    w.file("c/BUILD.bazel", "rattle_library(name = \"c\")\n");
    w.file("c/src/lib.rt", "mod shared;\nuse shared::s;\n");
    w.file("elsewhere/shared.rt", "pub fn s() {}\n");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(w.path("elsewhere/shared.rt"), w.path("c/src/shared.rt"))
            .unwrap();
        let (_ide, snap) = w.scan();
        assert_eq!(
            target(&snap, &res_of(&snap, &w.path("c/src/lib.rt"), "s;", 0)).1,
            "s"
        );
    }
}
