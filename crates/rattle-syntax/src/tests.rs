//! Unit tests for the lexer, the parser and the typed layer.

use crate::ast::{self, AstNode};
use crate::SyntaxKind::{self, *};
use crate::{debug_tree, lex, parse, SyntaxNode};

/// Parses and checks the tree reproduces the input.
fn tree(text: &str) -> (SyntaxNode, Vec<String>) {
    let p = parse(text);
    let root = p.syntax();
    assert_eq!(root.text().to_string(), text, "tree is not lossless");
    let errors = p
        .errors()
        .iter()
        .map(|e| format!("{:?} {}", e.range, e.message))
        .collect();
    (root, errors)
}

fn assert_clean(text: &str) -> SyntaxNode {
    let (root, errors) = tree(text);
    assert!(
        errors.is_empty(),
        "unexpected errors {errors:?} for {text:?}\n{}",
        debug_tree(&root)
    );
    root
}

fn nodes(root: &SyntaxNode, kind: SyntaxKind) -> Vec<SyntaxNode> {
    root.descendants().filter(|n| n.kind() == kind).collect()
}

fn count(root: &SyntaxNode, kind: SyntaxKind) -> usize {
    nodes(root, kind).len()
}

/// The kinds of the direct children of `root` that are nodes.
fn top_kinds(root: &SyntaxNode) -> Vec<SyntaxKind> {
    root.children().map(|n| n.kind()).collect()
}

// ---- items ----

#[test]
fn parses_every_item_kind() {
    let text = r#"
//! crate docs
#![allow(unused)]
use std::{collections::HashMap, io::{self, Read as R}, fmt::*};
use ::core::mem;
pub(crate) mod inner { pub fn f() {} }
mod outside;
extern crate alloc as heap;
const MAX: usize = 4;
const _: u8 = 0;
static mut COUNT: u32 = 0;
type Alias<T> = Vec<T>;
#[derive(Debug, Clone)]
pub struct Point<T> where T: Copy { pub x: T, y: T }
struct Unit;
struct Pair(pub u8, u8);
enum Shape { Circle(f64), Rect { w: f64, h: f64 }, Empty = 3 }
trait Shown: Sized { type Out; const N: usize; fn show(&self) -> String; }
impl<T: Copy> Shown for Point<T> { type Out = T; const N: usize = 1; fn show(&self) -> String { String::new() } }
impl Point<u8> { unsafe fn raw(&self) {} const fn zero() -> u8 { 0 } async fn later() {} }
extern "C" fn callback(x: i32) -> i32 { x }
unsafe extern "C" { fn puts(s: *const u8) -> i32; safe fn abs(x: i32) -> i32; }
asm fn spin() { }
macro_rules! twice { ($e:expr) => { $e + $e }; }
twice!(1);
ghost { from Std.List use length };
ghost model: { ℕ } = { 0 };
fn main() { println!("{}", 1); }
"#;
    let root = assert_clean(text);
    for kind in [
        USE,
        MODULE,
        EXTERN_CRATE,
        CONST,
        STATIC,
        TYPE_ALIAS,
        STRUCT,
        ENUM,
        TRAIT,
        IMPL,
        EXTERN_BLOCK,
        MACRO_RULES,
        GHOST_USE,
        GHOST_ITEM,
        FN,
        ATTR,
        USE_TREE_LIST,
        RENAME,
        VARIANT,
        WHERE_CLAUSE,
        ABI,
        VISIBILITY,
    ] {
        assert!(
            count(&root, kind) > 0,
            "no {kind:?} in\n{}",
            debug_tree(&root)
        );
    }
    // `twice!(1);` is a macro call item.
    assert!(top_kinds(&root).contains(&MACRO_CALL));
}

#[test]
fn contract_clauses_hold_antt_text() {
    let text = "fn f<T>(x: &mut T, n: usize) -> usize\n    requires { 0 < n }\n    requires* { x.old ≡ x.old }\n    ensures r {\n r ≡ n -- } in a comment\n    }\n    ensures { \"}\" ≡ «a}b» }\n    ghost g: { ℕ }\n    panics_only_if { ⊥ }\n    total_if { forever ≡ false }\n    canceled { n.new ≡ n.old }\n    requires io { io.old ≡ [] }\n    always io { specs.Own (λ calls. length calls ≤ 1) io.log }\n    spec { {- } -} 1 }\n    for \"x86-64-v3\" { 1 }\n{\n    n\n}\n";
    let root = assert_clean(text);
    assert_eq!(count(&root, CONTRACT_CLAUSE), 12);
    assert_eq!(count(&root, CONTRACT_BODY), 12);
    // The body is one node of tokens, not Rattle syntax.
    for body in nodes(&root, CONTRACT_BODY) {
        assert!(body.children().next().is_none());
    }
    let f = ast::Fn::cast(root.first_child().expect("item")).expect("fn");
    let clauses: Vec<_> = f.contract_clauses().collect();
    assert_eq!(clauses[0].keyword().expect("kw").text(), "requires");
    assert_eq!(clauses[2].name().expect("name").text(), "r");
    assert!(clauses[2]
        .body()
        .expect("body")
        .inner_text()
        .contains("in a comment"));
    assert_eq!(f.body().expect("body").syntax().kind(), BLOCK_EXPR);
}

