//! Full-session tests over an in-memory connection with a fake analysis.

use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use lsp_server::{Connection, Message, Notification, Request, RequestId, Response};
use lsp_types::Uri;
use rattle_lsp::analysis::{
    Analysis, ByteRange, Diag, Features, FileEdit, HoverInfo, Location, PrepareRename, RefusalInfo,
    RefusalSite, RenameEdits, RenameRefusal, Severity, Symbol, SymbolKind, TextEdit,
};
use rattle_lsp::{run, ServerError};
use serde_json::{json, Value};

const TIMEOUT: Duration = Duration::from_secs(10);

fn uri(s: &str) -> Uri {
    Uri::from_str(s).unwrap()
}

/// Fake analysis driven by the text:
/// - each `ERR` is an error diagnostic;
/// - each line `fn NAME ...` is a symbol, the first one with a child;
/// - definition of a word is its `fn WORD` declaration, or the word in the
///   unopened file `file:///other.rt` when this file has none;
/// - references are all whole-word occurrences;
/// - hover shows the word; the word `boom` panics.
#[derive(Default)]
struct Fake {
    files: HashMap<Uri, Arc<str>>,
    roots: Arc<Mutex<Vec<PathBuf>>>,
}

const OTHER: &str = "file:///other.rt";
const OTHER_TEXT: &str = "// ünï\nfn ext() {}\n";

fn words(text: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        let w = c.is_alphanumeric() || c == '_';
        match (w, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push((s, &text[s..i]));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, &text[s..]));
    }
    out
}

fn word_at(text: &str, offset: u32) -> Option<(usize, &str)> {
    let o = offset as usize;
    words(text)
        .into_iter()
        .find(|(s, w)| *s <= o && o <= s + w.len())
}

fn rng(s: usize, len: usize) -> ByteRange {
    ByteRange::new(s as u32, (s + len) as u32)
}

impl Analysis for Fake {
    fn set_file(&mut self, uri: &Uri, text: Option<Arc<str>>) {
        match text {
            Some(t) => self.files.insert(uri.clone(), t),
            None => self.files.remove(uri),
        };
    }

    fn diagnostics(&self, uri: &Uri) -> Vec<Diag> {
        let Some(t) = self.files.get(uri) else {
            return vec![];
        };
        t.match_indices("ERR")
            .map(|(i, _)| Diag::new(rng(i, 3), Severity::Error, "found ERR"))
            .collect()
    }

    fn document_symbols(&self, uri: &Uri) -> Vec<Symbol> {
        let Some(t) = self.files.get(uri) else {
            return vec![];
        };
        let mut out: Vec<Symbol> = Vec::new();
        let mut line_start = 0;
        for line in t.split_inclusive('\n') {
            if let Some(rest) = line.strip_prefix("fn ") {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                let trimmed = line.trim_end_matches(['\r', '\n']);
                let child = Symbol {
                    name: "inner".into(),
                    detail: None,
                    kind: SymbolKind::Variable,
                    range: rng(line_start + 3, name.len()),
                    selection_range: rng(line_start + 3, name.len()),
                    children: vec![],
                };
                out.push(Symbol {
                    name: name.clone(),
                    detail: Some("detail".into()),
                    kind: SymbolKind::Function,
                    range: rng(line_start, trimmed.len()),
                    selection_range: rng(line_start + 3, name.len()),
                    children: if out.is_empty() { vec![child] } else { vec![] },
                });
            }
            line_start += line.len();
        }
        out
    }

    fn definition(&self, uri: &Uri, offset: u32) -> Vec<Location> {
        let Some(t) = self.files.get(uri) else {
            return vec![];
        };
        let Some((_, w)) = word_at(t, offset) else {
            return vec![];
        };
        let decl = format!("fn {w}");
        if let Some(i) = t.find(&decl) {
            return vec![Location {
                uri: uri.clone(),
                range: rng(i + 3, w.len()),
            }];
        }
        if w == "ext" {
            let i = OTHER_TEXT.find("ext").unwrap();
            return vec![Location {
                uri: self::uri(OTHER),
                range: rng(i, 3),
            }];
        }
        vec![]
    }

    fn references(&self, uri: &Uri, offset: u32, include_decl: bool) -> Vec<Location> {
        let Some(t) = self.files.get(uri) else {
            return vec![];
        };
        let Some((_, w)) = word_at(t, offset) else {
            return vec![];
        };
        words(t)
            .into_iter()
            .filter(|(s, x)| *x == w && (include_decl || !t[..*s].ends_with("fn ")))
            .map(|(s, x)| Location {
                uri: uri.clone(),
                range: rng(s, x.len()),
            })
            .collect()
    }

    fn hover(&self, uri: &Uri, offset: u32) -> Option<HoverInfo> {
        let t = self.files.get(uri)?;
        let (s, w) = word_at(t, offset)?;
        if w == "boom" {
            panic!("analysis exploded");
        }
        Some(HoverInfo {
            markdown: format!("`{w}`"),
            range: Some(rng(s, w.len())),
        })
    }

    fn text(&self, uri: &Uri) -> Option<Arc<str>> {
        (uri.as_str() == OTHER).then(|| Arc::from(OTHER_TEXT))
    }

    fn set_workspace_roots(&mut self, roots: &[PathBuf]) {
        *self.roots.lock().unwrap() = roots.to_vec();
    }
}

struct Client {
    conn: Connection,
    server: Option<JoinHandle<Result<(), ServerError>>>,
    next_id: i32,
    notifications: Vec<Notification>,
}

impl Client {
    fn start() -> Client {
        Client::start_with(Fake::default())
    }

    fn start_with(fake: Fake) -> Client {
        Client::start_boxed(Box::new(fake))
    }

