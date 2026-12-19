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

## Licence

Apache-2.0. See `LICENSE` and `NOTICE`.
