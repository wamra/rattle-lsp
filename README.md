# rattle-lsp

A language server for Rattle (`.rt`) files, written in Rust, with a command-line
`rename` and `check`, packaged as a Claude Code plugin. Version 0.1.1 (the
workspace version in `Cargo.toml`). Licensed under Apache-2.0 (`LICENSE`,
`NOTICE`).

## Install

As a Claude Code plugin:

    claude plugin marketplace add wamra/wammy-plugins
    claude plugin install rattle-lsp@wammy-plugins

The plugin starts `bin/rattle-lsp serve` for `.rt` files and ships the six
binaries (macOS, Linux, Windows; amd64 and arm64). `bin/rattle-lsp` is a `sh`
script that runs the binary for the OS and CPU. On Windows
`bin/rattle-lsp.exe` sits next to it, so the start does not depend on a `sh`
being installed: Windows adds `.exe` to the name `bin/rattle-lsp`, and that
program starts `rattle-lsp-windows-arm64.exe` on an ARM64 machine and
`rattle-lsp-windows-amd64.exe` otherwise (see [Windows](#windows)). To build
from source see [Build](#build).

## What it does

Served over LSP for `.rt` files:

- **Diagnostics**: syntax errors only. The parser is lossless and keeps going
  after an error, so one broken item does not hide the rest of a file.
- **Go to definition**, across files and across crates (crates come from
  `BUILD.bazel` rules: `rattle_library`, `rattle_binary`, `program_test`,
  `printing_test`; dependencies from their `deps`).
- **Find references**, marked exact or candidate. An exact reference resolved to
  one definition. A candidate was matched by name only (see Limits).
- **Hover**: the signature, the doc comment, the contract clauses (`requires`,
  `ensures` and the others) and, for functions, a list of `.antt` files of the
  crate (`specs/`, `proofs/`, `lemmas/`) that mention the name. That list is a
  textual whole-word match, not a resolved reference.
- **Document symbols** and **workspace symbols**.
- **Call hierarchy** (prepare, incoming, outgoing).
- **Rename** with refusals: a rename is planned only when every use is known;
  otherwise the server answers with a sentence that starts with `Rename
  refused:` and the reason, and changes nothing. The planned edits are applied to
  the texts and indexed again, and every reference must resolve as before, or the
  rename is refused.

Claude Code's built-in language-server tool offers go to definition, find
references, hover, document and workspace symbols, implementations and call
hierarchy. It has no rename request, so the rename is also on the command line.

## Command line

    rattle-lsp rename [--root DIR]... [--apply] [--json] FILE:LINE:COL NEW_NAME
    rattle-lsp check  [--root DIR]... [--json] FILE...
    rattle-lsp serve | version | --help

`LINE` and `COL` are 1-based; `COL` counts UTF-16 code units (the LSP column
plus one). Paths are printed relative to the current directory when the file is
under it, otherwise absolute.

**rename** indexes the workspace, plans the rename with the planner the server
uses, and prints one `path:line:col-len old -> new` line per edit (`len` is the
length of the old name in UTF-16 units) and a summary. The default is a dry run.
`--apply` writes the files: it refuses when a file differs from the text that
was indexed, never writes outside the roots, writes each real file once (links
are resolved), and replaces each file with a rename of a synced temporary file in
the same directory. The roots are the `--root` directories, else the nearest
ancestor of `FILE` that holds `MODULE.bazel`, `WORKSPACE` or `WORKSPACE.bazel`,
else one with `.git`, else the topmost ancestor with a `BUILD.bazel`, else the
directory of the file. A refusal is printed on standard output as the
`Rename refused:` sentence. Exit codes: 0 planned or applied, 2 refused, 1 usage
or I/O error. `--json` prints one object: `status` (`planned`, `applied`,
`refused` or `error`), `applied`, `old`, `new`, `edit_count`, `file_count` and
`edits` (`path`, `line`, `col`, `len`, `old`, `new`); for a refusal, `refusal`
with `kind`, `message`, `sites` and `total`.

**check** prints `path:line:col: error: message` for each syntax error. Exit
codes: 0 none, 1 found, 2 usage or I/O error. `--root` is accepted and not used.

## Limits

- No type inference. A method call, a field access or a trait member is matched
  by name and reported as a candidate; a rename that would touch a candidate is
  refused.
- Names inside macro calls, attributes and contract bodies are not resolved. A
  rename refuses when the name appears there as text.
- No diagnostics for unresolved names; diagnostics are syntax errors.
- No completion, no formatting, no code actions, and no connection to the
  Rattle compiler or the provers.
- `.rs` files (the Rust dialect) and `.antt` files are indexed so that a rename
  can see their names, but no request is served for them.
- Rename refuses when a file to edit is also indexed under another path (a
  symbolic link), when files that could use the name are not analysed or have
  syntax errors, for file-backed modules, trait members, and in the other cases
  listed by `RefusalKind` in `crates/rattle-ide/src/rename.rs`.

## Measured on the upstream tree

Run with `RATTLE_CORPUS` set to a clone of https://github.com/anthropics/rattle
at commit 3237c1496bb7566637d2bacf51c67d8c984d4e56 (`scripts/fetch-corpus.sh`),
in the Docker image on an arm64 host, debug build. The upstream files are not in
this repository.

Parser (`crates/rattle-syntax/tests/corpus.rs`): 8002 files read; 0 panics; 0
lossless failures (the token texts concatenate to the input). Outside the
`errors` directories 7670 of 7670 files parse with zero errors. In the `errors`
directories 325 of 332 files parse with zero errors. Of 22 syntax-error goldens
in 10 files, 8 files are flagged and 20 diagnostics land on the compiler's line;
two files are reported as MISS (no diagnostic where the compiler reports one). Of 177 upstream parser test cases, 170 are judged
(accept cases accepted 132/132, reject cases rejected 38/38).

Index (`crates/rattle-ide/tests/corpus.rs`): 8194 files indexed (7993 `.rt`, 201
`.rs`); 9 `.rs` files not analysed (syntax errors); 2154 crates from BUILD files;
18.88 s to scan, index and resolve; peak RSS 893 MiB. Of 2,153,815 references:

| Resolution | References |
|---|---:|
| Exact, local binding | 713,340 |
| Exact, item | 940,422 |
| Candidate | 361,422 |
| Unresolved | 138,631 |

Unresolved: 103,328 built-in names, 17,440 inside a macro scope, 15,941 outside
the crate, 1,634 not found, 279 external crate, 8 syntax error, 1 not analysed.

Rename, on a seeded sample of definitions (100 locals, 200 items):

| Kind | Sampled | Allowed | Refused |
|---|---:|---:|---|
| Local variables and parameters | 100 | 65 | not a name 11, textual mention 24 |
| Items | 200 | 12 | candidate uses 64, textual mention 45, unresolved same name 24, files not analysed 15, scope made incomplete by a macro 11, file-backed module 10, trait member 9, symbolic-link alias 4, unsupported target 3, syntax errors 3 |
| Total | 300 | 77 (25.7 %) | 223 |

The 12 allowed items were planned again with verification (1.32 s each), and the
test checked its properties (a) to (c) on 10 locals and 10 items.

## Platforms and how each was tested

| Platform | Tested |
|---|---|
| Linux arm64 | `cargo test --workspace` in Docker (all tests, the corpus tests and the CLI tests); `--version` in `debian:trixie-slim` |
| Linux amd64 | `--version` of the static binary in `debian:trixie-slim` under emulation |
| macOS arm64 | `--version` and the stdio smoke test (`scripts/e2e-smoke.py`) on a fixture workspace and on the upstream tree |
| macOS amd64 | `--version` under Rosetta |
| Windows arm64 (Windows 11 on ARM, local VM) | `--version` and an initialize / shutdown handshake; the end-to-end suite `scripts/ci/win-e2e.ps1` on the arm64 binary (40 checks: a server session over stdio on a copy of `examples/sample` in a directory whose name has a space and a non-ASCII letter, with editor-style and plain `file:` URIs, a CRLF file and a non-ASCII comment; `check`, `rename` dry run and `--apply`, a refusal, paths with backslashes, forward slashes and a lower-case drive letter) |
| Windows amd64 (same VM, under emulation) | the same handshake and the same 40 checks on the amd64 binary |
| Claude Code on Windows (2.1.353, same VM, Git for Windows installed) | `scripts/ci/win-claude.ps1`, run by hand, not part of `ci-local.sh`: a headless session with the plugin directory and a local model called the LSP tool once (hover on `clamp` in `examples/sample`). The debug log shows the server loaded from the plugin, started and initialized, and the hover came back with the contract. With `bin/rattle-lsp.exe`: initialize 54 ms, tool call 82 ms. With `bin/rattle-lsp.exe` removed the server also started and answered the same hover: tool call 903 ms. One run each |
| Windows plugin entry point | `bin/rattle-lsp` started by Node `child_process.spawn` without a shell (`scripts/ci/win-plugin.ps1`): `--version`, the exit code of the binary, a handshake, which binary ran (arm64 on the ARM64 VM), shutdown and exit, no server process left after the launcher is killed; the 40 checks again through `bin/rattle-lsp.exe`; `bin/rattle-lsp` under Git Bash |

Not tested: Windows on a physical x64 machine (the amd64 binary was run only
under emulation on the ARM64 VM), and Claude Code on a Windows machine
without Git for Windows.

### Windows

Claude Code runs the `command` of `.lsp.json`, `${CLAUDE_PLUGIN_ROOT}/bin/rattle-lsp`,
as a process. The Claude Code documentation says nothing about how Windows
resolves that name. Claude Code 2.1.353 on the test VM started the server both
with and without `bin/rattle-lsp.exe` (see the table above), so the launcher
is not required there; it makes the start faster and independent of a `sh`.
On the same VM, Node `child_process.spawn` (no shell) of
the path without an extension: fails with `ENOENT` when only the `sh` script is
there, fails the same way when a `.cmd` file is added, and runs
`rattle-lsp.exe` when one is there. The Windows API `CreateProcess` (and .NET
`Process.Start`) given that path fails with error 193 whenever the `sh` script
exists, even with `rattle-lsp.exe` beside it, so a client that starts the
plugin that way cannot run it on Windows.

`bin/rattle-lsp.exe` is the small program in `crates/rattle-lsp-select` (std
only, built for amd64, about 370 KB). It reads the machine type from
`PROCESSOR_ARCHITEW6432`, `PROCESSOR_ARCHITECTURE` and `PROCESSOR_IDENTIFIER`
(the last one names the real CPU, `ARMv8 ...` on ARM64, also for an emulated
process), starts the matching binary from its own directory with the same
arguments and standard streams, and exits with its exit code. When the arm64
binary is missing it starts the amd64 one. If the client kills the launcher
the server sees its standard input close and exits.

## Sample workspace

`examples/sample` is a small two-crate workspace (`geometry` and `app`) with a
file-backed module, a cross-crate `use`, functions with `requires` and
`ensures`, a struct with a method, and an enum with a `match`. It parses with
zero errors (`crates/rattle-ide/tests/sample.rs`):

    rattle-lsp check examples/sample/app/src/main.rt
    rattle-lsp rename examples/sample/geometry/src/lib.rt:4:8 limit

## Build

No host Rust toolchain is needed; everything runs in Docker.

    scripts/cargo.sh build --release        # native Linux build in the rust image
    scripts/build-release.sh                # dist/rattle-lsp-<os>-<arch>[.exe], six targets
    scripts/build-plugin.sh                 # dist/plugin/, the Claude Code plugin tree

The cross build uses cargo-zigbuild and zig (versions pinned in
`scripts/cross/Dockerfile`).

## Test

    scripts/cargo.sh test --workspace
    scripts/fetch-corpus.sh
    RATTLE_CORPUS=<path to the clone> scripts/cargo.sh test --workspace

`scripts/ci-local.sh` runs every check on this machine and prints one PASS, FAIL
or SKIPPED line per job, then a summary:

    scripts/ci-local.sh [--skip-cross] [--skip-windows] [--keep-going]

Jobs: `fmt`, `clippy` (`-D warnings`), `test`, `cross` (six-target build and the
Windows launcher, plugin staging, `claude plugin validate`), `macos`, `linux`
and `windows` (through `winci run`: handshake, plugin start, end-to-end suite;
SKIPPED when the VM is not running). It stops at the first failure
unless `--keep-going` is given.

`scripts/release-local.sh vX.Y.Z` prepares a release (checks, builds, checksums,
plugin validation) and prints the commands that publish it; it publishes nothing.

`scripts/e2e-smoke.py` drives a binary against a workspace and prints timings
and answers:

    uv run --no-project scripts/e2e-smoke.py dist/rattle-lsp-darwin-arm64 <workspace> \
        --file <file relative to the workspace> --find "<text at the position>" --query <symbol>

## Licence

Apache-2.0. See `LICENSE` and `NOTICE`, which lists the routines adapted from
the upstream repository.