#[test]
fn antt_comment_may_hide_a_brace_that_rattle_would_see() {
    // The `'` below would start a lifetime or a char for the Rattle lexer.
    let text = "fn f()\n    requires {\n x' ≡ y' -- it's a \"quote }\n    }\n    ensures { 1 }\n{ }\nfn g() { }\n";
    let root = assert_clean(text);
    assert_eq!(count(&root, FN), 2);
    assert_eq!(count(&root, CONTRACT_CLAUSE), 2);
}

#[test]
fn contract_body_survives_a_string_that_swallows_the_brace() {
    // An odd number of quotes in an AnTT comment: the Rattle lexer reads a string
    // that runs across the closing brace.
    let text = "fn f()\n    requires {\n 1 -- a \" quote\n    }\n{ 1 }\nfn g() { \"x\" }\n";
    let root = assert_clean(text);
    assert_eq!(count(&root, FN), 2);
}

#[test]
fn loops_and_closures_with_clauses() {
    let root = assert_clean(
        "fn f() { let c = |x: u8| -> u8 requires { 0 < x } { x }; let d = move || 1; let e = async move |a| a; async requires { 1 } { 2 }; }",
    );
    assert_eq!(count(&root, CLOSURE_EXPR), 3);
    assert_eq!(count(&root, CONTRACT_CLAUSE), 2);
}

#[test]
fn generics_where_clauses_and_bounds() {
    assert_clean(
        "fn f<'a, T: 'a + Clone + ?Sized, const N: usize = 3, level l>(x: &'a T) where T: for<'b> Fn(&'b u8) -> u8, 'a: 'static, logic h, l >= 1 { }",
    );
    let root = assert_clean(
        "fn f<T>() -> Vec<Vec<T>> where Vec<Vec<T>>: Sized { let x: Vec<Vec<u8>> = vec![]; }",
    );
    assert_eq!(count(&root, WHERE_PRED), 1);
}

#[test]
fn shifts_and_angle_closers_split() {
    assert_clean(
        "fn f() { let a: Vec<Vec<u8>> = x; let b = a >> 2; let c = a >>= 1; let d: Vec<u8>= v; }",
    );
    let root =
        assert_clean("fn f() { let x = Vec::<Vec<u8>>::new(); let y = <<T as A>::B as C>::D; }");
    assert_eq!(count(&root, GENERIC_ARG_LIST), 2);
}

#[test]
fn types_cover_the_grammar() {
    assert_clean(
        "type A = (u8, &'static mut [u8; 4], *const T, fn(u8, x: u8) -> !, dyn Fn(u8) + Send, impl Iterator<Item = u8>, for<'a> unsafe extern \"C\" fn(&'a u8), _, <T as Tr>::Out, &&u8, &pin mut T, ());",
    );
}

#[test]
fn patterns_cover_the_grammar() {
    let text = "fn f() { match x { A | B => 1, C::D(a, ..) => 2, E { f: 1, g, ref h, mut i, .. } => 3, [a, .., z] => 4, (a, b) => 5, &mut y => 6, 1..=9 => 7, 'a'..='z' => 8, -1 => 9, ref mut z @ Some(_) => 10, w @ 0.. => 11, ..=5 => 12, \"s\" => 13, m!() => 14, _ => 0 } }";
    let root = assert_clean(text);
    for kind in [
        OR_PAT,
        TUPLE_STRUCT_PAT,
        REST_PAT,
        RECORD_PAT,
        SLICE_PAT,
        TUPLE_PAT,
        REF_PAT,
        RANGE_PAT,
        LITERAL_PAT,
        IDENT_PAT,
        WILDCARD_PAT,
    ] {
        assert!(count(&root, kind) > 0, "no {kind:?}");
    }
}

#[test]
fn expressions_cover_the_grammar() {
    assert_clean(
        r#"fn f() {
    let a = if x { 1 } else if y { 2 } else { 3 };
    let b = loop { break 1; };
    'l: while a < b && let Some(c) = d { continue 'l; }
    for i in 0..10 { v[i] += i as u64; }
    let s = S { a, b: 1, ..base };
    let t = (1, 2); let u = (1,); let w = [0; 4]; let z = [1, 2, 3,];
    let r = &mut *p; let q = &&a; let n = -a * !b;
    let m = x.y.0.1.await?;
    let o = unsafe { *p }; let k = const { 1 }; let l = do { 1 } finally { 2 };
    return;
}"#,
    );
}

