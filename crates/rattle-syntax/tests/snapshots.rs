//! Tree snapshots: small hand-written programs and the exact tree that the parser
//! builds for each (`rattle_syntax::debug_tree`, then the errors, one per line).
//!
//! The expected text is in `tests/snapshots/<name>.txt`. After a change that is meant
//! to alter a tree, run with `UPDATE_SNAPSHOTS=1`, and read the diff before keeping it.

use rattle_syntax::{debug_tree, parse};
use std::fs;
use std::path::PathBuf;

fn snapshot(name: &str, source: &str) {
    let parsed = parse(source);
    assert_eq!(
        parsed.syntax().text().to_string(),
        source,
        "{name}: the tree is not lossless"
    );
    let mut shown = debug_tree(&parsed.syntax());
    shown.push_str("errors:\n");
    for error in parsed.errors() {
        shown.push_str(&format!("  {:?} {}\n", error.range, error.message));
    }
    let path: PathBuf = [
        env!("CARGO_MANIFEST_DIR"),
        "tests",
        "snapshots",
        &format!("{name}.txt"),
    ]
    .iter()
    .collect();
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        fs::write(&path, &shown).expect("the snapshot can be written");
        return;
    }
    let expected = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{name}: no snapshot at {}: {e}", path.display()));
    assert_eq!(shown, expected, "{name}: the tree changed");
}

#[test]
fn function_with_contract_clauses() {
    snapshot(
        "contract_clauses",
        "pub fn clamp(x: u8, hi: u8) -> u8\n    requires { hi > 0 }\n    ensures r { r ≤ hi }\n{\n    if x > hi { hi } else { x }\n}\n",
    );
}

#[test]
fn generics_and_where_clause() {
    snapshot(
        "generics_where",
        "fn pair<'a, T: Copy + 'a, const N: usize>(a: &'a [T; N]) -> (T, T) where T: Default { (a[0], T::default()) }\n",
    );
}

#[test]
fn trait_and_impl() {
    snapshot(
        "trait_impl",
        "trait Shape { type Unit; fn area(&self) -> u32; }\nimpl Shape for Square { type Unit = u8; fn area(&self) -> u32 { self.side * self.side } }\n",
    );
}

#[test]
fn enum_and_match() {
    snapshot(
        "enum_match",
        "enum Op { Add, Neg(i32), Mul { a: i32, b: i32 } }\nfn run(op: Op) -> i32 { match op { Op::Add => 0, Op::Neg(x) if x > 0 => -x, Op::Mul { a, b } => a * b, _ => 1 } }\n",
    );
}

#[test]
fn use_trees_and_ghost_imports() {
    snapshot(
        "use_ghost",
        "use std::{io::{self, Read as R}, fmt::*};\nghost { from specs.int use Fits };\nghost total: { ℕ } = { 0 };\n",
    );
}

#[test]
fn macro_rules_and_calls() {
    snapshot(
        "macro_rules",
        "macro_rules! twice { ($e:expr) => { $e + $e }; }\nfn f() -> u8 { twice!(1) }\ntwice! { 2 }\n",
    );
}

#[test]
fn closures_and_async() {
    snapshot(
        "closures_async",
        "async fn load(id: u32) -> u32 { let f = move |x: u32| x + id; let g = async move { f(1) }; g.await }\n",
    );
}

#[test]
fn asm_function() {
    snapshot(
        "asm_fn",
        "asm fn bump(a: u64) -> u64 for \"x86-64-v3\" { lea rax, [rdi + 1] } { 0 }\n",
    );
}

#[test]
fn two_broken_items_among_good_ones() {
    snapshot(
        "broken_items",
        "fn first() -> u8 { 1 }\nstruct Point { x u8 }\nfn second() -> u8 { let = 2; 2 }\nfn third() -> u8 { 3 }\n",
    );
}

#[test]
fn hints_in_arms_and_literals() {
    snapshot(
        "hints",
        "fn f(n: u8) -> u8 { let s = S { #[allow(unused)] a: 1 }; match n { #[allow(unreachable_patterns)] 1 => 1, _ => 0 } }\n",
    );
}

#[test]
fn unclosed_body_among_good_items() {
    snapshot(
        "unclosed_body",
        "fn keep() -> u8 { 1 }\nfn broken() {\n    let x = 1;\nfn after() -> u8 { 2 }\n",
    );
}
