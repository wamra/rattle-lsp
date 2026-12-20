//! Discovering a workspace on disk: which files exist and which crates
//! `BUILD.bazel` files declare. No file is parsed here, except the Bazel files.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::bazel::{self, Rule};

/// Limits on what is read from disk.
#[derive(Clone, Debug)]
pub struct Config {
    /// Larger files are listed as not analysed.
    pub max_file_bytes: u64,
    /// Directories nested deeper than this below a root are not entered.
    pub max_dir_depth: usize,
    /// Nesting of syntax nodes beyond which a file is not descended into.
    pub max_syntax_depth: u32,
    /// Threads used for the initial scan; 0 means one per CPU.
    pub threads: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            max_file_bytes: 2 << 20,
            max_dir_depth: 48,
            max_syntax_depth: crate::index::DEFAULT_MAX_DEPTH,
            threads: 0,
        }
    }
}

/// Why a file is not part of the analysis.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotAnalysedReason {
    TooLarge(u64),
    Unreadable(String),
    NotUtf8,
    /// A `.rs` file with syntax errors is left out so that its names are not half known.
    SyntaxErrors(usize),
    /// The directory is deeper than the limit.
    DepthCap,
    /// The syntax tree nests deeper than the limit.
    SyntaxDepth,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotAnalysed {
    pub path: PathBuf,
    pub reason: NotAnalysedReason,
}

impl std::fmt::Display for NotAnalysedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NotAnalysedReason::TooLarge(n) => write!(f, "larger than the size cap ({n} bytes)"),
            NotAnalysedReason::Unreadable(e) => write!(f, "unreadable: {e}"),
            NotAnalysedReason::NotUtf8 => f.write_str("not valid UTF-8"),
            NotAnalysedReason::SyntaxErrors(n) => write!(f, "{n} syntax errors in a dialect file"),
            NotAnalysedReason::DepthCap => f.write_str("directory nesting beyond the depth cap"),
            NotAnalysedReason::SyntaxDepth => f.write_str("syntax nesting beyond the depth cap"),
        }
    }
}

/// A crate declared by a rule in a `BUILD.bazel`, or a single file.
#[derive(Clone, Debug)]
pub struct CrateDef {
    /// The crate's name: the target's, up to the first dot.
    pub name: String,
    /// `module-dir:package:target`, unique among crates.
    pub label: String,
    /// The directory of the `BUILD.bazel` (or of the file, for a stand-alone crate).
    pub pkg_dir: PathBuf,
    pub root: PathBuf,
    /// Indices into the crate list.
    pub deps: Vec<usize>,
    /// Names of dependencies that are not in the workspace.
    pub unknown_deps: Vec<String>,
    pub deps_incomplete: bool,
    pub standalone: bool,
}

/// The files and crates found under the roots.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub roots: Vec<PathBuf>,
    pub rt_files: Vec<PathBuf>,
    pub rs_files: Vec<PathBuf>,
    pub antt_files: Vec<PathBuf>,
    /// Symbolic links to files that were listed as files under their own path.
    pub symlinks: Vec<PathBuf>,
    pub crates: Vec<CrateDef>,
    pub skipped: Vec<NotAnalysed>,
}

fn skip_dir(name: &str) -> bool {
    name.starts_with('.')
        || name == "target"
        || name == "node_modules"
        || name.starts_with("bazel-")
}

/// All files under `root`, grouped by kind. A symlink to a file counts as that
/// file (under the link's own path); a symlink to a directory is not followed.
fn walk(
    root: &Path,
    cfg: &Config,
    layout: &mut Layout,
    builds: &mut Vec<PathBuf>,
    modules: &mut Vec<PathBuf>,
) {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > cfg.max_dir_depth {
            layout.skipped.push(NotAnalysed {
                path: dir,
                reason: NotAnalysedReason::DepthCap,
            });
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let Ok(ft) = e.file_type() else { continue };
            let path = e.path();
            let is_file =
                ft.is_file() || (ft.is_symlink() && fs::metadata(&path).is_ok_and(|m| m.is_file()));
            let name = e.file_name().to_string_lossy().into_owned();
            if ft.is_symlink() && is_file {
                layout.symlinks.push(path.clone());
            }
            if ft.is_dir() {
                if !skip_dir(&name) {
                    stack.push((path, depth + 1));
                }
            } else if is_file {
                match name.as_str() {
                    "BUILD.bazel" | "BUILD" => builds.push(path),
                    "MODULE.bazel" => modules.push(path),
                    _ => match path.extension().and_then(|e| e.to_str()) {
                        Some("rt") => layout.rt_files.push(path),
                        Some("rs") => layout.rs_files.push(path),
                        Some("antt") => layout.antt_files.push(path),
                        _ => {}
                    },
                }
            }
        }
    }
}