#[test]
fn precedence_and_associativity() {
    // `1 + 2 * 3 as u8` is `1 + (2 * (3 as u8))`.
    let root = assert_clean("fn f() { 1 + 2 * 3 as u8 }");
    let outer = &nodes(&root, BIN_EXPR)[0];
    assert_eq!(outer.text().to_string(), "1 + 2 * 3 as u8");
    assert_eq!(count(outer, CAST_EXPR), 1);
    assert_eq!(nodes(outer, CAST_EXPR)[0].text().to_string(), "3 as u8");
    // Assignment groups to the right.
    let root = assert_clean("fn f() { a = b = c }");
    let outer = &nodes(&root, BIN_EXPR)[0];
    assert_eq!(count(outer, BIN_EXPR), 2);
    assert_eq!(outer.last_child().expect("rhs").text().to_string(), "b = c");
    // A range is looser than `+`.
    let root = assert_clean("fn f() { 1..a + 1 }");
    assert_eq!(
        top_kinds(&nodes(&root, RANGE_EXPR)[0]),
        vec![LITERAL, BIN_EXPR]
    );
}

#[test]
fn struct_literals_are_not_read_in_conditions() {
    let root = assert_clean(
        "fn f() { if x == y { 1 } else { 2 } while a < b { } match s { _ => S { a: 1 } } }",
    );
    assert_eq!(count(&root, RECORD_EXPR), 1);
}

#[test]
fn statements_blocks_and_macros() {
    let root = assert_clean(
        r#"fn f() {
    let x = 1;
    let Some(y) = z else { return };
    if a { } else { }
    match a { _ => {} }
    foo! { 1 }
    bar!(2);
    baz![3];
    prove! { 1 ≡ 1 }
    #[allow(unused)] let u = 1;
    #[cold] fn nested() { }
    ;
    { 1 }.foo();
    unsafe { 1 }
}"#,
    );
    assert_eq!(count(&root, LET_STMT), 3);
    assert_eq!(count(&root, FN), 2);
    assert_eq!(count(&root, LET_ELSE), 1);
    // `prove!` keeps AnTT text as a contract body.
    let proves = nodes(&root, MACRO_CALL);
    assert!(proves
        .iter()
        .any(|m| m.children().any(|c| c.kind() == CONTRACT_BODY)));
}

#[test]
fn names_and_paths_have_their_own_kinds() {
    let root = assert_clean("use a::b::C; fn f(x: u8) -> a::T { a::b::g(x) }");
    assert_eq!(count(&root, NAME), 2); // f, x
    let paths = nodes(&root, PATH);
    // `a::b::g` is PATH(PATH(PATH(a) :: b) :: g).
    let g = paths
        .iter()
        .find(|p| p.text() == "a::b::g")
        .expect("path a::b::g");
    let path = ast::Path::cast(g.clone()).expect("path");
    assert_eq!(
        path.segment()
            .and_then(|s| s.name_ref())
            .expect("seg")
            .text(),
        "g"
    );
    let q = path.qualifier().expect("qualifier");
    assert_eq!(q.syntax().text().to_string(), "a::b");
    assert!(q.qualifier().expect("q2").qualifier().is_none());
}

#[test]
fn comments_and_whitespace_are_kept() {
    let text = "// c1\nfn /* inner */ f() { } /// doc\n// tail";
    let root = assert_clean(text);
    let comments: Vec<_> = root
        .descendants_with_tokens()
        .filter_map(|e| e.into_token())
        .filter(|t| matches!(t.kind(), LINE_COMMENT | BLOCK_COMMENT | DOC_COMMENT))
        .map(|t| t.kind())
        .collect();
    assert_eq!(
        comments,
        vec![LINE_COMMENT, BLOCK_COMMENT, DOC_COMMENT, LINE_COMMENT]
    );
}

// ---- errors and recovery ----

#[test]
fn garbage_between_items_does_not_hide_later_items() {
    let text = "fn a() { }\n$$$ garbage ) ] ;;;\nstruct S;\nfn b() { }\n";
    let (root, errors) = tree(text);
    assert!(!errors.is_empty());
    let kinds = top_kinds(&root);
    assert_eq!(kinds.iter().filter(|k| **k == FN).count(), 2);
    assert!(kinds.contains(&STRUCT));
    assert!(kinds.contains(&ERROR));
}

#[test]
fn an_unclosed_brace_ends_at_the_next_item_in_column_zero() {
    let text =
        "fn a() {\n    let x = 1;\n\nfn b() { 2 }\nstruct S { x: u8 }\nimpl S { fn g() {} }\n";
    let (root, errors) = tree(text);
    assert!(
        errors.iter().any(|e| e.contains("expected `}`")),
        "{errors:?}"
    );
    let kinds = top_kinds(&root);
    assert_eq!(kinds, vec![FN, FN, STRUCT, IMPL], "{}", debug_tree(&root));
}