    fn start_boxed(analysis: Box<dyn Analysis>) -> Client {
        let (server_side, client_side) = Connection::memory();
        let server = std::thread::spawn(move || run(server_side, analysis));
        Client {
            conn: client_side,
            server: Some(server),
            next_id: 1,
            notifications: vec![],
        }
    }

    fn send(&self, m: impl Into<Message>) {
        self.conn.sender.send(m.into()).unwrap();
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(Notification::new(method.to_owned(), params));
    }

    fn recv(&mut self) -> Message {
        self.conn
            .receiver
            .recv_timeout(TIMEOUT)
            .expect("timed out waiting for the server")
    }

    /// Sends a request and returns its response; notifications received on
    /// the way are queued.
    fn request(&mut self, method: &str, params: Value) -> Response {
        let id = RequestId::from(self.next_id);
        self.next_id += 1;
        self.send(Request::new(id.clone(), method.to_owned(), params));
        loop {
            match self.recv() {
                Message::Response(r) if r.id == id => return r,
                Message::Response(r) => panic!("unexpected response {r:?}"),
                Message::Notification(n) => self.notifications.push(n),
                Message::Request(r) => panic!("unexpected server request {r:?}"),
            }
        }
    }

    fn ok(&mut self, method: &str, params: Value) -> Value {
        let r = self.request(method, params);
        assert!(r.error.is_none(), "{method}: {:?}", r.error);
        r.result.unwrap_or(Value::Null)
    }

    fn err_code(&mut self, method: &str, params: Value) -> i32 {
        let r = self.request(method, params);
        r.error
            .unwrap_or_else(|| panic!("{method} unexpectedly succeeded: {:?}", r.result))
            .code
    }

    /// Waits for the next `publishDiagnostics` for `uri`.
    fn diagnostics(&mut self, uri: &str) -> Value {
        loop {
            if let Some(pos) = self.notifications.iter().position(|n| {
                n.method == "textDocument/publishDiagnostics" && n.params["uri"] == uri
            }) {
                return self.notifications.remove(pos).params;
            }
            match self.recv() {
                Message::Notification(n) => self.notifications.push(n),
                other => panic!("unexpected message {other:?}"),
            }
        }
    }

    fn initialize(&mut self, params: Value) -> Value {
        let r = self.ok("initialize", params);
        self.notify("initialized", json!({}));
        r
    }

    fn open(&mut self, uri: &str, text: &str, version: i32) {
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument": {"uri": uri, "languageId": "rattle", "version": version, "text": text}}),
        );
    }

    fn shutdown(mut self) -> Result<(), ServerError> {
        assert_eq!(self.ok("shutdown", Value::Null), Value::Null);
        self.notify("exit", Value::Null);
        self.server
            .take()
            .unwrap()
            .join()
            .expect("server thread panicked")
    }
}

fn init_params(encodings: Option<Value>) -> Value {
    let general = encodings.map(|e| json!({"positionEncodings": e}));
    json!({
        "processId": null,
        "rootUri": null,
        "capabilities": { "general": general },
    })
}

const A: &str = "file:///tmp/a.rt";

#[test]
fn utf16_negotiation_and_capabilities() {
    let mut c = Client::start();
    let r = c.initialize(init_params(None));
    let caps = &r["capabilities"];
    assert_eq!(caps["positionEncoding"], "utf-16");
    assert_eq!(caps["textDocumentSync"]["openClose"], true);
    assert_eq!(caps["textDocumentSync"]["change"], 2);
    assert_eq!(caps["textDocumentSync"]["save"]["includeText"], false);
    assert_eq!(caps["documentSymbolProvider"], true);
    assert_eq!(caps["definitionProvider"], true);
    assert_eq!(caps["referencesProvider"], true);
    assert_eq!(caps["hoverProvider"], true);
    assert_eq!(r["serverInfo"]["name"], "rattle-lsp");
    // Nothing is advertised beyond what is wired.
    let mut keys: Vec<&String> = caps.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "definitionProvider",
            "documentSymbolProvider",
            "hoverProvider",
            "positionEncoding",
            "referencesProvider",
            "textDocumentSync"
        ]
    );
    c.shutdown().unwrap();
}

#[test]
fn client_offering_only_utf16_or_utf32_gets_utf16() {
    for offer in [json!(["utf-16"]), json!(["utf-32", "utf-16"])] {
        let mut c = Client::start();
        let r = c.initialize(init_params(Some(offer)));
        assert_eq!(r["capabilities"]["positionEncoding"], "utf-16");
        c.shutdown().unwrap();
    }
}

#[test]
fn utf8_negotiation_changes_columns() {
    let mut c = Client::start();
    let r = c.initialize(init_params(Some(json!(["utf-8", "utf-16"]))));
    assert_eq!(r["capabilities"]["positionEncoding"], "utf-8");
    // é = 2 bytes, U+1D11E = 4 bytes, space = 1: ERR starts at byte column 7.
    c.open(A, "é𝄞 ERR\n", 1);
    let d = c.diagnostics(A);
    assert_eq!(
        d["diagnostics"][0]["range"],
        json!({"start": {"line": 0, "character": 7}, "end": {"line": 0, "character": 10}})
    );
    c.shutdown().unwrap();
}