/// The nearest ancestor directory (or the directory itself) that holds a
/// Bazel module or workspace file.
fn module_root(dir: &Path, cache: &mut HashMap<PathBuf, PathBuf>, fallback: &Path) -> PathBuf {
    if let Some(r) = cache.get(dir) {
        return r.clone();
    }
    let found = dir
        .ancestors()
        .find(|a| {
            ["MODULE.bazel", "WORKSPACE", "WORKSPACE.bazel"]
                .iter()
                .any(|f| a.join(f).is_file())
        })
        .map(Path::to_path_buf)
        .unwrap_or_else(|| fallback.to_path_buf());
    cache.insert(dir.to_path_buf(), found.clone());
    found
}

/// Lists the files under `roots` and the crates their `BUILD.bazel` files declare.
pub fn discover(roots: &[PathBuf], cfg: &Config) -> Layout {
    let mut layout = Layout {
        roots: roots.to_vec(),
        ..Layout::default()
    };
    let (mut builds, mut modules) = (Vec::new(), Vec::new());
    for r in roots {
        walk(r, cfg, &mut layout, &mut builds, &mut modules);
    }
    let known: HashSet<&Path> = layout
        .rt_files
        .iter()
        .chain(layout.rs_files.iter())
        .map(PathBuf::as_path)
        .collect();

    struct Raw {
        rule: Rule,
        dir: PathBuf,
        module: PathBuf,
        pkg: String,
    }
    let mut cache = HashMap::new();
    let mut raws: Vec<Raw> = Vec::new();
    for b in &builds {
        let Some(dir) = b.parent() else { continue };
        let Ok(text) = fs::read_to_string(b) else {
            continue;
        };
        let module = module_root(dir, &mut cache, dir);
        let pkg = dir
            .strip_prefix(&module)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        for rule in bazel::scan_rules(&text) {
            raws.push(Raw {
                rule,
                dir: dir.to_path_buf(),
                module: module.clone(),
                pkg: pkg.clone(),
            });
        }
    }
    // Module names, for `@name//..` labels.
    let mut module_names: HashMap<String, PathBuf> = HashMap::new();
    for m in &modules {
        if let (Some(dir), Ok(text)) = (m.parent(), fs::read_to_string(m)) {
            if let Some(n) = bazel::module_name(&text) {
                module_names.insert(n, dir.to_path_buf());
            }
        }
    }

    let mut by_key: HashMap<(PathBuf, String, String), usize> = HashMap::new();
    let mut crates: Vec<CrateDef> = Vec::new();
    for r in &raws {
        let key = (r.module.clone(), r.pkg.clone(), r.rule.name.clone());
        if by_key.contains_key(&key) {
            continue;
        }
        let name = r.rule.name.split('.').next().unwrap_or("").to_owned();
        let root = match &r.rule.root {
            Some(rel) => r.dir.join(rel),
            None => {
                let stem = if r.rule.rule == "rattle_library" {
                    "lib"
                } else {
                    "main"
                };
                let rt = r.dir.join("src").join(format!("{stem}.rt"));
                let rs = r.dir.join("src").join(format!("{stem}.rs"));
                if known.contains(rs.as_path()) && !known.contains(rt.as_path()) {
                    rs
                } else {
                    rt
                }
            }
        };
        by_key.insert(key.clone(), crates.len());
        crates.push(CrateDef {
            name,
            label: format!("{}:{}:{}", r.module.display(), r.pkg, r.rule.name),
            pkg_dir: r.dir.clone(),
            root,
            deps: Vec::new(),
            unknown_deps: Vec::new(),
            deps_incomplete: r.rule.deps_incomplete,
            standalone: false,
        });
    }
    // Dependencies by label.
    let core_idx =
        |module: &Path, by_key: &HashMap<(PathBuf, String, String), usize>, crates: &[CrateDef]| {
            by_key
                .get(&(
                    module.to_path_buf(),
                    "library/core".to_owned(),
                    "core".to_owned(),
                ))
                .copied()
                .or_else(|| crates.iter().position(|c| c.name == "core"))
        };
    let mut seen_keys: HashSet<(PathBuf, String, String)> = HashSet::new();
    for r in &raws {
        let key = (r.module.clone(), r.pkg.clone(), r.rule.name.clone());
        if !seen_keys.insert(key.clone()) {
            continue;
        }
        let Some(&me) = by_key.get(&key) else {
            continue;
        };
        let mut deps = Vec::new();
        let mut unknown = Vec::new();
        let mut labels: Vec<String> = r.rule.deps.clone();
        if r.rule.uses_core {
            if let Some(c) = core_idx(&r.module, &by_key, &crates) {
                if c != me {
                    deps.push(c);
                }
            }
        }
        for l in labels.drain(..) {
            let Some(label) = bazel::parse_label(&l) else {
                continue;
            };
            let module = match &label.repo {
                Some(repo) => module_names
                    .get(repo)
                    .cloned()
                    .unwrap_or_else(|| r.module.clone()),
                None => r.module.clone(),
            };
            let pkg = label.package.clone().unwrap_or_else(|| r.pkg.clone());
            let target = label.target.clone();
            let found = by_key
                .get(&(module.clone(), pkg.clone(), target.clone()))
                .or_else(|| by_key.get(&(r.module.clone(), pkg.clone(), target.clone())))
                .copied();
            match found {
                Some(i) if i != me => {
                    if !deps.contains(&i) {
                        deps.push(i)
                    }
                }
                Some(_) => {}
                None => unknown.push(target.split('.').next().unwrap_or("").to_owned()),
            }
        }
        crates[me].deps = deps;
        crates[me].unknown_deps = unknown;
    }
    layout.crates = crates;
    layout
}