#[test]
fn a_broken_statement_does_not_hide_its_function_or_the_next() {
    let text = "fn a() {\n    let x = ;\n    let y = (1 + ;\n    foo(1, 2;\n    bar.;\n}\nfn b() -> u8 { 1 }\n";
    let (root, errors) = tree(text);
    assert!(errors.len() >= 3, "{errors:?}");
    let kinds = top_kinds(&root);
    assert_eq!(kinds, vec![FN, FN], "{}", debug_tree(&root));
    let b = ast::Fn::cast(root.last_child().expect("b")).expect("fn");
    assert_eq!(b.name().expect("name").text(), "b");
    assert!(b.body().is_some());
}

#[test]
fn a_broken_struct_keeps_its_node_and_the_next_item() {
    let text = "struct Point { x u8 }\nfn opaque() -> impl Clone {}\nfn unclosed() {";
    let (root, errors) = tree(text);
    assert!(
        errors.iter().any(|e| e.contains("expected `:`")),
        "{errors:?}"
    );
    assert_eq!(top_kinds(&root), vec![STRUCT, FN, FN]);
}

#[test]
fn stray_closers_and_depth() {
    let (root, errors) = tree("} ) ] fn a() { } }");
    assert!(!errors.is_empty());
    assert_eq!(count(&root, FN), 1);
}

#[test]
fn deep_nesting_degrades_to_an_error_node() {
    for open in [
        "(",
        "[",
        "{",
        "- ",
        "&",
        "if a { ",
        "|x| ",
        "fn f() { ",
        "<",
        "(a, ",
        "match a { b => ",
        "&mut ",
        "[1; ",
    ] {
        let text = format!(
            "fn f() {{ let x = {}1; }}\nfn g() {{ }}",
            open.repeat(20_000)
        );
        let (root, errors) = tree(&text);
        assert!(!errors.is_empty(), "no error for {open:?}");
        assert!(count(&root, ERROR) > 0, "no error node for {open:?}");
    }
    for open in [
        "Vec<", "&", "(", "[", "fn(", "dyn ", "impl ", "*const ", "<",
    ] {
        let text = format!("type T = {}u8;\nfn g() {{ }}", open.repeat(20_000));
        let (root, errors) = tree(&text);
        assert!(!errors.is_empty(), "no error for type {open:?}");
        assert!(count(&root, ERROR) > 0, "no error node for type {open:?}");
    }
    for open in ["(", "[", "&", "Some(", "A | (", "&mut "] {
        let text = format!(
            "fn f() {{ let {}x = 1; }}\nfn g() {{ }}",
            open.repeat(20_000)
        );
        let (root, errors) = tree(&text);
        assert!(!errors.is_empty(), "no error for pattern {open:?}");
        assert!(
            count(&root, ERROR) > 0,
            "no error node for pattern {open:?}"
        );
    }
    // Long chains nest one node per link; they are cut off before the tree is deep.
    let chains = [
        ("1", " + 1"),
        ("a", ".b"),
        ("a", "::b"),
        ("a", " as u8"),
        ("a", "()"),
        ("a", "[0]"),
        ("a", "?"),
        ("a", " .. a"),
    ];
    for (head, unit) in chains {
        let text = format!(
            "fn f() {{ let x = {head}{}; }}\nfn g() {{ }}",
            unit.repeat(50_000)
        );
        let (root, errors) = tree(&text);
        assert!(
            errors.iter().any(|e| e.contains("nested too deeply")),
            "{unit:?}: {:?}",
            &errors[..errors.len().min(3)]
        );
        assert_eq!(count(&root, FN), 2);
    }
    // Token trees nest without recursion.
    let text = format!("m!{}{}", "(".repeat(50_000), ")".repeat(50_000));
    let (_, errors) = tree(&text);
    assert!(errors.len() <= 2);
}

#[test]
fn empty_and_tiny_inputs() {
    for text in [
        "", " ", "\n", "fn", "{", "}", "#", "#[", "'", "\"", "/*", "r#\"", "0x", "é",
    ] {
        let (root, _) = tree(text);
        assert_eq!(root.kind(), SOURCE_FILE);
    }
    assert!(parse("").errors().is_empty());
}

#[test]
fn lexer_errors_are_reported_in_the_tree() {
    let (_, errors) = tree("fn f() { $ }");
    assert!(
        errors
            .iter()
            .any(|e| e.contains("no token starts with this character")),
        "{errors:?}"
    );
    let (_, errors) = tree("fn f() { \"abc }");
    assert!(
        errors.iter().any(|e| e.contains("unterminated string")),
        "{errors:?}"
    );
    let (_, errors) = tree("fn f() { } /* open");
    assert!(
        errors
            .iter()
            .any(|e| e.contains("unterminated block comment")),
        "{errors:?}"
    );
}

// ---- upstream issue 53 (anthropics/rattle#53): inputs that the spec rejects ----
//
// The issue calls these "falsely rejected" and the report may lead to a change of
// the grammar. Until then this parser follows `specs/Hints.antt` and
// `specs/Lookahead.antt`, which reject them, so that it agrees with the compiler.

