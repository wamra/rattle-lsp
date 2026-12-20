//! The `rename` and `check` subcommands, run as the real binary on temp workspaces.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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
";
const MAIN: &str = "use base::double;

fn main() -> u32 {
    double(3)
}
";

struct Ws {
    root: PathBuf,
}

impl Ws {
    fn new(name: &str) -> Ws {
        let root = std::env::temp_dir().join(format!("rattle-cli-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let w = Ws { root };
        w.write("MODULE.bazel", "module(name = \"w\")\n");
        w.write("lib/base/BUILD.bazel", "rattle_library(name = \"base\")\n");
        w.write("lib/base/src/lib.rt", LIB);
        w.write("lib/base/src/shapes.rt", SHAPES);
        w.write(
            "app/BUILD.bazel",
            "rattle_binary(name = \"app\", deps = [\"//lib/base\"])\n",
        );
        w.write("app/src/main.rt", MAIN);
        w
    }
    fn write(&self, rel: &str, text: &str) {
        let p = self.root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }
    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.path(rel)).unwrap()
    }
    /// `path:line:col` of the `n`th occurrence of `needle`, with a delta in columns.
    fn at(&self, rel: &str, needle: &str, n: usize) -> String {
        let text = self.read(rel);
        let off = text.match_indices(needle).nth(n).unwrap().0;
        let line = text[..off].matches('\n').count() + 1;
        let col = text[..off].rsplit('\n').next().unwrap().chars().count() + 1;
        format!("{}:{line}:{col}", self.path(rel).display())
    }
}

impl Drop for Ws {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn run(args: &[&str], cwd: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rattle-lsp"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn dry_run_prints_edits_and_changes_nothing() {
    let w = Ws::new("dry");
    let pos = w.at("lib/base/src/lib.rt", "double", 0);
    let o = run(&["rename", &pos, "twice"], &w.root);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let s = out(&o);
    assert!(
        s.contains("lib/base/src/lib.rt:4:8-6 double -> twice"),
        "{s}"
    );
    assert!(s.contains("app/src/main.rt:1:11-6 double -> twice"), "{s}");
    assert!(s.contains("app/src/main.rt:4:5-6 double -> twice"), "{s}");
    assert!(s.contains("3 edits in 2 files (dry run"), "{s}");
    assert_eq!(w.read("lib/base/src/lib.rt"), LIB);
    assert_eq!(w.read("app/src/main.rt"), MAIN);
}

#[test]
fn apply_writes_files_that_parse_cleanly() {
    let w = Ws::new("apply");
    let pos = w.at("app/src/main.rt", "double", 1);
    let o = run(&["rename", "--apply", &pos, "twice"], &w.root);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(
        out(&o).contains("applied: 3 edits in 2 files"),
        "{}",
        out(&o)
    );
    assert!(w.read("lib/base/src/lib.rt").contains("pub fn twice("));
    assert_eq!(w.read("app/src/main.rt"), MAIN.replace("double", "twice"));
    let c = run(
        &["check", "lib/base/src/lib.rt", "app/src/main.rt"],
        &w.root,
    );
    assert_eq!(c.status.code(), Some(0), "{}", out(&c));
    assert_eq!(out(&c), "");
    // No temporary file is left behind.
    for dir in ["lib/base/src", "app/src"] {
        for e in fs::read_dir(w.path(dir)).unwrap() {
            let n = e.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!n.contains("rattle-rename"), "{n}");
        }
    }
}

#[test]
fn json_dry_run_is_an_object() {
    let w = Ws::new("json");
    let pos = w.at("lib/base/src/lib.rt", "double", 0);
    let o = run(&["rename", "--json", &pos, "twice"], &w.root);
    assert_eq!(o.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["status"], "planned");
    assert_eq!(v["applied"], false);
    assert_eq!(v["edit_count"], 3);
    assert_eq!(v["file_count"], 2);
    assert_eq!(v["edits"][0]["old"], "double");
    assert_eq!(v["edits"][0]["new"], "twice");
}

