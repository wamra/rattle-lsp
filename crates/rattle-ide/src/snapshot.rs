//! An immutable view of the whole workspace, built from per-file indexes.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use crate::index::index_file;
use crate::layout::{Config, Layout, NotAnalysed, NotAnalysedReason};
use crate::model::*;
use crate::resolve::Ctx;
use crate::tables::{resolve_file, BuildInput, FileRes, Tables};

/// Stack size of indexing threads. Syntax trees are walked recursively and
/// nesting is capped, so this is generous rather than tight.
pub const WORKER_STACK: usize = 256 << 20;

/// Interned file paths. Ids stay valid for the life of the workspace.
#[derive(Clone, Debug, Default)]
pub struct FileTable {
    pub ids: HashMap<PathBuf, FileId>,
    pub paths: Vec<PathBuf>,
}

impl FileTable {
    pub fn intern(&mut self, p: &Path) -> FileId {
        if let Some(&id) = self.ids.get(p) {
            return id;
        }
        let id = FileId(self.paths.len() as u32);
        self.paths.push(p.to_path_buf());
        self.ids.insert(p.to_path_buf(), id);
        id
    }
}

/// The outcome of reading and indexing one file from disk.
pub enum Loaded {
    Indexed(Arc<FileIndex>),
    Skipped(NotAnalysedReason),
}

fn ext_of(p: &Path) -> Ext {
    if p.extension().is_some_and(|e| e == "rs") {
        Ext::Rs
    } else {
        Ext::Rt
    }
}

/// Indexes `text` on a thread with a large stack.
pub fn index_text(text: Arc<str>, ext: Ext, cfg: &Config) -> Loaded {
    let depth = cfg.max_syntax_depth;
    let t = text.clone();
    let handle = std::thread::Builder::new()
        .stack_size(WORKER_STACK)
        .spawn(move || index_file(t, ext, depth));
    let idx = match handle.map(|h| h.join()) {
        Ok(Ok(i)) => i,
        _ => return Loaded::Skipped(NotAnalysedReason::SyntaxDepth),
    };
    classify(idx, ext)
}

fn classify(idx: crate::model::FileIndex, ext: Ext) -> Loaded {
    if idx.depth_capped {
        return Loaded::Skipped(NotAnalysedReason::SyntaxDepth);
    }
    if ext == Ext::Rs && !idx.errors.is_empty() {
        return Loaded::Skipped(NotAnalysedReason::SyntaxErrors(idx.errors.len()));
    }
    Loaded::Indexed(Arc::new(idx))
}

/// Reads and indexes one file from disk.
pub fn load_file(path: &Path, cfg: &Config) -> Loaded {
    match std::fs::metadata(path) {
        Ok(m) if m.len() > cfg.max_file_bytes => {
            return Loaded::Skipped(NotAnalysedReason::TooLarge(m.len()))
        }
        Err(e) => return Loaded::Skipped(NotAnalysedReason::Unreadable(e.to_string())),
        _ => {}
    }
    match std::fs::read(path) {
        Err(e) => Loaded::Skipped(NotAnalysedReason::Unreadable(e.to_string())),
        Ok(bytes) => match String::from_utf8(bytes) {
            Err(_) => Loaded::Skipped(NotAnalysedReason::NotUtf8),
            Ok(s) => index_text(Arc::from(s), ext_of(path), cfg),
        },
    }
}