#[test]
fn full_session_utf16() {
    let roots = Arc::new(Mutex::new(Vec::new()));
    let mut c = Client::start_with(Fake {
        roots: roots.clone(),
        ..Fake::default()
    });
    let mut params = init_params(None);
    params["workspaceFolders"] = json!([{"uri": "file:///work/proj", "name": "proj"}]);
    c.initialize(params);
    if cfg!(unix) {
        assert_eq!(*roots.lock().unwrap(), vec![PathBuf::from("/work/proj")]);
    }

    // Open: é (1 unit) + U+1D11E (2 units) + space -> ERR at column 4.
    c.open(A, "é𝄞 ERR\nfn main() { main() }\nfn two() {}\n", 1);
    let d = c.diagnostics(A);
    assert_eq!(d["version"], 1);
    assert_eq!(d["diagnostics"].as_array().unwrap().len(), 1);
    let diag = &d["diagnostics"][0];
    assert_eq!(
        diag["range"],
        json!({"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 7}})
    );
    assert_eq!(diag["severity"], 1);
    assert_eq!(diag["message"], "found ERR");
    assert_eq!(diag["source"], "rattle");

    // Incremental change: insert "中" before ERR (line 0, col 3) and fix nothing else.
    c.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": A, "version": 2},
            "contentChanges": [{"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 3}}, "text": "中"}]
        }),
    );
    let d = c.diagnostics(A);
    assert_eq!(d["version"], 2);
    assert_eq!(
        d["diagnostics"][0]["range"]["start"],
        json!({"line": 0, "character": 5})
    );
    assert_eq!(
        d["diagnostics"][0]["range"]["end"],
        json!({"line": 0, "character": 8})
    );

    // Another edit that removes the error: replace "ERR" with "ok".
    c.notify(
        "textDocument/didChange",
        json!({
            "textDocument": {"uri": A, "version": 3},
            "contentChanges": [{"range": {"start": {"line": 0, "character": 5}, "end": {"line": 0, "character": 8}}, "text": "ok"}]
        }),
    );
    let d = c.diagnostics(A);
    assert_eq!(d["version"], 3);
    assert_eq!(d["diagnostics"], json!([]));

    // Document symbols: nested, LSP ranges.
    let syms = c.ok(
        "textDocument/documentSymbol",
        json!({"textDocument": {"uri": A}}),
    );
    let syms = syms.as_array().unwrap();
    assert_eq!(syms.len(), 2);
    assert_eq!(syms[0]["name"], "main");
    assert_eq!(syms[0]["kind"], 12);
    assert_eq!(
        syms[0]["selectionRange"],
        json!({"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 7}})
    );
    assert_eq!(syms[0]["children"][0]["name"], "inner");
    assert!(syms[1].get("children").is_none());

    // Definition of the call `main()` on line 1 (col 14) -> the declaration.
    let pos = |l: u32, ch: u32| json!({"textDocument": {"uri": A}, "position": {"line": l, "character": ch}});
    let def = c.ok("textDocument/definition", pos(1, 14));
    assert_eq!(
        def,
        json!([{"uri": A, "range": {"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 7}}}])
    );

    // Definition in a file that is not open converts through the analysis text.
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": A, "version": 4}, "contentChanges": [{"text": "fn go() { ext() }\n"}]}),
    );
    let _ = c.diagnostics(A);
    let def = c.ok("textDocument/definition", pos(0, 10));
    assert_eq!(
        def,
        json!([{"uri": OTHER, "range": {"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 6}}}])
    );

    // References with and without the declaration.
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": A, "version": 5}, "contentChanges": [{"text": "fn 𝄞f() { f() }\n"}]}),
    );
    let _ = c.diagnostics(A);
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": A, "version": 6}, "contentChanges": [{"text": "fn f() { f() }\n"}]}),
    );
    let _ = c.diagnostics(A);
    let refs_params = |decl: bool| json!({"textDocument": {"uri": A}, "position": {"line": 0, "character": 9}, "context": {"includeDeclaration": decl}});
    let all = c.ok("textDocument/references", refs_params(true));
    assert_eq!(all.as_array().unwrap().len(), 2);
    let no_decl = c.ok("textDocument/references", refs_params(false));
    assert_eq!(
        no_decl,
        json!([{"uri": A, "range": {"start": {"line": 0, "character": 9}, "end": {"line": 0, "character": 10}}}])
    );

    // Hover.
    let h = c.ok("textDocument/hover", pos(0, 9));
    assert_eq!(h["contents"], json!({"kind": "markdown", "value": "`f`"}));
    assert_eq!(
        h["range"],
        json!({"start": {"line": 0, "character": 9}, "end": {"line": 0, "character": 10}})
    );
    // Hover over whitespace -> null.
    assert_eq!(c.ok("textDocument/hover", pos(0, 14)), Value::Null);
    // Unknown document -> null / empty.
    let unknown = json!({"textDocument": {"uri": "file:///nope.rt"}, "position": {"line": 0, "character": 0}});
    assert_eq!(c.ok("textDocument/hover", unknown), Value::Null);

    // Save re-publishes; close publishes an empty list.
    c.notify("textDocument/didSave", json!({"textDocument": {"uri": A}}));
    let d = c.diagnostics(A);
    assert_eq!(d["diagnostics"], json!([]));
    c.notify("textDocument/didClose", json!({"textDocument": {"uri": A}}));
    let d = c.diagnostics(A);
    assert_eq!(d["diagnostics"], json!([]));
    assert!(d.get("version").is_none());
    // After close the document is gone.
    assert_eq!(c.ok("textDocument/hover", pos(0, 9)), Value::Null);

    c.shutdown().unwrap();
}

#[test]
fn unknown_method_and_bad_params() {
    let mut c = Client::start();
    c.initialize(init_params(None));
    assert_eq!(c.err_code("textDocument/frobnicate", json!({})), -32601);
    assert_eq!(c.err_code("textDocument/hover", json!({})), -32602);
    assert_eq!(c.err_code("textDocument/hover", Value::Null), -32602);
    assert_eq!(
        c.err_code(
            "textDocument/references",
            json!({"textDocument": {"uri": A}})
        ),
        -32602
    );
    // Cancel and unknown notifications are tolerated, and malformed
    // notification params do not kill the server.
    c.notify("$/cancelRequest", json!({"id": 99}));
    c.notify("$/somethingNew", json!({}));
    c.notify("textDocument/didOpen", json!({"bogus": true}));
    c.notify(
        "textDocument/didChange",
        json!({"textDocument": {"uri": "file:///never.rt", "version": 1}, "contentChanges": []}),
    );
    assert_eq!(c.err_code("textDocument/frobnicate", json!({})), -32601);
    c.shutdown().unwrap();
}

#[test]
fn analysis_panic_becomes_internal_error_and_server_survives() {
    let mut c = Client::start();
    c.initialize(init_params(None));
    c.open(A, "boom ok\n", 1);
    let _ = c.diagnostics(A);
    let pos =
        |ch: u32| json!({"textDocument": {"uri": A}, "position": {"line": 0, "character": ch}});
    assert_eq!(c.err_code("textDocument/hover", pos(1)), -32603);
    // Still serving.
    let h = c.ok("textDocument/hover", pos(5));
    assert_eq!(h["contents"]["value"], "`ok`");
    c.shutdown().unwrap();
}

#[test]
fn requests_after_shutdown_are_rejected_and_exit_is_clean() {
    let mut c = Client::start();
    c.initialize(init_params(None));
    assert_eq!(c.ok("shutdown", Value::Null), Value::Null);
    assert_eq!(c.err_code("textDocument/hover", json!({})), -32600);
    c.notify("exit", Value::Null);
    assert!(c.server.take().unwrap().join().unwrap().is_ok());
}

#[test]
fn exit_without_shutdown_is_an_error() {
    let mut c = Client::start();
    c.initialize(init_params(None));
    c.notify("exit", Value::Null);
    assert!(c.server.take().unwrap().join().unwrap().is_err());
}

#[test]
fn invalid_initialize_params_get_an_error_response() {
    let mut c = Client::start();
    let r = c.request("initialize", json!({"capabilities": 5}));
    assert_eq!(r.error.unwrap().code, -32602);
    assert!(c.server.take().unwrap().join().unwrap().is_err());
}

#[test]
fn disconnect_without_exit_is_an_error() {
    let c = Client::start_with(Fake::default());
    let Client { conn, server, .. } = c;
    drop(conn);
    assert!(server.unwrap().join().unwrap().is_err());
}

// ---- the real analysis over a temp workspace ----

mod workspace_session {
    use super::*;
    use rattle_lsp::paths::path_to_uri;
    use rattle_lsp::IdeAnalysis;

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

impl Point {
    pub fn new(x: u32) -> Point {
        Point { x }
    }
}
";
    const MAIN: &str = "use base::double;
use base::shapes::Point;

fn main() -> u32 {
    let p = Point::new(3);
    helper(double(p.x))
}

fn helper(v: u32) -> u32 {
    double(v)
}
";

    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(root: &std::path::Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// The LSP position of the `n`th occurrence of `needle` (ASCII text).
    fn at(text: &str, needle: &str, n: usize) -> Value {
        let off = text.match_indices(needle).nth(n).unwrap().0;
        let line = text[..off].matches('\n').count();
        let col = off - text[..off].rfind('\n').map(|i| i + 1).unwrap_or(0);
        json!({"line": line, "character": col})
    }

    fn file_uri(root: &std::path::Path, rel: &str) -> String {
        path_to_uri(&root.join(rel)).unwrap().as_str().to_owned()
    }

    #[test]
    fn two_crates_end_to_end() {
        let root = std::env::temp_dir().join(format!("rattle-lsp-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _cleanup = Temp(root.clone());
        write(&root, "MODULE.bazel", "module(name = \"w\")\n");
        write(
            &root,
            "lib/base/BUILD.bazel",
            "rattle_library(name = \"base\")\n",
        );
        write(&root, "lib/base/src/lib.rt", LIB);
        write(&root, "lib/base/src/shapes.rt", SHAPES);
        write(
            &root,
            "app/BUILD.bazel",
            "rattle_binary(name = \"app\", deps = [\"//lib/base\"])\n",
        );
        write(&root, "app/src/main.rt", MAIN);

        let analysis = IdeAnalysis::new();
        let ide = analysis.ide().clone();
        let mut c = Client::start_boxed(Box::new(analysis));
        let mut params = init_params(None);
        params["workspaceFolders"] = json!([{"uri": file_uri(&root, ""), "name": "w"}]);
        let r = c.initialize(params);
        let caps = &r["capabilities"];
        assert_eq!(caps["workspaceSymbolProvider"], true);
        assert_eq!(caps["callHierarchyProvider"], true);
        assert_eq!(caps["definitionProvider"], true);
        assert!(
            ide.wait_until_complete(Duration::from_secs(30)),
            "indexing did not finish"
        );

        let main_uri = file_uri(&root, "app/src/main.rt");
        let lib_uri = file_uri(&root, "lib/base/src/lib.rt");
        let shapes_uri = file_uri(&root, "lib/base/src/shapes.rt");
        c.open(&main_uri, MAIN, 1);
        assert_eq!(c.diagnostics(&main_uri)["diagnostics"], json!([]));
        c.open(&lib_uri, LIB, 1);
        let _ = c.diagnostics(&lib_uri);

        // Definition across crates: `double` in main.rt -> lib.rt, a file that is open.
        let at_double = at(MAIN, "double", 1);
        let def = c.ok(
            "textDocument/definition",
            json!({"textDocument": {"uri": main_uri}, "position": at_double}),
        );
        let def = def.as_array().unwrap();
        assert_eq!(def.len(), 1);
        assert_eq!(def[0]["uri"], lib_uri);
        assert_eq!(def[0]["range"]["start"], at(LIB, "double", 0));

        // Definition into a file that is not open: `Point::new` -> shapes.rt.
        let def = c.ok(
            "textDocument/definition",
            json!({"textDocument": {"uri": main_uri}, "position": at(MAIN, "new", 0)}),
        );
        assert_eq!(def[0]["uri"], shapes_uri);
        assert_eq!(def[0]["range"]["start"], at(SHAPES, "new", 0));

        // References of `double`: the declaration and three uses in main.rt.
        let refs = c.ok(
            "textDocument/references",
            json!({"textDocument": {"uri": lib_uri}, "position": at(LIB, "double", 0), "context": {"includeDeclaration": true}}),
        );
        let refs = refs.as_array().unwrap();
        assert_eq!(
            refs.iter().filter(|r| r["uri"] == main_uri).count(),
            3,
            "{refs:?}"
        );
        assert_eq!(refs.iter().filter(|r| r["uri"] == lib_uri).count(), 1);

        // Hover shows the contract clause verbatim.
        let h = c.ok(
            "textDocument/hover",
            json!({"textDocument": {"uri": main_uri}, "position": at_double}),
        );
        let md = h["contents"]["value"].as_str().unwrap();
        assert!(md.contains("pub fn double(x: u32) -> u32"), "{md}");
        assert!(md.contains("requires { x > 0 }"), "{md}");
        assert!(md.contains("Twice the number."), "{md}");

        // Workspace symbols are fuzzy and reach files that are not open.
        let syms = c.ok("workspace/symbol", json!({"query": "dbl"}));
        let syms = syms.as_array().unwrap();
        assert!(
            syms.iter()
                .any(|s| s["name"] == "double" && s["location"]["uri"] == lib_uri),
            "{syms:?}"
        );
        let syms = c.ok("workspace/symbol", json!({"query": "Point"}));
        assert_eq!(syms[0]["name"], "Point");
        assert_eq!(syms[0]["location"]["uri"], shapes_uri);

        // Document symbols come back nested.
        c.open(&shapes_uri, SHAPES, 1);
        let _ = c.diagnostics(&shapes_uri);
        let ds = c.ok(
            "textDocument/documentSymbol",
            json!({"textDocument": {"uri": shapes_uri}}),
        );
        let point = ds
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == "Point")
            .unwrap();
        assert_eq!(point["children"][0]["name"], "x");

        // Call hierarchy: callers of `double`, then what `main` calls.
        let items = c.ok(
            "textDocument/prepareCallHierarchy",
            json!({"textDocument": {"uri": lib_uri}, "position": at(LIB, "double", 0)}),
        );
        let item = items[0].clone();
        assert_eq!(item["name"], "double");
        let incoming = c.ok("callHierarchy/incomingCalls", json!({"item": item}));
        let incoming = incoming.as_array().unwrap();
        let names: Vec<&str> = incoming
            .iter()
            .map(|i| i["from"]["name"].as_str().unwrap())
            .collect();
        assert!(
            names.contains(&"main") && names.contains(&"helper"),
            "{names:?}"
        );
        let helper = incoming
            .iter()
            .find(|i| i["from"]["name"] == "helper")
            .unwrap();
        assert_eq!(helper["fromRanges"][0]["start"], at(MAIN, "double(v)", 0));

        let items = c.ok(
            "textDocument/prepareCallHierarchy",
            json!({"textDocument": {"uri": main_uri}, "position": at(MAIN, "main", 0)}),
        );
        let outgoing = c.ok("callHierarchy/outgoingCalls", json!({"item": items[0]}));
        let names: Vec<&str> = outgoing
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["to"]["name"].as_str().unwrap())
            .collect();
        assert!(
            names.contains(&"helper") && names.contains(&"double"),
            "{names:?}"
        );

        // An item without the data the server put there is a parameter error.
        let mut bad = items[0].clone();
        bad.as_object_mut().unwrap().remove("data");
        assert_eq!(
            c.err_code("callHierarchy/incomingCalls", json!({"item": bad})),
            -32602
        );

        // Editing a buffer is seen by the next query, and syntax errors are reported.
        c.notify(
            "textDocument/didChange",
            json!({"textDocument": {"uri": main_uri, "version": 2}, "contentChanges": [{"text": "fn main( {"}]}),
        );
        let d = c.diagnostics(&main_uri);
        assert!(!d["diagnostics"].as_array().unwrap().is_empty());

        c.shutdown().unwrap();
    }

    #[test]
    fn a_session_without_a_workspace_still_works() {
        let analysis = IdeAnalysis::new();
        let mut c = Client::start_boxed(Box::new(analysis));
        c.initialize(init_params(None));
        let root = std::env::temp_dir().join(format!("rattle-lsp-lone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _cleanup = Temp(root.clone());
        write(&root, "one.rt", "fn a() {}\nfn b() { a(); }\n");
        let uri = file_uri(&root, "one.rt");
        c.open(&uri, "fn a() {}\nfn b() { a(); }\n", 1);
        let _ = c.diagnostics(&uri);
        let def = c.ok(
            "textDocument/definition",
            json!({"textDocument": {"uri": uri}, "position": {"line": 1, "character": 9}}),
        );
        assert_eq!(def[0]["range"]["start"], json!({"line": 0, "character": 3}));
        c.shutdown().unwrap();
    }
}

#[test]
fn optional_methods_are_not_routed_unless_advertised() {
    // The fake analysis implements neither, so the methods do not exist.
    let mut c = Client::start();
    let r = c.initialize(init_params(None));
    assert!(r["capabilities"].get("workspaceSymbolProvider").is_none());
    assert!(r["capabilities"].get("callHierarchyProvider").is_none());
    assert_eq!(
        c.err_code("workspace/symbol", json!({"query": "x"})),
        -32601
    );
    assert_eq!(
        c.err_code(
            "textDocument/prepareCallHierarchy",
            json!({"textDocument": {"uri": A}, "position": {"line": 0, "character": 0}})
        ),
        -32601
    );
    c.shutdown().unwrap();
}

// ---- rename ----

/// A fake that renames every whole-word occurrence in the file (and `ext` in the file that is not open).
/// Renaming to `taken` is refused with a collision that names a place.
#[derive(Default)]
struct RenameFake {
    files: HashMap<Uri, Arc<str>>,
}

impl Analysis for RenameFake {
    fn set_file(&mut self, uri: &Uri, text: Option<Arc<str>>) {
        match text {
            Some(t) => self.files.insert(uri.clone(), t),
            None => self.files.remove(uri),
        };
    }
    fn diagnostics(&self, _uri: &Uri) -> Vec<Diag> {
        vec![]
    }
    fn document_symbols(&self, _uri: &Uri) -> Vec<Symbol> {
        vec![]
    }
    fn definition(&self, _uri: &Uri, _offset: u32) -> Vec<Location> {
        vec![]
    }
    fn references(&self, _uri: &Uri, _offset: u32, _include_decl: bool) -> Vec<Location> {
        vec![]
    }
    fn hover(&self, _uri: &Uri, _offset: u32) -> Option<HoverInfo> {
        None
    }
    fn text(&self, uri: &Uri) -> Option<Arc<str>> {
        (uri.as_str() == OTHER).then(|| Arc::from(OTHER_TEXT))
    }
    fn features(&self) -> Features {
        Features {
            rename: true,
            ..Features::default()
        }
    }
    fn prepare_rename(&self, uri: &Uri, offset: u32) -> Result<PrepareRename, RenameRefusal> {
        let t = self
            .files
            .get(uri)
            .ok_or(RenameRefusal::NothingToRename(RefusalInfo::new(
                "Rename refused: unknown file.",
            )))?;
        match word_at(t, offset) {
            Some((s, w)) if w != "fn" => Ok(PrepareRename {
                range: rng(s, w.len()),
                placeholder: w.to_owned(),
            }),
            Some((_, w)) => Err(RenameRefusal::NotAName(RefusalInfo::new(format!(
                "Rename refused: `{w}` is a keyword."
            )))),
            None => Err(RenameRefusal::NothingToRename(RefusalInfo::new(
                "Rename refused: there is no name at this position.",
            ))),
        }
    }
    fn rename(&self, uri: &Uri, offset: u32, new_name: &str) -> Result<RenameEdits, RenameRefusal> {
        let t = self
            .files
            .get(uri)
            .ok_or(RenameRefusal::NothingToRename(RefusalInfo::new(
                "Rename refused: unknown file.",
            )))?;
        let Some((_, w)) = word_at(t, offset) else {
            return Err(RenameRefusal::NothingToRename(RefusalInfo::new(
                "Rename refused: there is no name at this position.",
            )));
        };
        if new_name == "taken" {
            let site = RefusalSite {
                uri: uri.clone(),
                range: rng(0, 1),
                line: 1,
                shown: "a.rt:1".into(),
            };
            return Err(RenameRefusal::Collision(RefusalInfo {
                message:
                    "Rename refused: `taken` is already defined in the same scope (e.g. a.rt:1)."
                        .into(),
                sites: vec![site],
                total: 1,
            }));
        }
        let edits_in = |text: &str| -> Vec<TextEdit> {
            words(text)
                .into_iter()
                .filter(|(_, x)| *x == w)
                .map(|(s, x)| TextEdit {
                    range: rng(s, x.len()),
                    new_text: new_name.to_owned(),
                })
                .collect()
        };
        let mut files = vec![FileEdit {
            uri: uri.clone(),
            edits: edits_in(t),
        }];
        if w == "ext" {
            files.push(FileEdit {
                uri: self::uri(OTHER),
                edits: edits_in(OTHER_TEXT),
            });
        }
        Ok(RenameEdits { files })
    }
}

fn rename_params(documents_changes: bool) -> Value {
    let mut p = init_params(None);
    if documents_changes {
        p["capabilities"]["workspace"] = json!({"workspaceEdit": {"documentChanges": true}});
    }
    p
}

#[test]
fn rename_is_advertised_only_when_the_analysis_has_it() {
    let mut c = Client::start();
    let r = c.initialize(init_params(None));
    assert!(r["capabilities"].get("renameProvider").is_none());
    assert_eq!(
        c.err_code("textDocument/rename", json!({"textDocument": {"uri": A}, "position": {"line": 0, "character": 0}, "newName": "x"})),
        -32601
    );
    c.shutdown().unwrap();
    let mut c = Client::start_boxed(Box::new(RenameFake::default()));
    let r = c.initialize(init_params(None));
    assert_eq!(
        r["capabilities"]["renameProvider"],
        json!({"prepareProvider": true})
    );
    c.shutdown().unwrap();
}

#[test]
fn prepare_rename_returns_the_range_and_placeholder_and_refusals_are_errors() {
    let mut c = Client::start_boxed(Box::new(RenameFake::default()));
    c.initialize(init_params(None));
    // é is one UTF-16 unit and two bytes: `foo` is at column 3.
    c.open(A, "é foo(foo)\n\nfn x\n", 1);
    let _ = c.diagnostics(A);
    let pos = |l: u32, ch: u32| json!({"textDocument": {"uri": A}, "position": {"line": l, "character": ch}});
    let r = c.ok("textDocument/prepareRename", pos(0, 4));
    assert_eq!(r["placeholder"], "foo");
    assert_eq!(
        r["range"],
        json!({"start": {"line": 0, "character": 2}, "end": {"line": 0, "character": 5}})
    );
    // A refusal is a request failure with the sentence as its message.
    let resp = c.request("textDocument/prepareRename", pos(2, 1));
    let e = resp.error.unwrap();
    assert_eq!(e.code, -32803);
    assert_eq!(e.message, "Rename refused: `fn` is a keyword.");
    let resp = c.request("textDocument/prepareRename", pos(1, 0));
    assert!(resp.error.unwrap().message.contains("no name"));
    // A document that is not open.
    let resp = c.request(
        "textDocument/prepareRename",
        json!({"textDocument": {"uri": "file:///never.rt"}, "position": {"line": 0, "character": 0}}),
    );
    let e = resp.error.unwrap();
    assert_eq!(e.code, -32803);
    assert!(e.message.starts_with("Rename refused:"), "{}", e.message);
    c.shutdown().unwrap();
}

#[test]
fn rename_returns_changes_or_versioned_document_changes() {
    for versioned in [false, true] {
        let mut c = Client::start_boxed(Box::new(RenameFake::default()));
        c.initialize(rename_params(versioned));
        c.open(A, "é ext(ext)\n", 7);
        let _ = c.diagnostics(A);
        let params = json!({"textDocument": {"uri": A}, "position": {"line": 0, "character": 3}, "newName": "other"});
        let r = c.ok("textDocument/rename", params);
        let first = json!({"range": {"start": {"line": 0, "character": 2}, "end": {"line": 0, "character": 5}}, "newText": "other"});
        let second = json!({"range": {"start": {"line": 0, "character": 6}, "end": {"line": 0, "character": 9}}, "newText": "other"});
        let in_other = json!({"range": {"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 6}}, "newText": "other"});
        if versioned {
            assert!(r.get("changes").is_none());
            let docs = r["documentChanges"].as_array().unwrap();
            assert_eq!(docs.len(), 2, "{r}");
            assert_eq!(docs[0]["textDocument"], json!({"uri": A, "version": 7}));
            assert_eq!(docs[0]["edits"], json!([first, second]));
            // The file that is not open has no version.
            assert_eq!(
                docs[1]["textDocument"],
                json!({"uri": OTHER, "version": null})
            );
            assert_eq!(docs[1]["edits"], json!([in_other]));
        } else {
            assert!(r.get("documentChanges").is_none());
            assert_eq!(r["changes"][A], json!([first, second]));
            assert_eq!(r["changes"][OTHER], json!([in_other]));
        }
        c.shutdown().unwrap();
    }
}

#[test]
fn a_refused_rename_is_an_error_with_the_message_and_no_edit() {
    let mut c = Client::start_boxed(Box::new(RenameFake::default()));
    c.initialize(rename_params(true));
    c.open(A, "foo(foo)\n\n", 1);
    let _ = c.diagnostics(A);
    let resp = c.request(
        "textDocument/rename",
        json!({"textDocument": {"uri": A}, "position": {"line": 0, "character": 1}, "newName": "taken"}),
    );
    assert!(resp.result.is_none());
    let e = resp.error.unwrap();
    assert_eq!(e.code, -32803);
    assert_eq!(
        e.message,
        "Rename refused: `taken` is already defined in the same scope (e.g. a.rt:1)."
    );
    let resp = c.request(
        "textDocument/rename",
        json!({"textDocument": {"uri": A}, "position": {"line": 1, "character": 0}, "newName": "x"}),
    );
    assert!(resp.error.unwrap().message.contains("no name"));
    // Bad params.
    assert_eq!(
        c.err_code("textDocument/rename", json!({"textDocument": {"uri": A}})),
        -32602
    );
    c.shutdown().unwrap();
}

mod rename_over_the_workspace {
    use super::*;
    use rattle_lsp::paths::path_to_uri;
    use rattle_lsp::IdeAnalysis;

    const LIB: &str = "pub fn double(x: u32) -> u32 {\n    x + x\n}\n";
    const MAIN: &str =
        "use base::double;\n\nfn main() -> u32 {\n    let value = double(2);\n    value\n}\n";

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(root: &std::path::Path, rel: &str, text: &str) {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn pos(text: &str, needle: &str) -> Value {
        let off = text.find(needle).unwrap();
        let line = text[..off].matches('\n').count();
        let col = off - text[..off].rfind('\n').map(|i| i + 1).unwrap_or(0);
        json!({"line": line, "character": col})
    }

    #[test]
    fn rename_and_refusal_through_the_real_analysis() {
        let root = std::env::temp_dir().join(format!("rattle-lsp-rename-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _cleanup = Temp(root.clone());
        write(&root, "MODULE.bazel", "module(name = \"w\")\n");
        write(
            &root,
            "lib/base/BUILD.bazel",
            "rattle_library(name = \"base\")\n",
        );
        write(&root, "lib/base/src/lib.rt", LIB);
        write(
            &root,
            "app/BUILD.bazel",
            "rattle_binary(name = \"app\", deps = [\"//lib/base\"])\n",
        );
        write(&root, "app/src/main.rt", MAIN);
        let uri_of = |rel: &str| path_to_uri(&root.join(rel)).unwrap().as_str().to_owned();

        let analysis = IdeAnalysis::new();
        let ide = analysis.ide().clone();
        let mut c = Client::start_boxed(Box::new(analysis));
        let mut params = rename_params(true);
        params["workspaceFolders"] = json!([{"uri": uri_of(""), "name": "w"}]);
        let r = c.initialize(params);
        assert_eq!(
            r["capabilities"]["renameProvider"],
            json!({"prepareProvider": true})
        );
        assert!(ide.wait_until_complete(Duration::from_secs(30)));
        let (main_uri, lib_uri) = (uri_of("app/src/main.rt"), uri_of("lib/base/src/lib.rt"));
        c.open(&main_uri, MAIN, 3);
        let _ = c.diagnostics(&main_uri);

        // The name at a use, then the item renamed from there: the definition is in a file that is not open.
        let p = c.ok(
            "textDocument/prepareRename",
            json!({"textDocument": {"uri": main_uri}, "position": pos(MAIN, "double(2)")}),
        );
        assert_eq!(p["placeholder"], "double");
        let r = c.ok(
            "textDocument/rename",
            json!({"textDocument": {"uri": main_uri}, "position": pos(MAIN, "double(2)"), "newName": "twice"}),
        );
        let docs = r["documentChanges"].as_array().unwrap();
        assert_eq!(docs.len(), 2, "{r}");
        let main_edit = docs
            .iter()
            .find(|d| d["textDocument"]["uri"] == main_uri)
            .unwrap();
        assert_eq!(main_edit["textDocument"]["version"], 3);
        assert_eq!(main_edit["edits"].as_array().unwrap().len(), 2);
        let lib_edit = docs
            .iter()
            .find(|d| d["textDocument"]["uri"] == lib_uri)
            .unwrap();
        assert_eq!(lib_edit["textDocument"]["version"], Value::Null);
        assert_eq!(
            lib_edit["edits"][0]["range"]["start"],
            json!({"line": 0, "character": 7})
        );
        assert_eq!(lib_edit["edits"][0]["newText"], "twice");

        // The parameter, with the plain `changes` shape for a client that wants it.
        let mut c2 = {
            let analysis = IdeAnalysis::new();
            let ide = analysis.ide().clone();
            let mut c2 = Client::start_boxed(Box::new(analysis));
            let mut params = rename_params(false);
            params["workspaceFolders"] = json!([{"uri": uri_of(""), "name": "w"}]);
            c2.initialize(params);
            assert!(ide.wait_until_complete(Duration::from_secs(30)));
            c2
        };
        c2.open(&lib_uri, LIB, 1);
        let _ = c2.diagnostics(&lib_uri);
        let r = c2.ok(
            "textDocument/rename",
            json!({"textDocument": {"uri": lib_uri}, "position": pos(LIB, "x: u32"), "newName": "n"}),
        );
        assert!(r.get("documentChanges").is_none());
        assert_eq!(r["changes"][&lib_uri].as_array().unwrap().len(), 3);
        c2.shutdown().unwrap();

        // A refusal: a keyword as the new name, and a name that is not a name.
        let resp = c.request(
            "textDocument/rename",
            json!({"textDocument": {"uri": main_uri}, "position": pos(MAIN, "double(2)"), "newName": "fn"}),
        );
        let e = resp.error.unwrap();
        assert_eq!(e.code, -32803);
        assert!(
            e.message.starts_with("Rename refused: `fn` is a keyword"),
            "{}",
            e.message
        );
        let resp = c.request(
            "textDocument/prepareRename",
            json!({"textDocument": {"uri": main_uri}, "position": pos(MAIN, "fn main")}),
        );
        assert!(resp
            .error
            .unwrap()
            .message
            .starts_with("Rename refused: `fn` is a keyword"));
        c.shutdown().unwrap();
    }
}

// ---- a newer analysis lands in the background ----

/// Reports whatever diagnostics the test last stored; `generation` moves when it stores new ones.
struct Late {
    diags: Arc<Mutex<Vec<Diag>>>,
    generation: Arc<std::sync::atomic::AtomicU64>,
}

impl Analysis for Late {
    fn set_file(&mut self, _uri: &Uri, _text: Option<Arc<str>>) {}
    fn diagnostics(&self, _uri: &Uri) -> Vec<Diag> {
        self.diags.lock().unwrap().clone()
    }
    fn document_symbols(&self, _uri: &Uri) -> Vec<Symbol> {
        vec![]
    }
    fn definition(&self, _uri: &Uri, _offset: u32) -> Vec<Location> {
        vec![]
    }
    fn references(&self, _uri: &Uri, _offset: u32, _include_decl: bool) -> Vec<Location> {
        vec![]
    }
    fn hover(&self, _uri: &Uri, _offset: u32) -> Option<HoverInfo> {
        None
    }
    fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn busy(&self) -> bool {
        true
    }
}

#[test]
fn diagnostics_are_published_again_when_a_newer_analysis_lands_and_they_changed() {
    use std::sync::atomic::Ordering;
    let diags = Arc::new(Mutex::new(Vec::new()));
    let generation = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut c = Client::start_boxed(Box::new(Late {
        diags: diags.clone(),
        generation: generation.clone(),
    }));
    c.initialize(init_params(None));
    c.open(A, "x\n", 1);
    assert_eq!(c.diagnostics(A)["diagnostics"], json!([]));

    // A newer analysis with the same diagnostics publishes nothing.
    generation.fetch_add(1, Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(400));
    assert!(c
        .notifications
        .iter()
        .all(|n| n.method != "textDocument/publishDiagnostics"));

    // One with different diagnostics publishes them without any request.
    *diags.lock().unwrap() = vec![Diag::new(
        ByteRange::new(0, 1),
        Severity::Error,
        "late finding",
    )];
    generation.fetch_add(1, Ordering::SeqCst);
    let p = c.diagnostics(A);
    assert_eq!(p["diagnostics"][0]["message"], "late finding");
    assert_eq!(p["version"], 1);
    c.shutdown().unwrap();
}
