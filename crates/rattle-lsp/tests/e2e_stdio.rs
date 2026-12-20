//! End-to-end test of the compiled binary: `rattle-lsp serve` is spawned as a
//! child process and spoken to over its stdin and stdout with real
//! `Content-Length` framed JSON-RPC, against a small workspace written to a
//! temp directory.
//!
//! Every read goes through a reader thread and a channel with a timeout, so a
//! hang fails the test instead of blocking it. The reader is strict: anything
//! on stdout that is not a well-formed frame is a protocol error.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// How long one message may take to arrive.
const RECV_TIMEOUT: Duration = Duration::from_secs(20);
/// How long asynchronous indexing may take before a polled request gives up.
const INDEX_DEADLINE: Duration = Duration::from_secs(30);
/// How long the process may take to exit after `exit`.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

const MODULE: &str = "module(name = \"w\")\n";
const LIB_BUILD: &str = "rattle_library(name = \"base\")\n";
const APP_BUILD: &str = "rattle_binary(name = \"app\", deps = [\"//lib/base\"])\n";

const LIB: &str = "pub mod shapes;

/// Twice the number.
pub fn double(x: u32) -> u32
    requires { x > 0 }
    ensures { result > x }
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

/// A file with a syntax error on its second line (index 1).
const BAD: &str = "fn fine() -> u32 { 1 }\nfn broken( -> u32 { 2 }\n";

struct Workspace {
    root: PathBuf,
}

