#!/usr/bin/env python3
"""Smoke test and timing for a rattle-lsp binary against a real workspace.

Drives `BINARY serve` over stdio (Content-Length framed JSON-RPC, standard
library only) and prints:

  - time to the initialize response
  - time until workspace/symbol first returns a non-empty result for QUERY
    (the index is ready), measured from the start of initialize
  - time until the index has settled: the server's RSS stays within 1% for one
    second (the server gives no completion signal, so this is a measurement
    proxy; it is skipped on Windows)
  - median latency of hover, definition, references and documentSymbol at one
    position of one open file (20 runs by default)
  - time from an incremental didChange to the next publishDiagnostics
  - peak RSS of the server process and its exit code

It also prints what the answers were (where definition landed, the hover text,
the number of references), so they can be checked by eye.

Exit status is non-zero on a protocol error, a timeout, an error response or a
non-zero server exit code.

Usage:
  e2e-smoke.py BINARY WORKSPACE --file FILE (--find TEXT | --line N --col N)
               [--query Q] [--runs 20] [--timeout 120]

FILE is relative to WORKSPACE (or absolute). Lines and columns are 1-based.
--find TEXT places the position one character into the first occurrence of TEXT.
Run it with the interpreter chosen by your environment, e.g.
  uv run --no-project scripts/e2e-smoke.py dist/rattle-lsp-darwin-arm64 ...
"""

import argparse
import json
import os
import queue
import statistics
import subprocess
import sys
import threading
import time
from pathlib import Path

try:
    import resource
except ImportError:  # Windows
    resource = None


class SmokeError(Exception):
    pass


def read_frame(stream):
    """One frame from a binary stream; None at a clean end of stream."""
    length = None
    first = True
    while True:
        line = stream.readline()
        if not line:
            if first:
                return None
            raise SmokeError("end of stream inside a frame header")
        first = False
        if not line.endswith(b"\r\n"):
            raise SmokeError(f"stdout is not a protocol frame: {line!r}")
        line = line[:-2]
        if not line:
            break
        name, sep, value = line.decode("utf-8", "replace").partition(":")
        if not sep:
            raise SmokeError(f"stdout is not a protocol frame: {line!r}")
        name = name.lower()
        if name == "content-length":
            length = int(value.strip())
        elif name != "content-type":
            raise SmokeError(f"unexpected header: {line!r}")
    if length is None:
        raise SmokeError("frame without Content-Length")
    body = stream.read(length)
    if len(body) != length:
        raise SmokeError("short frame body")
    return json.loads(body)