#[test]
fn issue_53_hint_before_a_quoted_pattern() {
    // Issue 53: `#[allow(..)]` before a char literal pattern is rejected. A hint
    // followed by a quoted token is none, since that token could be a prefix.
    for pattern in ["'a'", "\"s\"", "b'a'", "b\"s\"", "c\"s\"", "r#\"s\"#"] {
        let text = format!(
            "fn f() {{ match c {{ #[allow(unreachable_patterns)] {pattern} => 1, _ => 0 }} }}"
        );
        let (_, errors) = tree(&text);
        assert!(!errors.is_empty(), "no error for {text}");
    }
    // Issue 53: the same hint before a number is accepted ("rightly accepted").
    for pattern in ["1", "-1", "_", "A::B", "x", "(1, 2)"] {
        let text = format!(
            "fn f() {{ match n {{ #[allow(unreachable_patterns)] {pattern} => 1, _ => 0 }} }}"
        );
        assert_clean(&text);
    }
    // Without the hint, the quoted pattern is fine.
    assert_clean("fn f() { match c { 'a' => 1, _ => 0 } }");
}

#[test]
fn issue_53_spec_as_a_bound() {
    // Issue 53: `trait Shown: spec {}` is rejected: `spec {` starts a clause, so the
    // bound list is empty and the trait has no body.
    let (root, errors) = tree("trait Shown: spec {}");
    assert!(!errors.is_empty());
    assert_eq!(count(&root, TRAIT), 1);
    // Issue 53: `spec + Sized` is accepted.
    assert_clean("trait Shown: spec + Sized {}");
}

#[test]
fn issue_53_for_clause_after_impl_trait() {
    // Issue 53: `fn f() -> impl Copy for "x86-64-v3" { .. } { 1 }` is rejected as
    // written in the report; `for "x86-64-v3" {..}` is a clause that takes the braces.
    let (root, errors) = tree("fn f() -> impl Copy for \"x86-64-v3\" { 1 }");
    assert!(!errors.is_empty());
    assert_eq!(count(&root, CONTRACT_CLAUSE), 1);
    // Issue 53: even with a body after the clause, `for` after the bound reads as the
    // start of a `for<..>` bound that lacks its `+`.
    let (_, errors) = tree("fn f() -> impl Copy for \"x86-64-v3\" { 1 } { 1 }");
    assert!(
        errors.iter().any(|e| e.contains("expected `+`")),
        "{errors:?}"
    );
    // Issue 53: the two forms that the report calls rightly accepted.
    assert_clean("fn f() -> impl Copy ensures { 1 } { 1 }");
    assert_clean("fn f() -> u8 for \"x86-64-v3\" { 1 } { 1 }");
}

#[test]
fn hints_stand_before_arms_fields_parameters_and_closures_only() {
    // The hint forms of `specs/Hints.antt`.
    assert_clean(
        "fn f(#[allow(unused)] a: u8) { let x = S { #[warn(c)] y: #[inline] |#[deny(d)] z| z }; \
         match a { #[allow(a)] #[doc = \"x\"] _ => {} } let S { #[allow(u)] q, .. } = x; }",
    );
    for text in [
        // Attributes that are no hints.
        "fn f() { match a { #[cfg(a)] _ => {} } }",
        "fn f() { S { #[inline] y } }",
        "fn f() { g(# |x| x) }",
        "fn f() { g(#[allow(a)] x) }",
        "fn f() { S { #[clippy::a(kr\"a\")] y } }",
        "fn f() { S { #[allow::a] y } }",
        "fn f() { S { #[allow(a), total] y } }",
        "fn f() { S { #[clippy::prelude::v1::test] y } }",
        "fn f() { #[cfg(a)] let x = 1; }",
        "fn f() { #[allow(a)] 'x'.f(); }",
    ] {
        let (_, errors) = tree(text);
        assert!(!errors.is_empty(), "no error for {text}");
    }
    // A hint or another attribute may stand before an item in a body.
    assert_clean("fn f() { #[allow(a)] #[derive(Clone)] struct S; }");
}

// ---- the typed layer ----

