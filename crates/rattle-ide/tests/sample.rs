//! The sample workspace in `examples/sample` parses without errors and
//! resolves across its two crates.

use std::fs;
use std::path::PathBuf;

use rattle_ide::{Confidence, Config, Ide};

fn sample() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples/sample")
}

fn offset(path: &std::path::Path, needle: &str, n: usize) -> u32 {
    let text = fs::read_to_string(path).unwrap();
    text.match_indices(needle).nth(n).unwrap().0 as u32
}

#[test]
fn sample_parses_with_zero_errors() {
    let root = sample().canonicalize().unwrap();
    let ide = Ide::new(Config::default());
    ide.scan_blocking(std::slice::from_ref(&root));
    let snap = ide.snapshot();
    assert!(snap.skipped.is_empty(), "{:?}", snap.skipped);
    let mut files = 0;
    for rel in [
        "geometry/src/lib.rt",
        "geometry/src/shapes.rt",
        "app/src/main.rt",
    ] {
        let p = root.join(rel);
        assert!(snap.id_of(&p).is_some(), "{rel} is not indexed");
        let errors = snap.diagnostics(&p);
        assert!(errors.is_empty(), "{rel}: {errors:?}");
        files += 1;
    }
    assert_eq!(files, 3);
}

#[test]
fn sample_definition_and_references_cross_crates() {
    let root = sample().canonicalize().unwrap();
    let ide = Ide::new(Config::default());
    ide.scan_blocking(std::slice::from_ref(&root));
    let snap = ide.snapshot();
    let lib = root.join("geometry/src/lib.rt");
    let main = root.join("app/src/main.rt");

    // The call `clamp(value, 1, 10)` in the app goes to the definition in geometry.
    let call = offset(&main, "clamp(value", 0);
    let defs = snap.definition(&main, call);
    assert_eq!(defs.len(), 1, "{defs:?}");
    assert_eq!(defs[0].path, lib);

    // References from the definition: the `use` and the call, both exact.
    let def_off = offset(&lib, "clamp", 0);
    let refs = snap.references(&lib, def_off, false);
    let in_main: Vec<_> = refs.iter().filter(|r| r.loc.path == main).collect();
    assert_eq!(in_main.len(), 2, "{refs:?}");
    assert!(in_main.iter().all(|r| r.confidence == Confidence::Exact));

    // A method call resolves to the method of the struct.
    let shapes = root.join("geometry/src/shapes.rt");
    let area_call = offset(&shapes, "rect.area()", 0) + "rect.".len() as u32;
    let defs = snap.definition(&shapes, area_call);
    assert!(!defs.is_empty(), "no definition for the method call");
}
