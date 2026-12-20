//! Edits made while the background scan is building its snapshot: the edited
//! file must answer from the new text at once, and nothing may be lost.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rattle_ide::{BuildHook, Config, Ide};

const LIB: &str = "pub fn double(x: u32) -> u32 {\n    x + x\n}\n";
const MAIN: &str = "use base::double;\n\nfn main() -> u32 {\n    double(1)\n}\n";

struct Ws {
    root: PathBuf,
}

impl Ws {
    fn new(name: &str) -> Ws {
        let root =
            std::env::temp_dir().join(format!("rattle-ide-race-{}-{}", name, std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let w = Ws { root };
        w.write("MODULE.bazel", "module(name = \"w\")\n");
        w.write("lib/base/BUILD.bazel", "rattle_library(name = \"base\")\n");
        w.write("lib/base/src/lib.rt", LIB);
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
}

impl Drop for Ws {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn symbol_names(ide: &Ide, p: &Path) -> Vec<String> {
    ide.snapshot()
        .document_symbols(p)
        .into_iter()
        .map(|s| s.name)
        .collect()
}

/// A hook that holds the first full build until `release` is sent.
fn holding_hook() -> (BuildHook, Receiver<()>, Sender<()>) {
    let (entered_tx, entered_rx) = channel::<()>();
    let (release_tx, release_rx) = channel::<()>();
    let entered_tx = Mutex::new(entered_tx);
    let release_rx = Mutex::new(release_rx);
    let first = AtomicBool::new(true);
    let hook: BuildHook = Arc::new(move || {
        if first.swap(false, Ordering::SeqCst) {
            let _ = entered_tx.lock().unwrap().send(());
            let _ = release_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(60));
        }
    });
    (hook, entered_rx, release_tx)
}

#[test]
fn edits_during_the_scan_build_are_visible_at_once_and_not_lost() {
    let ws = Ws::new("held");
    let ide = Ide::new(Config::default());
    let (hook, entered, release) = holding_hook();
    ide.set_build_hook(Some(hook));
    let scan = ide.start_scan(std::slice::from_ref(&ws.root));
    entered
        .recv_timeout(Duration::from_secs(30))
        .expect("the scan build did not start");
    assert!(!ide.indexing_complete());

    // The indexer is stuck mid-build. Every edit is still answered from its own text.
    let main = ws.path("app/src/main.rt");
    ide.set_file(&main, Some(Arc::from("fn first_edit() {}\n")));
    assert_eq!(symbol_names(&ide, &main), ["first_edit"]);
    ide.set_file(&main, Some(Arc::from("fn second_edit( {\n")));
    assert!(
        !ide.snapshot().diagnostics(&main).is_empty(),
        "syntax error of the second edit not reported"
    );
    ide.set_file(&main, Some(Arc::from(MAIN.replace("main", "third_edit"))));
    assert_eq!(symbol_names(&ide, &main), ["third_edit"]);
    assert!(!ide.indexing_complete());

    // Let the indexer go: it must pick up all edits and the files it scanned.
    release.send(()).unwrap();
    assert!(
        ide.wait_until_complete(Duration::from_secs(30)),
        "scan did not finish"
    );
    scan.join().unwrap();
    let snap = ide.snapshot();
    assert!(snap.indexing_complete);
    assert_eq!(symbol_names(&ide, &main), ["third_edit"]);
    assert_eq!(snap.diagnostics(&main).len(), 0);
    // The cross-file result is back: `double` in the edited main resolves into lib.rt.
    let text = MAIN.replace("main", "third_edit");
    let at = text.find("double(1)").unwrap() as u32;
    let locs = snap.definition(&main, at);
    assert_eq!(locs.len(), 1, "cross-file definition did not converge");
    assert_eq!(locs[0].path, ws.path("lib/base/src/lib.rt"));
}

#[test]
fn an_edit_that_skips_its_rebuild_is_built_by_the_running_indexer() {
    // Edit while the indexer is busy, then close the file again: the final state
    // is the disk text, and the rebuild that the busy indexer owes must run.
    let ws = Ws::new("owed");
    let ide = Ide::new(Config::default());
    let (hook, entered, release) = holding_hook();
    ide.set_build_hook(Some(hook));
    let scan = ide.start_scan(std::slice::from_ref(&ws.root));
    entered
        .recv_timeout(Duration::from_secs(30))
        .expect("the scan build did not start");
    let lib = ws.path("lib/base/src/lib.rt");
    ide.set_file(&lib, Some(Arc::from("pub fn renamed() {}\n")));
    assert_eq!(symbol_names(&ide, &lib), ["renamed"]);
    release.send(()).unwrap();
    assert!(ide.wait_until_complete(Duration::from_secs(30)));
    scan.join().unwrap();
    assert_eq!(symbol_names(&ide, &lib), ["renamed"]);
    // The edit changed the file's skeleton, so the main file no longer finds `double`.
    let main = ws.path("app/src/main.rt");
    let at = MAIN.find("double(1)").unwrap() as u32;
    assert!(ide.snapshot().definition(&main, at).is_empty());
    ide.set_file(&lib, None);
    assert_eq!(symbol_names(&ide, &lib), ["double"]);
    assert_eq!(ide.snapshot().definition(&main, at).len(), 1);
}

#[test]
fn every_edit_is_visible_when_set_file_returns_while_the_scan_runs() {
    for round in 0..20 {
        let ws = Ws::new(&format!("stress{round}"));
        let ide = Ide::new(Config::default());
        let scan = ide.start_scan(std::slice::from_ref(&ws.root));
        let main = ws.path("app/src/main.rt");
        for n in 0..50 {
            let name = format!("edit_{round}_{n}");
            ide.set_file(&main, Some(Arc::from(format!("fn {name}() {{}}\n"))));
            assert_eq!(
                symbol_names(&ide, &main),
                std::slice::from_ref(&name),
                "round {round} edit {n}"
            );
        }
        assert!(ide.wait_until_complete(Duration::from_secs(30)));
        scan.join().unwrap();
        assert_eq!(symbol_names(&ide, &main), [format!("edit_{round}_49")]);
    }
}