#[test]
fn refusal_exits_2_with_the_sentence_and_changes_nothing() {
    let w = Ws::new("refuse");
    let pos = w.at("app/src/main.rt", "main", 0);
    let o = run(&["rename", "--apply", &pos, "start"], &w.root);
    assert_eq!(o.status.code(), Some(2));
    assert!(out(&o).starts_with("Rename refused:"), "{}", out(&o));
    assert_eq!(w.read("app/src/main.rt"), MAIN);
    let j = run(&["rename", "--json", &pos, "start"], &w.root);
    assert_eq!(j.status.code(), Some(2));
    let v: serde_json::Value = serde_json::from_slice(&j.stdout).unwrap();
    assert_eq!(v["status"], "refused");
    assert!(v["refusal"]["message"]
        .as_str()
        .unwrap()
        .starts_with("Rename refused:"));
}

#[test]
fn usage_errors_exit_1() {
    let w = Ws::new("usage");
    assert_eq!(run(&["rename"], &w.root).status.code(), Some(1));
    assert_eq!(
        run(&["rename", "x.rt:1", "n"], &w.root).status.code(),
        Some(1)
    );
    assert_eq!(
        run(&["rename", "--bogus", "x.rt:1:1", "n"], &w.root)
            .status
            .code(),
        Some(1)
    );
    let missing = run(&["rename", "nope.rt:1:1", "n"], &w.root);
    assert_eq!(missing.status.code(), Some(1));
    let help = run(&["rename", "--help"], &w.root);
    assert_eq!(help.status.code(), Some(0));
    assert!(out(&help).contains("--apply"));
}

#[test]
fn a_root_that_does_not_hold_the_file_is_refused() {
    // An explicit --root that does not contain the file: the planner refuses; nothing is written.
    let w = Ws::new("root");
    let other = Ws::new("root-other");
    let pos = w.at("lib/base/src/lib.rt", "double", 0);
    let o = run(
        &[
            "rename",
            "--root",
            other.root.to_str().unwrap(),
            &pos,
            "twice",
        ],
        &w.root,
    );
    assert_eq!(
        o.status.code(),
        Some(2),
        "{}{}",
        out(&o),
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(w.read("lib/base/src/lib.rt"), LIB);
}

#[test]
fn check_prints_syntax_errors() {
    let w = Ws::new("check");
    w.write(
        "lib/base/src/bad.rt",
        "fn fine() -> u32 { 1 }\nfn broken( -> u32 { 2 }\n",
    );
    let o = run(&["check", "lib/base/src/bad.rt"], &w.root);
    assert_eq!(o.status.code(), Some(1));
    let s = out(&o);
    assert!(!s.is_empty());
    for l in s.lines() {
        assert!(l.starts_with("lib/base/src/bad.rt:"), "{l}");
        assert!(l.contains(": error: "), "{l}");
    }
    let j = run(&["check", "--json", "lib/base/src/bad.rt"], &w.root);
    assert_eq!(j.status.code(), Some(1));
    let v: serde_json::Value = serde_json::from_slice(&j.stdout).unwrap();
    assert_eq!(v["status"], "findings");
    assert!(v["count"].as_u64().unwrap() >= 1);
    let ok = run(&["check", "lib/base/src/lib.rt"], &w.root);
    assert_eq!(ok.status.code(), Some(0));
    assert_eq!(run(&["check"], &w.root).status.code(), Some(2));
    assert_eq!(
        run(&["check", "missing.rt"], &w.root).status.code(),
        Some(2)
    );
}

#[cfg(unix)]
#[test]
fn symlinked_file_rename_is_refused_and_nothing_is_written() {
    let w = Ws::new("symlink");
    w.write(
        "app/src/main.rt",
        "mod util;\n\nfn main() -> u32 { util::double(2) }\n",
    );
    std::os::unix::fs::symlink("../../lib/base/src/lib.rt", w.path("app/src/util.rt")).unwrap();
    let pos = w.at("lib/base/src/lib.rt", "double", 0);
    let o = run(&["rename", "--apply", &pos, "twice"], &w.root);
    assert_eq!(o.status.code(), Some(2), "{}", out(&o));
    assert!(out(&o).contains("more than one path"), "{}", out(&o));
    assert_eq!(w.read("lib/base/src/lib.rt"), LIB);
}