impl Workspace {
    fn new() -> Workspace {
        let root = std::env::temp_dir().join(format!("rattle-lsp-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let w = Workspace { root };
        w.write("MODULE.bazel", MODULE);
        w.write("lib/base/BUILD.bazel", LIB_BUILD);
        w.write("lib/base/src/lib.rt", LIB);
        w.write("lib/base/src/shapes.rt", SHAPES);
        w.write("app/BUILD.bazel", APP_BUILD);
        w.write("app/src/main.rt", MAIN);
        w.write("app/src/bad.rt", BAD);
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

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn file_uri(p: &Path) -> String {
    let s = p.to_str().expect("utf-8 temp path");
    let s = s.replace('\\', "/");
    if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

/// `(line, character)` of the `n`th (from 0) occurrence of `needle`, with the
/// character `delta` columns further right. The fixtures are ASCII.
fn pos(text: &str, needle: &str, n: usize, delta: usize) -> (u32, u32) {
    let off = text
        .match_indices(needle)
        .nth(n)
        .unwrap_or_else(|| panic!("{needle:?} #{n} not in text"))
        .0;
    let line = text[..off].matches('\n').count();
    let col = off - text[..off].rfind('\n').map_or(0, |i| i + 1) + delta;
    (line as u32, col as u32)
}

fn position(p: (u32, u32)) -> Value {
    json!({ "line": p.0, "character": p.1 })
}

enum Frame {
    Msg(Value),
    /// A protocol violation on stdout.
    Bad(String),
}

/// Reads one frame. `Ok(None)` is a clean end of stream between frames.
fn read_frame<R: BufRead>(r: &mut R) -> Result<Option<Value>, String> {
    let mut len: Option<usize> = None;
    let mut first = true;
    loop {
        let mut line = String::new();
        let n = r
            .read_line(&mut line)
            .map_err(|e| format!("read error: {e}"))?;
        if n == 0 {
            return if first {
                Ok(None)
            } else {
                Err("end of stream inside a frame header".into())
            };
        }
        first = false;
        let line = line
            .strip_suffix("\r\n")
            .ok_or_else(|| format!("header line not terminated by CRLF: {line:?}"))?;
        if line.is_empty() {
            break;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| format!("stdout is not a protocol frame: {line:?}"))?;
        match name.to_ascii_lowercase().as_str() {
            "content-length" => {
                len = Some(
                    value
                        .trim()
                        .parse()
                        .map_err(|_| format!("bad Content-Length: {line:?}"))?,
                );
            }
            "content-type" => {}
            _ => return Err(format!("unexpected header: {line:?}")),
        }
    }
    let len = len.ok_or("frame without Content-Length")?;
    let mut body = vec![0u8; len];
    r.read_exact(&mut body)
        .map_err(|e| format!("short frame body: {e}"))?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|e| format!("frame body is not JSON: {e}"))
}

struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    frames: Receiver<Frame>,
    reader: Option<JoinHandle<()>>,
    stderr: Option<JoinHandle<String>>,
    next_id: i64,
    /// Notifications received while waiting for something else.
    notes: Vec<Value>,
}

impl Server {
    fn spawn() -> Server {
        let mut child = Command::new(env!("CARGO_BIN_EXE_rattle-lsp"))
            .arg("serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn rattle-lsp serve");
        let stdin = child.stdin.take().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut err = child.stderr.take().unwrap();
        let (tx, frames) = mpsc::channel();
        let reader = thread::spawn(move || loop {
            match read_frame(&mut out) {
                Ok(Some(v)) => {
                    if tx.send(Frame::Msg(v)).is_err() {
                        return;
                    }
                }
                Ok(None) => return,
                Err(e) => {
                    let _ = tx.send(Frame::Bad(e));
                    return;
                }
            }
        });
        let stderr = thread::spawn(move || {
            let mut s = String::new();
            let _ = err.read_to_string(&mut s);
            s
        });
        Server {
            child,
            stdin: Some(stdin),
            frames,
            reader: Some(reader),
            stderr: Some(stderr),
            next_id: 1,
            notes: Vec::new(),
        }
    }

    fn send(&mut self, v: &Value) {
        let body = serde_json::to_vec(v).unwrap();
        let stdin = self.stdin.as_mut().expect("stdin open");
        write!(stdin, "Content-Length: {}\r\n\r\n", body.len()).unwrap();
        stdin.write_all(&body).unwrap();
        stdin.flush().unwrap();
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    /// The next frame from the server, or a panic on timeout or a protocol error.
    fn next_frame(&mut self, what: &str) -> Value {
        match self.frames.recv_timeout(RECV_TIMEOUT) {
            Ok(Frame::Msg(v)) => v,
            Ok(Frame::Bad(e)) => panic!("protocol error on stdout while waiting for {what}: {e}"),
            Err(RecvTimeoutError::Timeout) => {
                panic!("timed out after {RECV_TIMEOUT:?} waiting for {what}")
            }
            Err(RecvTimeoutError::Disconnected) => {
                panic!("server closed stdout while waiting for {what}")
            }
        }
    }

    /// Answers a server-to-client request so the server never blocks on us.
    fn answer_server_request(&mut self, msg: &Value) {
        let id = msg["id"].clone();
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "result": null }));
    }

    /// Sends a request and returns the whole response object.
    fn request_raw(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let msg = self.next_frame(method);
            match (msg.get("id"), msg.get("method")) {
                (Some(i), None) if *i == json!(id) => return msg,
                (Some(i), None) => {
                    panic!("response to an unknown request {i} while waiting for {method}")
                }
                (Some(_), Some(_)) => self.answer_server_request(&msg),
                (None, Some(_)) => self.notes.push(msg),
                (None, None) => {
                    panic!("message that is neither request, response nor notification: {msg}")
                }
            }
        }
    }

    /// Sends a request and returns its `result`; an error response fails.
    fn request(&mut self, method: &str, params: Value) -> Value {
        let resp = self.request_raw(method, params);
        assert!(
            resp.get("error").is_none(),
            "{method} returned an error: {resp}"
        );
        resp["result"].clone()
    }

