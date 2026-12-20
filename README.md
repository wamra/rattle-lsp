# rattle-lsp

A language server for Rattle (`.rt`) files, written in Rust.

Status: 0.1.0, in development.

What exists today: a parser that reads `.rt` files losslessly with error
recovery, and the language server shell (`rattle-lsp serve`, `rattle-lsp
--version`). Every other language feature (diagnostics, navigation, hover,
completion, formatting) is planned, not implemented.

## Install

Placeholder: no release is published yet. A Claude Code plugin tree is staged
into `dist/plugin/` by `scripts/build-plugin.sh`.

## Build

No host Rust toolchain is needed; everything runs in Docker.

    scripts/cargo.sh build --release        # native Linux build in the rust image
    scripts/build-release.sh                # dist/rattle-lsp-<os>-<arch>[.exe], six targets
    scripts/build-plugin.sh                 # dist/plugin/, the Claude Code plugin tree

The cross build uses cargo-zigbuild and zig (versions pinned in
`scripts/cross/Dockerfile`). Targets: macOS, Linux (static musl) and Windows,
each for amd64 and arm64.

## Test

    scripts/cargo.sh test --workspace

The corpus tests run against a clone of the upstream repository:

    scripts/fetch-corpus.sh
    RATTLE_CORPUS=<path to the clone> scripts/cargo.sh test --workspace

`scripts/fetch-corpus.sh` is maintained separately and may not be present yet.

## Development

`scripts/ci-local.sh` runs every check on this machine and prints one PASS,
FAIL or SKIPPED line per job, then a summary:

    scripts/ci-local.sh [--skip-cross] [--skip-windows] [--keep-going]

Jobs: `fmt` (`cargo fmt --all --check`), `clippy` (`--workspace --all-targets
-- -D warnings`), `test` (`cargo test --workspace` in Docker, with the corpus
when `RATTLE_CORPUS` is set or a pinned copy is cached in
`${TMPDIR:-/tmp}/rattle-corpus`), `cross` (six-target build, plugin staging,
`claude plugin validate` when `claude` is on PATH), `macos` (`--version` and the
smoke test of the darwin binaries; darwin-amd64 under Rosetta when available),
`linux` (`--version` in `debian:trixie-slim`) and `windows` (`--version` and a
stdio handshake on the local VM through `winci run`; SKIPPED when the VM is not
running). It stops at the first failure unless `--keep-going` is given.
`--skip-cross` reuses the binaries already in `dist/`. rustfmt and clippy run in
the image built from `scripts/ci/Dockerfile`. Logs of each job are kept in a
temp directory whose path is printed at the end.

`crates/rattle-lsp/tests/e2e_stdio.rs` starts the compiled binary with `serve`
and talks to it over framed JSON-RPC on stdin and stdout; it runs with
`scripts/cargo.sh test --workspace`.

`scripts/e2e-smoke.py` drives a given binary against a given workspace and
prints timings (initialize, index ready, median latency of hover, definition,
references and documentSymbol, time from an edit to the next diagnostics, peak
RSS) and the answers it got:

    uv run --no-project scripts/e2e-smoke.py dist/rattle-lsp-darwin-arm64 <workspace> \
        --file <file relative to the workspace> --find "<text at the position>" --query <symbol>

It exits non-zero on a protocol error, a timeout or a non-zero server exit code.

## Licence

MIT. See `LICENSE` and `NOTICE`.