/// Reads and indexes many files with a pool of threads.
pub fn load_all(paths: &[PathBuf], cfg: &Config) -> Vec<Loaded> {
    let threads = if cfg.threads == 0 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
    } else {
        cfg.threads
    };
    let next = AtomicUsize::new(0);
    let results: Vec<OnceLock<Loaded>> = (0..paths.len()).map(|_| OnceLock::new()).collect();
    std::thread::scope(|s| {
        for _ in 0..threads.min(paths.len()).max(1) {
            let h = std::thread::Builder::new()
                .stack_size(WORKER_STACK)
                .spawn_scoped(s, || loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= paths.len() {
                        break;
                    }
                    let text = match std::fs::metadata(&paths[i]) {
                        Ok(m) if m.len() > cfg.max_file_bytes => {
                            let _ = results[i]
                                .set(Loaded::Skipped(NotAnalysedReason::TooLarge(m.len())));
                            continue;
                        }
                        Err(e) => {
                            let _ = results[i].set(Loaded::Skipped(NotAnalysedReason::Unreadable(
                                e.to_string(),
                            )));
                            continue;
                        }
                        _ => std::fs::read(&paths[i]),
                    };
                    let loaded = match text {
                        Err(e) => Loaded::Skipped(NotAnalysedReason::Unreadable(e.to_string())),
                        Ok(b) => match String::from_utf8(b) {
                            Err(_) => Loaded::Skipped(NotAnalysedReason::NotUtf8),
                            Ok(t) => {
                                let ext = ext_of(&paths[i]);
                                classify(index_file(Arc::from(t), ext, cfg.max_syntax_depth), ext)
                            }
                        },
                    };
                    let _ = results[i].set(loaded);
                });
            let _ = h;
        }
    });
    results
        .into_iter()
        .map(|c| {
            c.into_inner()
                .unwrap_or(Loaded::Skipped(NotAnalysedReason::Unreadable(
                    "worker failed".into(),
                )))
        })
        .collect()
}

pub struct Snapshot {
    pub files: Vec<Option<Arc<FileIndex>>>,
    pub table: FileTable,
    pub layout: Arc<Layout>,
    pub tables: Arc<Tables>,
    pub res: Vec<Option<Arc<FileRes>>>,
    pub skipped: Vec<NotAnalysed>,
    pub indexing_complete: bool,
    pub key: u64,
    /// The workspace state this snapshot was built from; set by [`crate::Ide`].
    pub state_epoch: u64,
    /// Built from the open buffers only, while a full build is still running:
    /// per-file answers are current, cross-file answers are incomplete.
    pub partial: bool,
    /// Texts of open files that are not indexed (specs, proofs, build files).
    pub other_text: Arc<HashMap<PathBuf, Arc<str>>>,
    pub(crate) symbols: OnceLock<Vec<crate::features::SymbolEntry>>,
}

pub struct SnapshotInput<'a> {
    pub files: Vec<Option<Arc<FileIndex>>>,
    pub table: &'a FileTable,
    pub layout: Arc<Layout>,
    pub skipped: Vec<NotAnalysed>,
    pub indexing_complete: bool,
    pub other_text: Arc<HashMap<PathBuf, Arc<str>>>,
}

impl Snapshot {
    pub fn empty() -> Snapshot {
        Snapshot {
            files: Vec::new(),
            table: FileTable::default(),
            layout: Arc::new(Layout::default()),
            tables: Arc::new(Tables::default()),
            res: Vec::new(),
            skipped: Vec::new(),
            indexing_complete: false,
            key: 0,
            state_epoch: 0,
            partial: false,
            other_text: Arc::new(HashMap::new()),
            symbols: OnceLock::new(),
        }
    }

    /// Whether `build` would reuse the tables of `prev` for `input`.
    pub fn can_reuse(prev: &Snapshot, input: &SnapshotInput<'_>) -> bool {
        prev.key == Self::compute_key(input) && prev.files.len() == input.table.paths.len()
    }

    fn compute_key(input: &SnapshotInput<'_>) -> u64 {
        let mut h = DefaultHasher::new();
        for c in &input.layout.crates {
            (&c.label, &c.root, &c.deps, c.standalone).hash(&mut h);
            c.unknown_deps.hash(&mut h);
        }
        for (i, f) in input.files.iter().enumerate() {
            if let Some(f) = f {
                (i, f.skeleton).hash(&mut h);
            }
        }
        let mut sk: Vec<&PathBuf> = input.skipped.iter().map(|s| &s.path).collect();
        sk.sort();
        sk.hash(&mut h);
        h.finish()
    }

