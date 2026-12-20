//! The workspace handle: owns the open buffers, runs the initial scan on a
//! background thread and publishes immutable [`Snapshot`]s.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::layout::{discover, rs_in_crates, Config, Layout, NotAnalysed, NotAnalysedReason};
use crate::model::*;
use crate::snapshot::{index_text, load_all, FileTable, Loaded, Snapshot, SnapshotInput};

struct State {
    roots: Vec<PathBuf>,
    layout: Arc<Layout>,
    table: FileTable,
    /// Indexed from disk, by file id.
    disk: Vec<Option<Arc<FileIndex>>>,
    /// Open buffers, indexed from their text.
    overlay: HashMap<FileId, Arc<FileIndex>>,
    /// Texts of open files that are not source files (specs, proofs).
    other_text: HashMap<PathBuf, Arc<str>>,
    disk_skipped: Vec<NotAnalysed>,
    overlay_skipped: HashMap<PathBuf, NotAnalysedReason>,
    complete: bool,
    epoch: u64,
}

struct Shared {
    cfg: Config,
    state: Mutex<State>,
    current: RwLock<Arc<Snapshot>>,
    complete: AtomicBool,
    /// Only one thread builds a snapshot at a time.
    building: Mutex<()>,
}

/// A handle to the analysis of a workspace. Cloning is cheap.
#[derive(Clone)]
pub struct Ide {
    shared: Arc<Shared>,
}

fn is_source(p: &Path) -> bool {
    p.extension().is_some_and(|e| e == "rt" || e == "rs")
}

impl Ide {
    pub fn new(cfg: Config) -> Ide {
        Ide {
            shared: Arc::new(Shared {
                cfg,
                state: Mutex::new(State {
                    roots: Vec::new(),
                    layout: Arc::new(Layout::default()),
                    table: FileTable::default(),
                    disk: Vec::new(),
                    overlay: HashMap::new(),
                    other_text: HashMap::new(),
                    disk_skipped: Vec::new(),
                    overlay_skipped: HashMap::new(),
                    complete: false,
                    epoch: 0,
                }),
                current: RwLock::new(Arc::new(Snapshot::empty())),
                complete: AtomicBool::new(false),
                building: Mutex::new(()),
            }),
        }
    }

