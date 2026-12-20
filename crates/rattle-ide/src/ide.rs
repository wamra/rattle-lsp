//! The workspace handle: owns the open buffers, runs the initial scan on a
//! background thread and publishes immutable [`Snapshot`]s.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, TryLockError};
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

/// Everything a snapshot build reads from the state.
struct Collected {
    files: Vec<Option<Arc<FileIndex>>>,
    table: FileTable,
    layout: Arc<Layout>,
    skipped: Vec<NotAnalysed>,
    complete: bool,
    other_text: Arc<HashMap<PathBuf, Arc<str>>>,
}

struct Shared {
    cfg: Config,
    state: Mutex<State>,
    current: RwLock<Arc<Snapshot>>,
    complete: AtomicBool,
    /// Only one thread builds a full snapshot at a time.
    building: Mutex<()>,
    /// The last full snapshot built, published or not: the base of incremental builds.
    last_full: Mutex<Option<Arc<Snapshot>>>,
    /// Counts published snapshots.
    generation: AtomicU64,
    /// Runs before each full build; lets tests hold the builder.
    hook: Mutex<Option<BuildHook>>,
}

/// A function run by a thread that is about to build a full snapshot.
pub type BuildHook = Arc<dyn Fn() + Send + Sync>;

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
                last_full: Mutex::new(None),
                generation: AtomicU64::new(0),
                hook: Mutex::new(None),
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
        self.shared
            .current
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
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
        // The scan runs in the background, so it may wait for another build.
        let guard = self
            .shared
            .building
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.build_loop(guard);
    }

    /// The pieces of a snapshot build, read from the state in one step.
    fn collect(&self, partial: bool) -> (Collected, u64) {
        let st = self.lock();
        let n = st.table.paths.len();
        let mut files: Vec<Option<Arc<FileIndex>>> = Vec::with_capacity(n);
        for i in 0..n {
            let id = FileId(i as u32);
            let overlay = st.overlay.get(&id).cloned();
            files.push(if partial {
                overlay
            } else {
                overlay.or_else(|| st.disk.get(i).cloned().flatten())
            });
        }
        let mut skipped: Vec<NotAnalysed> = if partial {
            Vec::new()
        } else {
            st.disk_skipped
                .iter()
                .filter(|s| {
                    !st.overlay_skipped.contains_key(&s.path)
                        && st
                            .table
                            .ids
                            .get(&s.path)
                            .is_none_or(|id| !st.overlay.contains_key(id))
                })
                .cloned()
                .collect()
        };
        skipped.extend(st.overlay_skipped.iter().map(|(p, r)| NotAnalysed {
            path: p.clone(),
            reason: r.clone(),
        }));
        let c = Collected {
            files,
            table: st.table.clone(),
            layout: st.layout.clone(),
            skipped,
            complete: st.complete && !partial,
            other_text: Arc::new(st.other_text.clone()),
        };
        (c, st.epoch)
    }

    fn build_from(
        &self,
        c: Collected,
        prev: Option<&Snapshot>,
        epoch: u64,
        partial: bool,
    ) -> Arc<Snapshot> {
        let Collected {
            files,
            table,
            layout,
            skipped,
            complete,
            other_text,
        } = c;
        let mut snap = Snapshot::build(
            prev,
            SnapshotInput {
                files,
                table: &table,
                layout,
                skipped,
                indexing_complete: complete,
                other_text,
            },
            &self.shared.cfg,
        );
        snap.state_epoch = epoch;
        snap.partial = partial;
        Arc::new(snap)
    }

    /// Makes `snap` the current snapshot unless a newer one is already there.
    /// At equal epochs a full snapshot replaces a partial one, never the reverse.
    fn publish(&self, snap: Arc<Snapshot>) {
        let complete = snap.indexing_complete && !snap.partial;
        {
            let mut cur = self
                .shared
                .current
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let newer = snap.state_epoch > cur.state_epoch
                || (snap.state_epoch == cur.state_epoch && (!snap.partial || cur.partial));
            if !newer {
                return;
            }
            *cur = snap;
        }
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
        if complete {
            self.shared.complete.store(true, Ordering::Release);
        }
    }

    /// Builds full snapshots until one reflects the latest state, then
    /// publishes it. The build lock is released while the state lock is held,
    /// so an edit either bumps the epoch before the final check (and the loop
    /// goes round again) or finds the lock free and builds itself.
    fn build_loop(&self, guard: MutexGuard<'_, ()>) {
        let mut guard = Some(guard);
        loop {
            let (c, epoch) = self.collect(false);
            let hook = self
                .shared
                .hook
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(h) = hook {
                h();
            }
            let prev = self
                .shared
                .last_full
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let snap = self.build_from(c, prev.as_deref(), epoch, false);
            *self
                .shared
                .last_full
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(snap.clone());
            let st = self.lock();
            if st.epoch == epoch {
                self.publish(snap);
                drop(guard.take());
                return;
            }
            // Edits arrived while building: go round again, from this build.
        }
    }

    /// After an edit: builds and publishes a full snapshot when no other
    /// thread is building. Otherwise publishes at once a snapshot that is
    /// current for every open file (the whole workspace when the tables of the
    /// last full build still apply, else the open buffers alone); the busy
    /// builder is certain to go round again and add the rest.
    fn rebuild(&self) {
        match self.shared.building.try_lock() {
            Ok(g) => self.build_loop(g),
            Err(TryLockError::Poisoned(p)) => self.build_loop(p.into_inner()),
            Err(TryLockError::WouldBlock) => self.publish_quick(),
        }
    }

    fn publish_quick(&self) {
        let (c, epoch) = self.collect(false);
        let last = self
            .shared
            .last_full
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(prev) = last {
            let input = SnapshotInput {
                files: c.files.clone(),
                table: &c.table,
                layout: c.layout.clone(),
                skipped: c.skipped.clone(),
                indexing_complete: c.complete,
                other_text: c.other_text.clone(),
            };
            if Snapshot::can_reuse(&prev, &input) {
                let snap = self.build_from(c, Some(&prev), epoch, false);
                self.publish(snap);
                return;
            }
        }
        let (c, epoch) = self.collect(true);
        let snap = self.build_from(c, None, epoch, true);
        self.publish(snap);
    }

    /// Replaces the function run before each full build. For tests.
    #[doc(hidden)]
    pub fn set_build_hook(&self, hook: Option<BuildHook>) {
        *self.shared.hook.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    }

    /// Counts the snapshots published so far; it changes whenever
    /// [`Ide::snapshot`] would return something new.
    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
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
                        let ext = if path.extension().is_some_and(|e| e == "rs") {
                            Ext::Rs
                        } else {
                            Ext::Rt
                        };
                        match index_text(t.clone(), ext, &self.shared.cfg) {
                            Loaded::Indexed(i) => {
                                st.overlay.insert(id, i);
                                st.overlay_skipped.remove(path);
                                st.other_text.remove(path);
                            }
                            Loaded::Skipped(reason) => {
                                st.overlay.remove(&id);
                                st.overlay_skipped.insert(path.to_path_buf(), reason);
                                // Kept so that a rename can scan the open text for names.
                                st.other_text.insert(path.to_path_buf(), t);
                            }
                        }
                    }
                    None => {
                        st.overlay.remove(&id);
                        st.overlay_skipped.remove(path);
                        st.other_text.remove(path);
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
        st.overlay
            .get(&id)
            .cloned()
            .or_else(|| st.disk.get(id.0 as usize).cloned().flatten())
    }
}
