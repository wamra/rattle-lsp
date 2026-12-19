#!/bin/sh
# Runs cargo inside the rust Docker image (no host toolchain needed).
# RATTLE_CORPUS: optional path to a clone of the upstream rattle repo, mounted read-only at /corpus.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
corpus_args=""
if [ -n "${RATTLE_CORPUS:-}" ]; then
  corpus_args="-v ${RATTLE_CORPUS}:/corpus:ro -e RATTLE_CORPUS=/corpus"
fi
# shellcheck disable=SC2086
exec docker run --rm \
  -v "$root":/work -w /work \
  -v rattle-lsp-cargo:/usr/local/cargo/registry \
  -v rattle-lsp-target:/target -e CARGO_TARGET_DIR=/target \
  $corpus_args \
  "${RATTLE_RUST_IMAGE:-rust:1-trixie}" cargo "$@"