    /// The limits this workspace was created with.
    pub fn config(&self) -> &Config {
        &self.shared.cfg
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The current snapshot. It never changes; call again to see later edits.
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.shared.current.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether the initial scan of the workspace has finished.
    pub fn indexing_complete(&self) -> bool {
        self.shared.complete.load(Ordering::Acquire)
    }

    /// Files that are not analysed, with the reason.
    pub fn not_analysed(&self) -> Vec<NotAnalysed> {
        self.snapshot().skipped.clone()
    }

    /// Waits for the initial scan; returns whether it finished in time.
    pub fn wait_until_complete(&self, timeout: Duration) -> bool {
        let start = Instant::now();
        while !self.indexing_complete() {
            if start.elapsed() > timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// Starts scanning `roots` on a background thread and returns at once.
    pub fn start_scan(&self, roots: &[PathBuf]) -> std::thread::JoinHandle<()> {
        let this = self.clone();
        let roots = roots.to_vec();
        std::thread::spawn(move || this.scan(&roots))
    }

    /// Scans `roots` on this thread.
    pub fn scan_blocking(&self, roots: &[PathBuf]) {
        self.scan(roots);
    }

    fn scan(&self, roots: &[PathBuf]) {
        let cfg = &self.shared.cfg;
        let mut layout = discover(roots, cfg);
        let mut paths: Vec<PathBuf> = layout.rt_files.clone();
        paths.extend(rs_in_crates(&layout));
        let loaded = load_all(&paths, cfg);
        let mut skipped: Vec<NotAnalysed> = std::mem::take(&mut layout.skipped);
        let mut indexed: Vec<(PathBuf, Arc<FileIndex>)> = Vec::new();
        for (p, l) in paths.into_iter().zip(loaded) {
            match l {
                Loaded::Indexed(i) => indexed.push((p, i)),
                Loaded::Skipped(reason) => skipped.push(NotAnalysed { path: p, reason }),
            }
        }
        {
            let mut st = self.lock();
            st.roots = roots.to_vec();
            for (p, i) in indexed {
                let id = st.table.intern(&p);
                if st.disk.len() <= id.0 as usize {
                    st.disk.resize(id.0 as usize + 1, None);
                }
                st.disk[id.0 as usize] = Some(i);
            }
            for s in &skipped {
                st.table.intern(&s.path);
            }
            st.layout = Arc::new(layout);
            st.disk_skipped = skipped;
            st.complete = true;
            st.epoch += 1;
        }
        self.rebuild();
        self.shared.complete.store(true, Ordering::Release);
    }

    /// Builds a snapshot from the current state and publishes it. When another
    /// thread is already building, returns at once: that thread notices the
    /// newer epoch and builds again.
    fn rebuild(&self) {
        let Ok(_guard) = self.shared.building.try_lock() else { return };
        loop {
            let (input, epoch) = {
                let st = self.lock();
                let n = st.table.paths.len();
                let mut files: Vec<Option<Arc<FileIndex>>> = Vec::with_capacity(n);
                for i in 0..n {
                    let id = FileId(i as u32);
                    files.push(st.overlay.get(&id).cloned().or_else(|| st.disk.get(i).cloned().flatten()));
                }
                let mut skipped: Vec<NotAnalysed> = st
                    .disk_skipped
                    .iter()
                    .filter(|s| !st.overlay_skipped.contains_key(&s.path) && st.table.ids.get(&s.path).is_none_or(|id| !st.overlay.contains_key(id)))
                    .cloned()
                    .collect();
                skipped.extend(st.overlay_skipped.iter().map(|(p, r)| NotAnalysed { path: p.clone(), reason: r.clone() }));
                (
                    (
                        files,
                        st.table.clone(),
                        st.layout.clone(),
                        skipped,
                        st.complete,
                        Arc::new(st.other_text.clone()),
                    ),
                    st.epoch,
                )
            };
            let (files, table, layout, skipped, complete, other_text) = input;
            let prev = self.snapshot();
            let snap = Snapshot::build(
                Some(&prev),
                SnapshotInput { files, table: &table, layout, skipped, indexing_complete: complete, other_text },
                &self.shared.cfg,
            );
            let st = self.lock();
            if st.epoch == epoch {
                *self.shared.current.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(snap);
                return;
            }
            // Edits arrived while building: go round again.
        }
    }

    /// Sets the text of an open file; `None` means the file was closed and
    /// the text on disk is used again.
    pub fn set_file(&self, path: &Path, text: Option<Arc<str>>) {
        {
            let mut st = self.lock();
            if is_source(path) {
                let id = st.table.intern(path);
                match text {
                    Some(t) => {
                        let ext = if path.extension().is_some_and(|e| e == "rs") { Ext::Rs } else { Ext::Rt };
                        match index_text(t, ext, &self.shared.cfg) {
                            Loaded::Indexed(i) => {
                                st.overlay.insert(id, i);
                                st.overlay_skipped.remove(path);
                            }
                            Loaded::Skipped(reason) => {
                                st.overlay.remove(&id);
                                st.overlay_skipped.insert(path.to_path_buf(), reason);
                            }
                        }
                    }
                    None => {
                        st.overlay.remove(&id);
                        st.overlay_skipped.remove(path);
                    }
                }
            } else {
                match text {
                    Some(t) => {
                        st.other_text.insert(path.to_path_buf(), t);
                    }
                    None => {
                        st.other_text.remove(path);
                    }
                }
            }
            st.epoch += 1;
        }
        self.rebuild();
    }

    /// The text of a file: the open buffer, else the indexed disk text.
    pub fn text(&self, path: &Path) -> Option<Arc<str>> {
        let st = self.lock();
        if let Some(&id) = st.table.ids.get(path) {
            if let Some(f) = st.overlay.get(&id) {
                return Some(f.text.clone());
            }
            if let Some(Some(f)) = st.disk.get(id.0 as usize) {
                return Some(f.text.clone());
            }
        }
        if let Some(t) = st.other_text.get(path) {
            return Some(t.clone());
        }
        None
    }

    /// The index of an open buffer, always current even while a snapshot is being built.
    pub fn open_index(&self, path: &Path) -> Option<Arc<FileIndex>> {
        let st = self.lock();
        let id = *st.table.ids.get(path)?;
        st.overlay.get(&id).cloned().or_else(|| st.disk.get(id.0 as usize).cloned().flatten())
    }
}