#[test]
fn typed_accessors() {
    let text = "mod m { pub fn f<T>(&self, a: u8, (b, c): (u8, u8)) -> u8 where T: Copy requires { a } { g(a).h::<u8>(1) } }\nstruct S<T> { x: T, y: u8 }\nstruct P(u8);\nenum E { A, B(u8), C { z: u8 } }\ntrait Tr { fn t(); }\nimpl Tr for S<u8> { fn t() {} }\nimpl S<u8> { }\nuse a::{b, c as d, e::*};\nmacro_rules! mm { () => {} }\nmm!{}\n";
    let root = assert_clean(text);
    let file = ast::SourceFile::cast(root).expect("file");
    let items: Vec<_> = file.items().collect();
    assert_eq!(items.len(), 10);

    let ast::Item::Module(m) = &items[0] else {
        panic!("module")
    };
    assert_eq!(m.name().expect("name").text(), "m");
    let ast::Item::Fn(f) = m.item_list().expect("list").items().next().expect("fn") else {
        panic!("fn")
    };
    assert_eq!(f.name().expect("name").text(), "f");
    assert!(f.visibility().is_some());
    let params = f.param_list().expect("params");
    assert!(params.self_param().is_some());
    assert_eq!(params.params().count(), 2);
    assert_eq!(
        params
            .params()
            .next()
            .and_then(|p| p.ty())
            .expect("ty")
            .syntax()
            .text()
            .to_string(),
        "u8"
    );
    assert_eq!(
        f.ret_type()
            .and_then(|r| r.ty())
            .expect("ret")
            .syntax()
            .text()
            .to_string(),
        "u8"
    );
    assert!(f.where_clause().is_some());
    assert_eq!(f.contract_clauses().count(), 1);
    let body = f.body().expect("body");
    let call = body
        .syntax()
        .descendants()
        .find_map(ast::MethodCallExpr::cast)
        .expect("method call");
    assert_eq!(call.name_ref().expect("name").text(), "h");
    assert_eq!(call.arg_list().expect("args").args().count(), 1);
    let inner = ast::CallExpr::cast(call.receiver().expect("recv").syntax().clone()).expect("call");
    assert_eq!(
        inner.callee().expect("callee").syntax().text().to_string(),
        "g"
    );

    let ast::Item::Struct(s) = &items[1] else {
        panic!("struct")
    };
    assert_eq!(s.name().expect("name").text(), "S");
    assert_eq!(s.record_field_list().expect("fields").fields().count(), 2);
    let ast::Item::Struct(p) = &items[2] else {
        panic!("struct")
    };
    assert_eq!(p.tuple_field_list().expect("fields").fields().count(), 1);
    let ast::Item::Enum(e) = &items[3] else {
        panic!("enum")
    };
    assert_eq!(e.variant_list().expect("variants").variants().count(), 3);
    let ast::Item::Trait(t) = &items[4] else {
        panic!("trait")
    };
    assert_eq!(t.assoc_item_list().expect("members").items().count(), 1);
    let ast::Item::Impl(i) = &items[5] else {
        panic!("impl")
    };
    assert_eq!(
        i.trait_ty().expect("trait").syntax().text().to_string(),
        "Tr"
    );
    assert_eq!(
        i.self_ty().expect("self").syntax().text().to_string(),
        "S<u8>"
    );
    let ast::Item::Impl(inherent) = &items[6] else {
        panic!("impl")
    };
    assert!(inherent.trait_ty().is_none());
    assert_eq!(
        inherent
            .self_ty()
            .expect("self")
            .syntax()
            .text()
            .to_string(),
        "S<u8>"
    );
    let ast::Item::Use(u) = &items[7] else {
        panic!("use")
    };
    let tree = u.use_tree().expect("tree");
    let list: Vec<_> = tree.use_tree_list().expect("list").use_trees().collect();
    assert_eq!(list.len(), 3);
    assert!(list[1].rename().is_some());
    assert!(list[2].is_glob());
    let ast::Item::MacroRules(r) = &items[8] else {
        panic!("macro_rules")
    };
    assert_eq!(r.name().expect("name").text(), "mm");
    let ast::Item::MacroCall(c) = &items[9] else {
        panic!("macro call")
    };
    assert_eq!(
        c.path()
            .and_then(|p| p.segment())
            .and_then(|s| s.name_ref())
            .expect("n")
            .text(),
        "mm"
    );
}

// ---- robustness ----

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % (n as u64)).unwrap_or(0)
    }
}

const SOUP: &[&str] = &[
    "fn",
    "struct",
    "enum",
    "trait",
    "impl",
    "mod",
    "use",
    "pub",
    "const",
    "static",
    "type",
    "unsafe",
    "async",
    "extern",
    "ghost",
    "requires",
    "ensures",
    "total_if",
    "let",
    "if",
    "else",
    "match",
    "while",
    "for",
    "loop",
    "return",
    "break",
    "move",
    "where",
    "dyn",
    "as",
    "in",
    "mut",
    "ref",
    "self",
    "Self",
    "crate",
    "super",
    "macro_rules",
    "!",
    "x",
    "y",
    "Foo",
    "'a",
    "'b'",
    "1",
    "2.5",
    "\"s\"",
    "r#\"r\"#",
    "b'c'",
    "(",
    ")",
    "[",
    "]",
    "{",
    "}",
    "<",
    ">",
    "<<",
    ">>",
    "&",
    "&&",
    "|",
    "||",
    "::",
    ":",
    ";",
    ",",
    ".",
    "..",
    "..=",
    "=",
    "==",
    "=>",
    "->",
    "+",
    "-",
    "*",
    "/",
    "#",
    "#[",
    "@",
    "?",
    "$",
    "é",
    "//c\n",
    "/*",
    "*/",
    "\n",
    " ",
    "  ",
    "\"",
    "'",
];