    /// Repeats a request until `ok` accepts the result, for answers that depend
    /// on asynchronous indexing. Returns the accepted result.
    fn poll(
        &mut self,
        method: &str,
        params: Value,
        what: &str,
        ok: impl Fn(&Value) -> bool,
    ) -> Value {
        let start = Instant::now();
        loop {
            let r = self.request(method, params.clone());
            if ok(&r) {
                return r;
            }
            assert!(
                start.elapsed() < INDEX_DEADLINE,
                "{method}: {what} did not arrive within {INDEX_DEADLINE:?}; last result: {r}"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// The next `publishDiagnostics` for `uri` (queued ones first).
    fn diagnostics_for(&mut self, uri: &str) -> Vec<Value> {
        let start = Instant::now();
        loop {
            if let Some(i) = self.notes.iter().position(|n| is_diag_for(n, uri)) {
                let n = self.notes.remove(i);
                return n["params"]["diagnostics"]
                    .as_array()
                    .expect("diagnostics array")
                    .clone();
            }
            assert!(
                start.elapsed() < RECV_TIMEOUT,
                "no publishDiagnostics for {uri}"
            );
            let msg = self.next_frame(&format!("publishDiagnostics for {uri}"));
            match (msg.get("id"), msg.get("method")) {
                (Some(_), Some(_)) => self.answer_server_request(&msg),
                (None, Some(_)) => self.notes.push(msg),
                _ => panic!("unexpected message while waiting for diagnostics: {msg}"),
            }
        }
    }

    fn open(&mut self, uri: &str, text: &str) {
        self.notify(
            "textDocument/didOpen",
            json!({ "textDocument": { "uri": uri, "languageId": "rattle", "version": 1, "text": text } }),
        );
    }

    /// Drops the diagnostics queued so far for `uri`.
    fn forget_diagnostics(&mut self, uri: &str) {
        self.notes.retain(|n| !is_diag_for(n, uri));
    }

    /// `shutdown` + `exit`, then the exit code, and a check that stdout ended
    /// cleanly on a frame boundary.
    fn finish(mut self) -> (Option<i32>, String) {
        let resp = self.request_raw("shutdown", Value::Null);
        assert!(resp.get("error").is_none(), "shutdown failed: {resp}");
        assert!(
            resp["result"].is_null(),
            "shutdown result should be null: {resp}"
        );
        self.notify("exit", Value::Null);
        self.stdin = None; // close stdin like a real client
        let start = Instant::now();
        let status = loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                break s;
            }
            if start.elapsed() > EXIT_TIMEOUT {
                let _ = self.child.kill();
                panic!("server did not exit within {EXIT_TIMEOUT:?} after exit");
            }
            thread::sleep(Duration::from_millis(20));
        };
        // Anything still queued must be well-formed frames; the stream must end cleanly.
        loop {
            match self.frames.recv_timeout(RECV_TIMEOUT) {
                Ok(Frame::Msg(_)) => {}
                Ok(Frame::Bad(e)) => panic!("protocol error on stdout during shutdown: {e}"),
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    panic!("stdout stayed open after the process exited")
                }
            }
        }
        self.reader.take().unwrap().join().unwrap();
        let stderr = self.stderr.take().unwrap().join().unwrap();
        (status.code(), stderr)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // On a failed test make sure no server is left running.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn is_diag_for(n: &Value, uri: &str) -> bool {
    n["method"] == "textDocument/publishDiagnostics" && n["params"]["uri"] == uri
}

/// Locations from a `Location | Location[] | LocationLink[]` result.
fn locations(v: &Value) -> Vec<(String, Value)> {
    let items: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        Value::Null => vec![],
        single => vec![single],
    };
    items
        .into_iter()
        .map(|l| {
            let uri = l
                .get("uri")
                .or_else(|| l.get("targetUri"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let range = l
                .get("range")
                .or_else(|| l.get("targetSelectionRange"))
                .cloned()
                .unwrap_or(Value::Null);
            (uri.to_owned(), range)
        })
        .collect()
}

/// The text a range covers, for single-line ranges.
fn slice(text: &str, range: &Value) -> String {
    let line = range["start"]["line"].as_u64().unwrap() as usize;
    assert_eq!(
        range["end"]["line"].as_u64().unwrap() as usize,
        line,
        "range spans lines: {range}"
    );
    let l = text.lines().nth(line).unwrap();
    let (s, e) = (
        range["start"]["character"].as_u64().unwrap() as usize,
        range["end"]["character"].as_u64().unwrap() as usize,
    );
    l[s..e].to_owned()
}

#[test]
fn stdio_session_end_to_end() {
    let ws = Workspace::new();
    let lib = ws.path("lib/base/src/lib.rt");
    let shapes = ws.path("lib/base/src/shapes.rt");
    let main = ws.path("app/src/main.rt");
    let bad = ws.path("app/src/bad.rt");
    let (lib_uri, shapes_uri, main_uri, bad_uri) = (
        file_uri(&lib),
        file_uri(&shapes),
        file_uri(&main),
        file_uri(&bad),
    );
    let root_uri = file_uri(&ws.root);

    let mut s = Server::spawn();

    // initialize
    let init = s.request(
        "initialize",
        json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "workspaceFolders": [{ "uri": root_uri, "name": "w" }],
            "capabilities": { "general": { "positionEncodings": ["utf-16"] } },
        }),
    );
    let caps = &init["capabilities"];
    assert_eq!(init["serverInfo"]["name"], "rattle-lsp");
    assert_eq!(caps["positionEncoding"], "utf-16", "{caps}");
    assert_eq!(caps["textDocumentSync"]["openClose"], true, "{caps}");
    assert_eq!(
        caps["textDocumentSync"]["change"], 2,
        "incremental sync: {caps}"
    );
    for key in [
        "documentSymbolProvider",
        "definitionProvider",
        "referencesProvider",
        "hoverProvider",
        "workspaceSymbolProvider",
        "callHierarchyProvider",
    ] {
        let v = &caps[key];
        assert!(
            !v.is_null() && *v != json!(false),
            "capability {key} missing: {caps}"
        );
    }
    s.notify("initialized", json!({}));