class Client:
    def __init__(self, binary, timeout):
        self.timeout = timeout
        self.proc = subprocess.Popen(
            [binary, "serve"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self.frames = queue.Queue()
        self.next_id = 1
        self.notes = []
        self.stderr_text = b""
        self.peak_rss_kb = 0
        self._stop = threading.Event()
        threading.Thread(target=self._read, daemon=True).start()
        threading.Thread(target=self._drain_stderr, daemon=True).start()
        threading.Thread(target=self._sample_rss, daemon=True).start()

    def _read(self):
        try:
            while True:
                frame = read_frame(self.proc.stdout)
                self.frames.put(("eof", None) if frame is None else ("msg", frame))
                if frame is None:
                    return
        except Exception as e:  # protocol violation or read failure
            self.frames.put(("bad", str(e)))

    def _drain_stderr(self):
        self.stderr_text = self.proc.stderr.read()

    def rss_kb(self):
        """Current RSS of the server in KiB (ps), 0 when unknown."""
        if sys.platform == "win32":
            return 0
        try:
            out = subprocess.run(
                ["ps", "-o", "rss=", "-p", str(self.proc.pid)],
                capture_output=True, text=True, timeout=5,
            ).stdout.strip()
            return int(out) if out else 0
        except Exception:
            return 0

    def _sample_rss(self):
        while not self._stop.is_set() and self.proc.poll() is None:
            self.peak_rss_kb = max(self.peak_rss_kb, self.rss_kb())
            self._stop.wait(0.1)

    def send(self, obj):
        body = json.dumps(obj).encode()
        self.proc.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        self.proc.stdin.flush()

    def notify(self, method, params):
        self.send({"jsonrpc": "2.0", "method": method, "params": params})

    def next_message(self, what, deadline=None):
        wait = self.timeout if deadline is None else max(0.0, deadline - time.monotonic())
        try:
            kind, value = self.frames.get(timeout=wait)
        except queue.Empty:
            raise SmokeError(f"timed out waiting for {what}")
        if kind == "bad":
            raise SmokeError(f"protocol error on stdout while waiting for {what}: {value}")
        if kind == "eof":
            raise SmokeError(f"server closed stdout while waiting for {what}")
        return value

    def request(self, method, params):
        rid = self.next_id
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
        while True:
            msg = self.next_message(method)
            if "method" in msg and "id" in msg:  # server-to-client request
                self.send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
            elif "method" in msg:
                self.notes.append((time.perf_counter(), msg))
            elif msg.get("id") == rid:
                if "error" in msg:
                    raise SmokeError(f"{method} returned an error: {msg['error']}")
                return msg.get("result")
            else:
                raise SmokeError(f"response to an unknown request: {msg}")

    def wait_diagnostics(self, uri, since):
        """Time (perf_counter) of the first publishDiagnostics for uri received after `since`."""
        while True:
            for t, n in list(self.notes):
                if n["method"] == "textDocument/publishDiagnostics" and n["params"]["uri"] == uri and t >= since:
                    self.notes.remove((t, n))
                    return t, n["params"]["diagnostics"]
            msg = self.next_message(f"publishDiagnostics for {uri}")
            if "method" in msg and "id" in msg:
                self.send({"jsonrpc": "2.0", "id": msg["id"], "result": None})
            elif "method" in msg:
                self.notes.append((time.perf_counter(), msg))
            else:
                raise SmokeError(f"unexpected response: {msg}")

    def finish(self):
        self.request("shutdown", None)
        self.notify("exit", None)
        self.proc.stdin.close()
        try:
            code = self.proc.wait(timeout=self.timeout)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            raise SmokeError("server did not exit after exit notification")
        self._stop.set()
        # Whatever is left on stdout must be frames, then a clean end of stream.
        while True:
            kind, value = self.frames.get(timeout=self.timeout)
            if kind == "bad":
                raise SmokeError(f"protocol error on stdout during shutdown: {value}")
            if kind == "eof":
                break
        return code

    def kill(self):
        self._stop.set()
        if self.proc.poll() is None:
            self.proc.kill()
            self.proc.wait()


def file_uri(path):
    return Path(path).resolve().as_uri()


def to_pos(text, line1, col1):
    return {"line": line1 - 1, "character": col1 - 1}


def find_pos(text, needle):
    off = text.find(needle)
    if off < 0:
        raise SmokeError(f"{needle!r} not found in the file")
    line = text.count("\n", 0, off)
    col = off - (text.rfind("\n", 0, off) + 1)
    return {"line": line, "character": col + 1}


def locations(result):
    if result is None:
        return []
    items = result if isinstance(result, list) else [result]
    out = []
    for it in items:
        uri = it.get("uri") or it.get("targetUri")
        rng = it.get("range") or it.get("targetSelectionRange")
        out.append((uri, rng))
    return out


def describe_location(loc, root):
    uri, rng = loc
    path = Path(uri[len("file://"):]) if uri.startswith("file://") else Path(uri)
    try:
        rel = os.path.relpath(path, root)
    except ValueError:
        rel = str(path)
    try:
        line = path.read_text(encoding="utf-8").splitlines()[rng["start"]["line"]].strip()
    except Exception:
        line = "?"
    return f"{rel}:{rng['start']['line'] + 1}:{rng['start']['character'] + 1}  {line[:100]}"


def ms(seconds):
    return f"{seconds * 1000:.1f} ms"


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("binary")
    ap.add_argument("workspace")
    ap.add_argument("--file", required=True)
    ap.add_argument("--find")
    ap.add_argument("--line", type=int)
    ap.add_argument("--col", type=int)
    ap.add_argument("--query", default="a", help="workspace/symbol query that must return something (default: a)")
    ap.add_argument("--runs", type=int, default=20)
    ap.add_argument("--timeout", type=float, default=120.0)
    args = ap.parse_args()

    root = Path(args.workspace).resolve()
    if not root.is_dir():
        sys.exit(f"workspace {root} is not a directory")
    path = Path(args.file)
    if not path.is_absolute():
        path = root / path
    path = path.resolve()
    text = path.read_text(encoding="utf-8")
    if args.find:
        pos = find_pos(text, args.find)
    elif args.line and args.col:
        pos = to_pos(text, args.line, args.col)
    else:
        sys.exit("give --find TEXT or both --line and --col")
    root_uri, file_uri_ = file_uri(root), file_uri(path)
    doc_pos = {"textDocument": {"uri": file_uri_}, "position": pos}

    c = Client(args.binary, args.timeout)
    try:
        print(f"binary: {args.binary}")
        print(f"workspace: {root}")
        print(f"file: {path.relative_to(root) if root in path.parents else path}  position: {pos['line'] + 1}:{pos['character'] + 1}")

        t0 = time.perf_counter()
        init = c.request("initialize", {
            "processId": os.getpid(),
            "rootUri": root_uri,
            "workspaceFolders": [{"uri": root_uri, "name": root.name}],
            "capabilities": {"general": {"positionEncodings": ["utf-16"]}},
        })
        t_init = time.perf_counter() - t0
        c.notify("initialized", {})
        info = init.get("serverInfo", {})
        print(f"server: {info.get('name')} {info.get('version')}")
        print(f"initialize response: {ms(t_init)}")

        t_open = time.perf_counter()
        c.notify("textDocument/didOpen", {"textDocument": {
            "uri": file_uri_, "languageId": "rattle", "version": 1, "text": text}})
        t_diag, diags = c.wait_diagnostics(file_uri_, t_open)
        print(f"first publishDiagnostics after didOpen: {ms(t_diag - t_open)} ({len(diags)} diagnostics)")

        symbols = None
        while True:
            symbols = c.request("workspace/symbol", {"query": args.query})
            if symbols:
                break
            if time.perf_counter() - t0 > args.timeout:
                raise SmokeError(f"workspace/symbol {args.query!r} still empty after {args.timeout}s")
            time.sleep(0.02)
        t_ready = time.perf_counter() - t0
        print(f"index ready (workspace/symbol {args.query!r} non-empty): {ms(t_ready)} from initialize ({len(symbols)} hits)")

        # The server gives no completion signal: treat the index as settled when
        # its RSS stays within 1% for a full second.
        if sys.platform != "win32":
            samples = []
            while True:
                now = time.perf_counter()
                samples.append((now, c.rss_kb()))
                last = samples[-1][1]
                stable = [s for s in samples if last and abs(s[1] - last) <= last * 0.01]
                # earliest start of an unbroken run of stable samples ending now
                start = len(samples)
                while start > 0 and samples[start - 1] in stable:
                    start -= 1
                if start < len(samples) and now - samples[start][0] >= 1.0:
                    print(f"index settled (RSS steady within 1% for 1 s): {ms(samples[start][0] - t0)} from initialize, RSS {last / 1024:.1f} MiB")
                    break
                if now - t0 > args.timeout:
                    raise SmokeError("index did not settle before the timeout")
                time.sleep(0.1)

        results = {}
        for name, method, params in [
            ("hover", "textDocument/hover", doc_pos),
            ("definition", "textDocument/definition", doc_pos),
            ("references", "textDocument/references", {**doc_pos, "context": {"includeDeclaration": True}}),
            ("documentSymbol", "textDocument/documentSymbol", {"textDocument": {"uri": file_uri_}}),
        ]:
            times = []
            for _ in range(args.runs):
                t = time.perf_counter()
                results[name] = c.request(method, params)
                times.append(time.perf_counter() - t)
            print(f"{name}: median {ms(statistics.median(times))}  min {ms(min(times))}  max {ms(max(times))}  ({args.runs} runs)")

        # Incremental edit: insert a comment line at the top, then remove it again.
        edits = []
        for i in range(5):
            version = 2 + 2 * i
            for change, v in (
                ({"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 0}}, "text": "// edit\n"}, version),
                ({"range": {"start": {"line": 0, "character": 0}, "end": {"line": 1, "character": 0}}, "text": ""}, version + 1),
            ):
                t = time.perf_counter()
                c.notify("textDocument/didChange", {
                    "textDocument": {"uri": file_uri_, "version": v}, "contentChanges": [change]})
                t_d, _ = c.wait_diagnostics(file_uri_, t)
                edits.append(t_d - t)
        print(f"didChange -> publishDiagnostics: median {ms(statistics.median(edits))}  min {ms(min(edits))}  max {ms(max(edits))}  ({len(edits)} edits)")

        print("--- answers, for checking by eye ---")
        h = results["hover"]
        hover_text = (h or {}).get("contents", {}).get("value") if isinstance(h, dict) else None
        print("hover:" + (" (none)" if not hover_text else ""))
        for line in (hover_text or "").splitlines()[:14]:
            print("    " + line)
        defs = locations(results["definition"])
        print(f"definition: {len(defs)} location(s)")
        for d in defs[:5]:
            print("    " + describe_location(d, root))
        refs = locations(results["references"])
        print(f"references: {len(refs)} location(s) in {len({u for u, _ in refs})} file(s)")
        for r in refs[:5]:
            print("    " + describe_location(r, root))
        ds = results["documentSymbol"] or []
        print(f"documentSymbol: {len(ds)} top-level: " + ", ".join(s["name"] for s in ds[:8]))
        print(f"workspace/symbol {args.query!r}: first hits: " + ", ".join(s["name"] for s in symbols[:5]))

        code = c.finish()
        peak_sampled = c.peak_rss_kb / 1024
        print(f"exit code: {code}")
        print(f"peak RSS (sampled with ps): {peak_sampled:.1f} MiB")
        if resource is not None:
            raw = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
            mib = raw / (1024 * 1024) if sys.platform == "darwin" else raw / 1024
            print(f"peak RSS (getrusage ru_maxrss): {mib:.1f} MiB")
        err = c.stderr_text.decode("utf-8", "replace").strip()
        if err:
            print(f"server stderr ({len(err)} bytes): {err[:300]}")
        if code != 0:
            raise SmokeError(f"server exit code {code}")
        print("RESULT: ok")
    except SmokeError as e:
        print(f"RESULT: FAILED: {e}", file=sys.stderr)
        c.kill()
        sys.exit(1)
    except Exception as e:
        print(f"RESULT: FAILED: {type(e).__name__}: {e}", file=sys.stderr)
        c.kill()
        sys.exit(1)


if __name__ == "__main__":
    main()
