#!/bin/sh
# Fetches the upstream rattle repository at the commit that the corpus test is pinned to,
# and prints the directory. Point RATTLE_CORPUS at it:
#
#   RATTLE_CORPUS=$(scripts/fetch-corpus.sh) scripts/cargo.sh test -p rattle-syntax -- --nocapture
#
# Usage: scripts/fetch-corpus.sh [directory]   (default: ${TMPDIR:-/tmp}/rattle-corpus)
# Run again, it does nothing when the directory already holds the pinned commit.
set -eu

url="https://github.com/anthropics/rattle.git"
commit="3237c1496bb7566637d2bacf51c67d8c984d4e56"
dir="${1:-${TMPDIR:-/tmp}/rattle-corpus}"

log() { printf '%s\n' "$*" >&2; }

# Already there at the pinned commit: no network.
if [ -d "$dir/.git" ] && [ "$(git -C "$dir" rev-parse HEAD 2>/dev/null || true)" = "$commit" ]; then
  printf '%s\n' "$dir"
  exit 0
fi

if [ -e "$dir" ] && [ ! -d "$dir/.git" ]; then
  if [ -n "$(ls -A "$dir" 2>/dev/null || true)" ]; then
    log "fetch-corpus: $dir exists and is not a git clone; give another directory"
    exit 1
  fi
fi

if [ ! -d "$dir/.git" ]; then
  mkdir -p "$dir"
  git -C "$dir" init --quiet
  git -C "$dir" remote add origin "$url"
fi
# Only the pinned commit is needed, not the history.
git -C "$dir" fetch --quiet --depth 1 origin "$commit"
git -C "$dir" checkout --quiet --detach FETCH_HEAD

if [ "$(git -C "$dir" rev-parse HEAD)" != "$commit" ]; then
  log "fetch-corpus: $dir is not at $commit"
  exit 1
fi
printf '%s\n' "$dir"