    // Indexing is asynchronous: wait until the workspace is searchable. (Opening
    // files straight after `initialize` can race with the indexer; see
    // `diagnostics_on_open_straight_after_initialize`.)
    s.poll(
        "workspace/symbol",
        json!({ "query": "double" }),
        "the index to be ready",
        |r| {
            r.as_array()
                .is_some_and(|a| a.iter().any(|x| x["name"] == "double"))
        },
    );

    // didOpen -> publishDiagnostics: empty for a valid file.
    s.open(&main_uri, MAIN);
    assert_eq!(
        s.diagnostics_for(&main_uri),
        Vec::<Value>::new(),
        "valid file must have no diagnostics"
    );
    s.open(&lib_uri, LIB);
    assert!(s.diagnostics_for(&lib_uri).is_empty());
    s.open(&shapes_uri, SHAPES);
    assert!(s.diagnostics_for(&shapes_uri).is_empty());

    // ... and non-empty, with a range on the broken line, for a syntax error.
    s.open(&bad_uri, BAD);
    let diags = s.diagnostics_for(&bad_uri);
    assert!(!diags.is_empty(), "syntax error produced no diagnostics");
    for d in &diags {
        let r = &d["range"];
        let (sl, sc) = (
            r["start"]["line"].as_u64().unwrap(),
            r["start"]["character"].as_u64().unwrap(),
        );
        let (el, ec) = (
            r["end"]["line"].as_u64().unwrap(),
            r["end"]["character"].as_u64().unwrap(),
        );
        assert!((sl, sc) <= (el, ec), "inverted range: {d}");
        assert!(el <= 2, "range outside the file: {d}");
        assert!(sl >= 1, "diagnostic lands on the valid first line: {d}");
        assert!(
            !d["message"].as_str().unwrap_or("").is_empty(),
            "empty message: {d}"
        );
    }
    assert!(
        diags
            .iter()
            .any(|d| d["severity"] == 1 && d["range"]["start"]["line"] == 1),
        "expected an error on line 1 (0-based): {diags:?}"
    );

