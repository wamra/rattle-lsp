//! A tolerant scanner for the rule calls in `BUILD.bazel` files.
//!
//! It is not a Starlark parser. It tokenises the text (comments and strings
//! handled), finds calls of the rules that define crates, and reads the
//! literal arguments it needs. Anything it cannot read is reported as
//! incomplete rather than guessed.

/// The rules whose `name` is a crate (upstream `bazel/rules.bzl`,
/// `tests/defs.bzl`, `compiler/test-harness/defs.bzl`).
const CRATE_RULES: &[&str] = &[
    "rattle_library",
    "rattle_binary",
    "program_test",
    "printing_test",
];

/// One rule call that defines a crate.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rule {
    /// The rule function, such as `rattle_library`.
    pub rule: String,
    /// The target name.
    pub name: String,
    /// The labels in `deps`, as written.
    pub deps: Vec<String>,
    /// `deps` has parts that are not string literals, so some are unknown.
    pub deps_incomplete: bool,
    /// The globs or files in `srcs`, if the rule gives them.
    pub srcs: Option<Vec<String>>,
    /// The `root` attribute.
    pub root: Option<String>,
    /// `uses_core = False` turns the implicit dependency on core off.
    pub uses_core: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Punct(char),
}

fn tokenize(text: &str) -> Vec<Tok> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'"' | b'\'' => {
                let triple = b.get(i + 1) == Some(&c) && b.get(i + 2) == Some(&c);
                let mut s = Vec::new();
                if triple {
                    i += 3;
                    while i < b.len()
                        && !(b[i] == c && b.get(i + 1) == Some(&c) && b.get(i + 2) == Some(&c))
                    {
                        s.push(b[i]);
                        i += 1;
                    }
                    i = (i + 3).min(b.len());
                } else {
                    i += 1;
                    while i < b.len() && b[i] != c && b[i] != b'\n' {
                        if b[i] == b'\\' && i + 1 < b.len() {
                            i += 1;
                        }
                        s.push(b[i]);
                        i += 1;
                    }
                    i = (i + 1).min(b.len());
                }
                out.push(Tok::Str(String::from_utf8_lossy(&s).into_owned()));
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                out.push(Tok::Ident(text[s..i].to_owned()));
            }
            c if c.is_ascii_whitespace() => i += 1,
            _ => {
                // Non-ASCII bytes are skipped whole so that slicing stays valid.
                let ch = text[i..].chars().next().unwrap_or(' ');
                if ch.is_ascii() {
                    out.push(Tok::Punct(ch));
                }
                i += ch.len_utf8();
            }
        }
    }
    out
}

/// Index of the token that closes the bracket at `open`, or the end.
fn matching(toks: &[Tok], open: usize) -> usize {
    let mut depth = 0usize;
    for (k, t) in toks.iter().enumerate().skip(open) {
        match t {
            Tok::Punct('(' | '[' | '{') => depth += 1,
            Tok::Punct(')' | ']' | '}') => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return k;
                }
            }
            _ => {}
        }
    }
    toks.len()
}

/// Splits `toks` at top-level commas.
fn split_args(toks: &[Tok]) -> Vec<&[Tok]> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0usize, 0usize);
    for (k, t) in toks.iter().enumerate() {
        match t {
            Tok::Punct('(' | '[' | '{') => depth += 1,
            Tok::Punct(')' | ']' | '}') => depth = depth.saturating_sub(1),
            Tok::Punct(',') if depth == 0 => {
                out.push(&toks[start..k]);
                start = k + 1;
            }
            _ => {}
        }
    }
    if start < toks.len() {
        out.push(&toks[start..]);
    }
    out
}

/// The strings of a list expression, and whether anything else was in it.
fn string_list(expr: &[Tok]) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let mut other = false;
    let mut k = 0;
    while k < expr.len() {
        match &expr[k] {
            Tok::Str(s) => out.push(s.clone()),
            Tok::Punct('[' | ']' | ',') => {}
            Tok::Punct('+') => {}
            // `glob([..])` is read as its strings; other calls make it incomplete.
            Tok::Ident(id) if id == "glob" => {}
            Tok::Punct('(' | ')') => {}
            _ => other = true,
        }
        k += 1;
    }
    (out, other)
}