    /// Builds a snapshot, reusing the tables and per-file resolutions of
    /// `prev` where nothing they depend on changed.
    pub fn build(prev: Option<&Snapshot>, input: SnapshotInput<'_>, cfg: &Config) -> Snapshot {
        let key = Self::compute_key(&input);
        let mut files = input.files;
        files.resize(input.table.paths.len(), None);
        let reuse = prev.filter(|p| p.key == key && p.files.len() == files.len());
        let tables = match reuse {
            Some(p) => p.tables.clone(),
            None => {
                let skipped: HashSet<PathBuf> =
                    input.skipped.iter().map(|s| s.path.clone()).collect();
                Arc::new(Tables::build(&BuildInput {
                    files: &files,
                    paths: &input.table.paths,
                    path_to_id: &input.table.ids,
                    skipped: &skipped,
                    crates: &input.layout.crates,
                }))
            }
        };
        let mut res: Vec<Option<Arc<FileRes>>> = vec![None; files.len()];
        let mut todo: Vec<usize> = Vec::new();
        for i in 0..files.len() {
            if files[i].is_none() {
                continue;
            }
            match reuse {
                Some(p)
                    if matches!((&p.files[i], &files[i]), (Some(a), Some(b)) if Arc::ptr_eq(a, b))
                        && p.res[i].is_some() =>
                {
                    res[i] = p.res[i].clone();
                }
                _ => todo.push(i),
            }
        }
        let computed = resolve_many(&files, &tables, &todo, cfg);
        for (i, r) in todo.into_iter().zip(computed) {
            res[i] = Some(Arc::new(r));
        }
        Snapshot {
            files,
            table: input.table.clone(),
            layout: input.layout,
            tables,
            res,
            skipped: input.skipped,
            indexing_complete: input.indexing_complete,
            key,
            state_epoch: 0,
            partial: false,
            other_text: input.other_text,
            symbols: OnceLock::new(),
        }
    }

    pub fn ctx(&self) -> Ctx<'_> {
        Ctx {
            files: &self.files,
            tables: &self.tables,
        }
    }

    pub fn file(&self, id: FileId) -> Option<&Arc<FileIndex>> {
        self.files.get(id.0 as usize).and_then(|f| f.as_ref())
    }

    pub fn file_res(&self, id: FileId) -> Option<&Arc<FileRes>> {
        self.res.get(id.0 as usize).and_then(|f| f.as_ref())
    }

    pub fn path(&self, id: FileId) -> Option<&Path> {
        self.table.paths.get(id.0 as usize).map(PathBuf::as_path)
    }

    pub fn id_of(&self, p: &Path) -> Option<FileId> {
        self.table.ids.get(p).copied()
    }

    /// The crate a file belongs to.
    pub fn crate_of(&self, id: FileId) -> Option<usize> {
        match self.tables.file_crate.get(id.0 as usize) {
            Some(&c) if c != NONE => Some(c as usize),
            _ => None,
        }
    }

    pub fn indexed_files(&self) -> usize {
        self.files.iter().flatten().count()
    }
}

pub(crate) fn resolve_many(
    files: &[Option<Arc<FileIndex>>],
    tables: &Tables,
    todo: &[usize],
    cfg: &Config,
) -> Vec<FileRes> {
    if todo.is_empty() {
        return Vec::new();
    }
    let threads = if cfg.threads == 0 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
    } else {
        cfg.threads
    };
    let next = AtomicUsize::new(0);
    let out: Vec<OnceLock<FileRes>> = (0..todo.len()).map(|_| OnceLock::new()).collect();
    std::thread::scope(|s| {
        for _ in 0..threads.min(todo.len()).max(1) {
            let h = std::thread::Builder::new()
                .stack_size(64 << 20)
                .spawn_scoped(s, || loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    if k >= todo.len() {
                        break;
                    }
                    let ctx = Ctx { files, tables };
                    let _ = out[k].set(resolve_file(&ctx, FileId(todo[k] as u32)));
                });
            let _ = h;
        }
    });
    out.into_iter()
        .map(|c| c.into_inner().unwrap_or_default())
        .collect()
}