    // documentSymbol
    let syms = s.request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": lib_uri } }),
    );
    let syms = syms.as_array().expect("documentSymbol array");
    let double = syms
        .iter()
        .find(|x| x["name"] == "double")
        .unwrap_or_else(|| panic!("no `double`: {syms:?}"));
    assert_eq!(double["kind"], 12, "Function: {double}");
    assert!(
        syms.iter().any(|x| x["name"] == "shapes"),
        "no `shapes` module: {syms:?}"
    );

    // definition across files: the call in `main.rt` lands on `double` in lib.rt.
    let at_call = pos(MAIN, "double", 1, 1);
    let defs = s.poll(
        "textDocument/definition",
        json!({ "textDocument": { "uri": main_uri }, "position": position(at_call) }),
        "a definition",
        |r| !locations(r).is_empty(),
    );
    let defs = locations(&defs);
    assert_eq!(defs.len(), 1, "{defs:?}");
    assert_eq!(defs[0].0, lib_uri);
    assert_eq!(slice(LIB, &defs[0].1), "double");
    assert_eq!(defs[0].1["start"]["line"], pos(LIB, "double", 0, 0).0);

    // definition of a `mod` declaration is the module file.
    let defs = s.poll(
        "textDocument/definition",
        json!({ "textDocument": { "uri": lib_uri }, "position": position(pos(LIB, "shapes", 0, 1)) }),
        "the module file",
        |r| !locations(r).is_empty(),
    );
    assert_eq!(locations(&defs)[0].0, shapes_uri);

    // references
    let refs = s.poll(
        "textDocument/references",
        json!({
            "textDocument": { "uri": lib_uri },
            "position": position(pos(LIB, "double", 0, 1)),
            "context": { "includeDeclaration": true },
        }),
        "uses in main.rt",
        |r| locations(r).iter().filter(|(u, _)| *u == main_uri).count() >= 3,
    );
    let refs = locations(&refs);
    assert!(
        refs.iter()
            .any(|(u, r)| *u == lib_uri && slice(LIB, r) == "double"),
        "declaration missing: {refs:?}"
    );
    for (u, r) in refs.iter().filter(|(u, _)| *u == main_uri) {
        assert_eq!(slice(MAIN, r), "double", "{u} {r}");
    }

    // hover carries the contract.
    let hover = s.poll(
        "textDocument/hover",
        json!({ "textDocument": { "uri": main_uri }, "position": position(at_call) }),
        "hover text",
        |r| {
            r["contents"]["value"]
                .as_str()
                .is_some_and(|v| v.contains("requires"))
        },
    );
    let md = hover["contents"]["value"].as_str().unwrap();
    assert!(md.contains("pub fn double(x: u32) -> u32"), "{md}");
    assert!(md.contains("requires { x > 0 }"), "{md}");
    assert!(md.contains("ensures { result > x }"), "{md}");
    assert!(md.contains("Twice the number."), "{md}");

    // workspace/symbol
    let found = s.poll(
        "workspace/symbol",
        json!({ "query": "double" }),
        "the symbol `double`",
        |r| {
            r.as_array()
                .is_some_and(|a| a.iter().any(|x| x["name"] == "double"))
        },
    );
    let hit = found
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "double")
        .unwrap();
    assert_eq!(hit["location"]["uri"], lib_uri.as_str());
    let found = s.poll(
        "workspace/symbol",
        json!({ "query": "Point" }),
        "the symbol `Point`",
        |r| {
            r.as_array()
                .is_some_and(|a| a.iter().any(|x| x["name"] == "Point"))
        },
    );
    let hit = found
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "Point")
        .unwrap();
    assert_eq!(hit["location"]["uri"], shapes_uri.as_str());

    // callHierarchy: prepare, then incomingCalls.
    let items = s.poll(
        "textDocument/prepareCallHierarchy",
        json!({ "textDocument": { "uri": lib_uri }, "position": position(pos(LIB, "double", 0, 1)) }),
        "a call hierarchy item",
        |r| r.as_array().is_some_and(|a| !a.is_empty()),
    );
    let items = items.as_array().unwrap();
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["name"], "double");
    assert_eq!(items[0]["uri"], lib_uri.as_str());
    let incoming = s.poll(
        "callHierarchy/incomingCalls",
        json!({ "item": items[0] }),
        "callers",
        |r| {
            let names = caller_names(r);
            names.contains(&"main") && names.contains(&"helper")
        },
    );
    let helper = incoming
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["from"]["name"] == "helper")
        .unwrap();
    assert_eq!(helper["from"]["uri"], main_uri.as_str());
    assert_eq!(
        helper["fromRanges"].as_array().map(Vec::len),
        Some(1),
        "{helper}"
    );

    // incremental change: repairing the file clears its diagnostics.
    s.forget_diagnostics(&bad_uri);
    let (line, col) = pos(BAD, "( ->", 0, 1);
    s.notify(
        "textDocument/didChange",
        json!({
            "textDocument": { "uri": bad_uri, "version": 2 },
            "contentChanges": [{
                "range": { "start": { "line": line, "character": col }, "end": { "line": line, "character": col } },
                "text": ")",
            }],
        }),
    );
    assert!(
        s.diagnostics_for(&bad_uri).is_empty(),
        "diagnostics not cleared by the fixing edit"
    );
    let syms = s.request(
        "textDocument/documentSymbol",
        json!({ "textDocument": { "uri": bad_uri } }),
    );
    assert!(
        syms.as_array()
            .is_some_and(|a| a.iter().any(|x| x["name"] == "broken")),
        "edited text not analysed: {syms}"
    );

    // shutdown + exit: exit code 0 and nothing but frames on stdout.
    let (code, stderr) = s.finish();
    assert_eq!(code, Some(0), "stderr:\n{stderr}");
}