/// `.rs` files that belong to a crate: under the `src/` of a discovered package.
pub fn rs_in_crates(layout: &Layout) -> Vec<PathBuf> {
    let dirs: Vec<PathBuf> = layout
        .crates
        .iter()
        .filter(|c| !c.standalone)
        .map(|c| c.pkg_dir.join("src"))
        .collect();
    let set: HashSet<&Path> = dirs.iter().map(PathBuf::as_path).collect();
    layout
        .rs_files
        .iter()
        .filter(|f| f.ancestors().skip(1).any(|a| set.contains(a)))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn temp_dir(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("rattle-ide-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    pub fn write(root: &Path, rel: &str, text: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    #[test]
    fn discovers_crates_and_dependencies() {
        let root = temp_dir("layout");
        write(&root, "MODULE.bazel", "module(name = \"w\")");
        write(
            &root,
            "lib/a/BUILD.bazel",
            "rattle_library(name = \"a\", deps = [\"//lib/b\", \"//third/x\"])",
        );
        write(&root, "lib/a/src/lib.rt", "");
        write(
            &root,
            "lib/b/BUILD.bazel",
            "rattle_library(name = \"b\")\nrattle_binary(name = \"bb\", deps = [\":b\"])",
        );
        write(&root, "lib/b/src/lib.rt", "");
        write(&root, "lib/b/src/helper.rs", "");
        write(&root, "lib/b/src/main.rt", "");
        write(&root, "other.rt", "");
        let l = discover(std::slice::from_ref(&root), &Config::default());
        assert_eq!(l.crates.len(), 3);
        let a = l.crates.iter().position(|c| c.name == "a").unwrap();
        let b = l.crates.iter().position(|c| c.name == "b").unwrap();
        let bb = l.crates.iter().position(|c| c.name == "bb").unwrap();
        assert_eq!(l.crates[a].deps, vec![b]);
        assert_eq!(l.crates[a].unknown_deps, vec!["x"]);
        assert_eq!(l.crates[bb].deps, vec![b]);
        assert!(l.crates[a].root.ends_with("lib/a/src/lib.rt"));
        assert!(l.crates[bb].root.ends_with("lib/b/src/main.rt"));
        assert_eq!(l.rt_files.len(), 4);
        assert_eq!(rs_in_crates(&l).len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn depth_cap_is_reported() {
        let root = temp_dir("depth");
        write(&root, "a/b/c/d/e.rt", "");
        let cfg = Config {
            max_dir_depth: 2,
            ..Config::default()
        };
        let l = discover(std::slice::from_ref(&root), &cfg);
        assert!(l.rt_files.is_empty());
        assert!(l
            .skipped
            .iter()
            .any(|s| s.reason == NotAnalysedReason::DepthCap));
        let _ = fs::remove_dir_all(&root);
    }
}