#[test]
fn random_token_soup_never_panics_and_is_lossless() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    for _ in 0..4000 {
        let len = rng.below(60);
        let mut text = String::new();
        for _ in 0..len {
            text.push_str(SOUP[rng.below(SOUP.len())]);
            if rng.below(3) > 0 {
                text.push(' ');
            }
        }
        let p = parse(&text);
        assert_eq!(p.syntax().text().to_string(), text, "soup: {text:?}");
        let lexed: String = lex(&text).iter().map(|t| &text[t.range]).collect();
        assert_eq!(lexed, text);
    }
}

#[test]
fn mutated_programs_never_panic_and_are_lossless() {
    let base = "pub fn f<T: Copy>(a: &mut T, b: Vec<u8>) -> T\n    requires { a > 0 }\n    ensures r { r ≡ a }\n{\n    let x = a.b::<u8>(1) + c[0] as u64;\n    match x { Some(v) if v > 1 => v, _ => 0 }\n    for i in 0..n { if i == 2 { break; } }\n}\nimpl<T> Tr for S<T> { fn g(&self) {} }\nstruct S { a: u8, b: (u8, u8) }\nmacro_rules! m { ($x:expr) => { $x }; }\n";
    let chars: Vec<char> = base.chars().collect();
    let mut rng = Rng(0x1234_5678_9abc_def1);
    for _ in 0..3000 {
        let mut text: Vec<char> = chars.clone();
        for _ in 0..1 + rng.below(4) {
            let at = rng.below(text.len().max(1));
            match rng.below(3) {
                0 => {
                    let end = (at + 1 + rng.below(12)).min(text.len());
                    text.drain(at..end);
                }
                1 => {
                    let end = (at + 1 + rng.below(12)).min(text.len());
                    let piece: Vec<char> = text[at..end].to_vec();
                    let to = rng.below(text.len() + 1);
                    for (offset, c) in piece.into_iter().enumerate() {
                        text.insert((to + offset).min(text.len()), c);
                    }
                }
                _ => {
                    let token = SOUP[rng.below(SOUP.len())];
                    for (offset, c) in token.chars().enumerate() {
                        text.insert((at + offset).min(text.len()), c);
                    }
                }
            }
        }
        let text: String = text.into_iter().collect();
        let p = parse(&text);
        assert_eq!(p.syntax().text().to_string(), text);
    }
}

/// Bodies that the compiler's own syntax tests (`compiler/syntax/tests/src/errors.rt`)
/// reject.
#[test]
fn official_mistakes_are_reported() {
    for body in [
        "{ a b }",
        "{ f(a b) }",
        "{ a..b..c }",
        "{ m! a }",
        "{ &pin a }",
        "{ const A: u8 = 1 }",
        "{ a + }",
        "{ let + }",
        "{ a as 1 }",
        "{ a < b == c }",
        "{ a \u{2264} b }",
        "{ a /* /* */ }",
        "{ let S { a @ 1 } }",
    ] {
        let (_, errors) = tree(&format!("fn f() {body}"));
        assert!(!errors.is_empty(), "no error for {body}");
    }
}

/// The number of nodes on the longest path from `root` to a leaf.
fn height(root: &SyntaxNode) -> usize {
    let mut depth = 0usize;
    let mut tallest = 0usize;
    for event in root.preorder_with_tokens() {
        match event {
            rowan::WalkEvent::Enter(_) => {
                depth += 1;
                tallest = tallest.max(depth);
            }
            rowan::WalkEvent::Leave(_) => depth -= 1,
        }
    }
    tallest
}

#[test]
fn nesting_and_long_chains_together_stay_shallow() {
    // 80 levels of parentheses, each followed by a 999-link chain: one node per
    // link would make a tree 80,000 deep, which overflows the stack when dropped.
    let chain = ".b".repeat(999);
    let text = format!(
        "fn f() {{ let x = {}a{}; }}\nfn g() {{ }}",
        "(".repeat(80),
        format!("{chain})").repeat(80)
    );
    let (root, errors) = tree(&text);
    assert!(
        errors.iter().any(|e| e.contains("nested too deeply")),
        "{:?}",
        &errors[..errors.len().min(3)]
    );
    assert!(height(&root) <= 1100, "height {}", height(&root));
    assert_eq!(count(&root, FN), 2);
    // Path, call and binary chains at every level.
    let unit = "a::b.c()[0] + a::b.c()[0]";
    let chain = ".m()".repeat(300);
    let text = format!(
        "fn f() {{ let x = {}{unit}{chain};{} }}\nfn g() {{ }}",
        "foo(".repeat(90),
        ")".repeat(90)
    );
    let (root, _) = tree(&text);
    assert!(height(&root) <= 1100, "height {}", height(&root));
    // A realistic long chain is not cut.
    let text = format!("fn f() {{ let x = {}; }}", vec!["a"; 400].join(" + "));
    assert_clean(&text);
}

#[test]
fn modifiers_and_abis_follow_the_spec() {
    assert_clean("pub final const async unsafe fn f() {} unsafe extern \"C\" fn g() {} const unsafe fn h() {}");
    for text in [
        "unsafe async fn f() {}",
        "extern fn f() {}",
        "extern { }",
        "type T = extern fn();",
        "async const fn f() {}",
    ] {
        let (_, errors) = tree(text);
        assert!(!errors.is_empty(), "no error for {text}");
    }
    assert_clean("use ::{a, b}; use ::*; use ::a::*;");
}