/// Every crate rule in `text`.
pub fn scan_rules(text: &str) -> Vec<Rule> {
    let toks = tokenize(text);
    let mut rules = Vec::new();
    let mut i = 0;
    while i + 1 < toks.len() {
        let Tok::Ident(id) = &toks[i] else {
            i += 1;
            continue;
        };
        let is_rule = CRATE_RULES.contains(&id.as_str())
            && toks[i + 1] == Tok::Punct('(')
            && !(i > 0 && toks[i - 1] == Tok::Ident("def".into()));
        if !is_rule {
            i += 1;
            continue;
        }
        let close = matching(&toks, i + 1);
        let args = split_args(&toks[i + 2..close.min(toks.len())]);
        let mut rule = Rule {
            rule: id.clone(),
            uses_core: true,
            ..Rule::default()
        };
        let mut named = false;
        for arg in args {
            let [Tok::Ident(key), Tok::Punct('='), expr @ ..] = arg else {
                continue;
            };
            match key.as_str() {
                "name" => {
                    if let [Tok::Str(s)] = expr {
                        rule.name = s.clone();
                        named = true;
                    }
                }
                "deps" => {
                    let (list, other) = string_list(expr);
                    rule.deps = list;
                    rule.deps_incomplete = other;
                }
                "srcs" => rule.srcs = Some(string_list(expr).0),
                "root" => {
                    if let [Tok::Str(s)] = expr {
                        rule.root = Some(s.clone());
                    }
                }
                "uses_core" => {
                    if let [Tok::Ident(v)] = expr {
                        rule.uses_core = v != "False";
                    }
                }
                _ => {}
            }
        }
        if named {
            rules.push(rule);
        }
        i = close + 1;
    }
    rules
}

/// The `name` in `module(name = "..")` of a `MODULE.bazel`.
pub fn module_name(text: &str) -> Option<String> {
    let toks = tokenize(text);
    let mut i = 0;
    while i + 1 < toks.len() {
        if toks[i] == Tok::Ident("module".into()) && toks[i + 1] == Tok::Punct('(') {
            let close = matching(&toks, i + 1);
            for arg in split_args(&toks[i + 2..close.min(toks.len())]) {
                if let [Tok::Ident(k), Tok::Punct('='), Tok::Str(v)] = arg {
                    if k == "name" {
                        return Some(v.clone());
                    }
                }
            }
        }
        i += 1;
    }
    None
}

/// A parsed Bazel label.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    /// `rattle` of `@rattle//a:b`.
    pub repo: Option<String>,
    /// The package path, `None` for a label like `:b` (the current package).
    pub package: Option<String>,
    /// The target; defaults to the last package component.
    pub target: String,
}

pub fn parse_label(s: &str) -> Option<Label> {
    let (repo, rest) = match s.strip_prefix('@') {
        Some(r) => {
            let (repo, rest) = r.split_once("//").unwrap_or((r, ""));
            (
                Some(repo.trim_start_matches('@').to_owned()),
                format!("//{rest}"),
            )
        }
        None => (None, s.to_owned()),
    };
    if let Some(pkgs) = rest.strip_prefix("//") {
        let (pkg, target) = match pkgs.split_once(':') {
            Some((p, t)) => (p.to_owned(), t.to_owned()),
            None => {
                let last = pkgs.rsplit('/').next().unwrap_or("").to_owned();
                (pkgs.to_owned(), last)
            }
        };
        if target.is_empty() {
            return None;
        }
        Some(Label {
            repo,
            package: Some(pkg),
            target,
        })
    } else if let Some(t) = rest.strip_prefix(':') {
        Some(Label {
            repo,
            package: None,
            target: t.to_owned(),
        })
    } else if !rest.is_empty() && !rest.contains('/') {
        Some(Label {
            repo,
            package: None,
            target: rest,
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_rules_and_attributes() {
        let text = r#"
# comment with rattle_library(name = "no")
load("//bazel:rules.bzl", "rattle_library")

rattle_library(
    name = "app",  # trailing
    deps = [
        "//library/std",
        ":other",
    ],
    root = "src/x.rt",
    uses_core = False,
)
program_test(name = "t", deps = DEPS + ["//a"])
[rattle_binary(name = n) for n in X]
"#;
        let rules = scan_rules(text);
        assert_eq!(rules.len(), 2, "{rules:?}");
        assert_eq!(rules[0].name, "app");
        assert_eq!(rules[0].deps, vec!["//library/std", ":other"]);
        assert_eq!(rules[0].root.as_deref(), Some("src/x.rt"));
        assert!(!rules[0].uses_core);
        assert!(!rules[0].deps_incomplete);
        assert_eq!(rules[1].name, "t");
        assert!(rules[1].deps_incomplete);
        assert!(rules[1].uses_core);
    }

    #[test]
    fn parses_labels() {
        let l = parse_label("@rattle//library/std").unwrap();
        assert_eq!(
            (l.repo.as_deref(), l.package.as_deref(), l.target.as_str()),
            (Some("rattle"), Some("library/std"), "std")
        );
        let l = parse_label("//a/b:c").unwrap();
        assert_eq!(
            (l.package.as_deref(), l.target.as_str()),
            (Some("a/b"), "c")
        );
        let l = parse_label(":x").unwrap();
        assert_eq!((l.package, l.target.as_str()), (None, "x"));
        assert!(parse_label("//").is_none());
    }

    #[test]
    fn module_name_is_read() {
        assert_eq!(
            module_name("module(name = \"rattle\", version = \"1\")").as_deref(),
            Some("rattle")
        );
        assert_eq!(module_name("x"), None);
    }

    #[test]
    fn survives_garbage() {
        let _ = scan_rules("rattle_library(((( \"unterminated");
        let _ = scan_rules("é rattle_library(name = \"é\")");
    }
}