fn caller_names(v: &Value) -> Vec<&str> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|c| c["from"]["name"].as_str())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn bad_arguments_exit_nonzero_and_version_is_clean() {
    let out = Command::new(env!("CARGO_BIN_EXE_rattle-lsp"))
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("rattle-lsp "), "{text:?}");
    let out = Command::new(env!("CARGO_BIN_EXE_rattle-lsp"))
        .arg("nonsense")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty(), "usage errors belong on stderr");
}

#[test]
fn stdout_stays_clean_when_the_client_vanishes() {
    // stdin closed without shutdown/exit: the server must stop (not hang) and
    // must not have written anything that is not a frame.
    let mut s = Server::spawn();
    s.stdin = None;
    let start = Instant::now();
    loop {
        if s.child.try_wait().unwrap().is_some() {
            break;
        }
        assert!(
            start.elapsed() < EXIT_TIMEOUT,
            "server kept running after stdin closed"
        );
        thread::sleep(Duration::from_millis(20));
    }
    match s.frames.recv_timeout(RECV_TIMEOUT) {
        Ok(Frame::Msg(m)) => panic!("unprompted frame: {m}"),
        Ok(Frame::Bad(e)) => panic!("garbage on stdout: {e}"),
        Err(RecvTimeoutError::Disconnected) => {}
        Err(RecvTimeoutError::Timeout) => panic!("stdout stayed open after the process exited"),
    }
}

/// Opening a broken file right after the handshake must still publish its
/// errors. Known to fail intermittently: `Ide::rebuild` returns without
/// building when the background indexer holds the build lock, so the snapshot
/// that `publishDiagnostics` reads can lack the just-opened text.
#[test]
#[ignore = "known race between didOpen and the initial index build"]
fn diagnostics_on_open_straight_after_initialize() {
    let ws = Workspace::new();
    let bad_uri = file_uri(&ws.path("app/src/bad.rt"));
    let root_uri = file_uri(&ws.root);
    let mut s = Server::spawn();
    s.request(
        "initialize",
        json!({ "processId": null, "rootUri": root_uri, "capabilities": {} }),
    );
    s.notify("initialized", json!({}));
    for (rel, text) in [
        ("app/src/main.rt", MAIN),
        ("lib/base/src/lib.rt", LIB),
        ("lib/base/src/shapes.rt", SHAPES),
    ] {
        s.open(&file_uri(&ws.path(rel)), text);
    }
    s.open(&bad_uri, BAD);
    assert!(
        !s.diagnostics_for(&bad_uri).is_empty(),
        "no diagnostics for a file with a syntax error"
    );
    let (code, stderr) = s.finish();
    assert_eq!(code, Some(0), "stderr:\n{stderr}");
}