#[test]
fn bound_lists_need_pluses() {
    let (_, errors) = tree("fn f() -> impl Copy for \"x86-64-v3\" { 1 } { 1 }");
    assert!(
        errors.iter().any(|e| e.contains("expected `+`")),
        "{errors:?}"
    );
    let (_, errors) = tree("fn f() -> impl Copy for \"x86-64-v3\" { 1 }");
    assert!(!errors.is_empty());
    assert_clean("fn f() -> impl Copy + for<'a> Fn(&'a u8) { 1 }");
}

// ---- strictness: what the compiler's goldens show ----

#[test]
fn forbidden_characters_are_errors_everywhere() {
    for text in [
        "// a \u{7} bell\nfn f() {}",
        "fn f() { \"\u{1}\" }",
        "fn f() {} // lone \r carriage return",
        "/* \u{202e} */ fn f() {}",
        "fn f() {} // \u{200b}",
        "fn f() {} // \u{85}",
    ] {
        let (_, errors) = tree(text);
        assert!(
            errors
                .iter()
                .any(|e| e.contains("can't hold this character")),
            "{text:?}: {errors:?}"
        );
    }
    // Layout is fine: a tab, a line feed, a carriage return before a line feed.
    assert_clean("fn f() {\r\n\t}\n");
}

#[test]
fn text_that_is_no_token_is_an_error_in_a_token_tree_except_for_macros_and_antt() {
    let (_, errors) = tree("fn f() { call!(a ` b); }");
    assert!(
        errors.iter().any(|e| e.contains("no token starts")),
        "{errors:?}"
    );
    let (_, errors) = tree("unsafe extern \"C\" { macro_rules! m { ` } }");
    assert!(
        errors.iter().any(|e| e.contains("no token starts")),
        "{errors:?}"
    );
    // `$` and `~` are tokens to a macro; AnTT text is not read as tokens.
    assert_clean("macro_rules! m { ($x:expr) => { $x ~ $x }; }");
    assert_clean(
        "macro_rules! m { ($n:ident) => { fn $n(a: u8) requires { a \u{2264} $n' } { a } }; }",
    );
}

#[test]
fn a_body_ends_where_the_brace_scan_says() {
    // An unclosed body is reported at its brace.
    let (_, errors) = tree("fn f() {\nfn g() {}\n");
    assert!(
        errors.iter().any(|e| e.contains("never closed")),
        "{errors:?}"
    );
    // AnTT text cannot run past its body: its line comment hides the `}` that
    // closes the body for the compiler.
    let (_, errors) = tree("fn f() { prove! { -- }}\n}\nfn g() {}\n");
    assert!(
        errors.iter().any(|e| e.contains("never closed")),
        "{errors:?}"
    );
    // A body that, read inside, ends before the brace scan's end: the rest is no
    // part of it.
    let (_, errors) =
        tree("fn f() { prove! { {- { -} 1 }; }\n\nfn g() {}\nfn h() { prove! { {- } -} 1 }; }\n");
    assert!(
        errors.iter().any(|e| e.contains("end of the body")),
        "{errors:?}"
    );
    // Strings and comments hide braces from the scan, as they do for the lexer.
    assert_clean("fn f() { let s = \"}\"; /* } */ // }\n let c = '}'; let r = r#\"}\"#; }\n");
}

#[test]
fn an_item_in_a_body_needs_its_end() {
    let (_, errors) = tree("fn main() {\n    struct S\n}\n");
    assert!(
        errors.iter().any(|e| e.contains("no `;` or braces")),
        "{errors:?}"
    );
    assert_clean("fn main() { struct S; enum E { A } const C: u8 = 1; impl S {} use a::b; }");
}

#[test]
fn antt_text_of_several_lines_starts_below_its_brace() {
    let (_, errors) = tree("fn f() ensures { do a\n b };");
    assert!(
        errors.iter().any(|e| e.contains("must start below")),
        "{errors:?}"
    );
    assert_clean("fn f() ensures {\n  do a\n     b\n} {}");
    assert_clean("fn f() ensures {\r\n  a\r\n} {}");
    assert_clean("fn f() ensures { a b } {}");
}

#[test]
fn a_function_type_may_name_its_inputs_with_an_underscore() {
    assert_clean("type F = fn(a: u8, _: u8);");
    let (_, errors) = tree("type T = (a: u8,);");
    assert!(!errors.is_empty());
}

#[test]
fn many_items_in_one_body_are_read_in_linear_time() {
    // Each item in a body is delimited without reading the rest of the body.
    let items = "    struct S;\n".repeat(20_000);
    let text = format!("fn f() {{\n{items}}}\n");
    let started = std::time::Instant::now();
    let (_, errors) = tree(&text);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
}
