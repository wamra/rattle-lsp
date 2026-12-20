#!/bin/sh
# Local CI: runs every check on this machine (macOS host, Linux in Docker,
# Windows on the local VM) and prints one PASS / FAIL / SKIPPED line per job.
#
# Jobs, in order:
#   fmt      cargo fmt --all --check
#   clippy   cargo clippy --workspace --all-targets -- -D warnings
#   test     cargo test --workspace in Docker (Linux arm64); the corpus tests
#            run when RATTLE_CORPUS is set or a pinned copy is cached
#   cross    scripts/build-release.sh (six targets), scripts/build-plugin.sh,
#            and `claude plugin validate dist/plugin` when claude is on PATH
#   macos    dist/plugin/bin/rattle-lsp (the sh launcher) --version;
#            dist/rattle-lsp-darwin-arm64: --version and the e2e smoke
#            (fixture, and the corpus when available); darwin-amd64 --version
#            under Rosetta when it is available
#   linux    linux-amd64 (and linux-arm64) --version in debian:trixie-slim
#   windows  on the local VM, through `winci run`: --version and a stdio
#            handshake of both windows binaries; the staged plugin started as
#            Claude Code starts it (Node spawn of bin/rattle-lsp, which runs
#            bin/rattle-lsp.exe) and through Git Bash; and the end-to-end suite
#            (scripts/ci/win-e2e.ps1: server session and rename/check commands
#            on a copy of examples/sample) for the arm64 binary, the amd64
#            binary and the plugin's bin/rattle-lsp.exe
#
# Usage: scripts/ci-local.sh [--skip-cross] [--skip-windows] [--keep-going]
#   --skip-cross    do not rebuild dist/ (the cross job); later jobs use the
#                   binaries already in dist/ and are SKIPPED when one is missing
#   --skip-windows  do not run the windows job
#   --keep-going    run the remaining jobs after a failure (default: stop at the
#                   first failure; the summary still lists the jobs not run)
#
# Env: RATTLE_CORPUS         path of a clone of the upstream repository (pinned
#                            commit, see scripts/fetch-corpus.sh)
#      RATTLE_CORPUS_DIR     where a cached copy is looked for
#                            (default ${TMPDIR:-/tmp}/rattle-corpus)
#      RATTLE_CI_IMAGE       image with rustfmt and clippy
#                            (default rattle-lsp-ci:1, built from scripts/ci/Dockerfile)
# Logs of every job are kept in a fresh directory printed at the end.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

skip_cross=0
skip_windows=0
keep_going=0
for a in "$@"; do
  case "$a" in
    --skip-cross) skip_cross=1 ;;
    --skip-windows) skip_windows=1 ;;
    --keep-going) keep_going=1 ;;
    -h|--help) sed -n '2,/^set -eu/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
    *) echo "ci-local.sh: unknown option $a (see --help)" >&2; exit 2 ;;
  esac
done

ci_image=${RATTLE_CI_IMAGE:-rattle-lsp-ci:1}
version=$(sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -n 1)
logdir=$(mktemp -d "${TMPDIR:-/tmp}/rattle-ci.XXXXXX")
stage="$root/.ci-stage"
trap 'rm -rf "$stage"' EXIT

summary=""
failed=0
stopped=0
all_jobs="fmt clippy test cross macos linux windows"

# ---- helpers -------------------------------------------------------------

skip() { echo "$1" > "$logdir/$job.skip"; exit 77; }

ci_image_ready() {
  docker image inspect "$ci_image" >/dev/null 2>&1 || docker build -t "$ci_image" "$root/scripts/ci"
}

# Prints the corpus directory (the clone root), or nothing.
corpus_dir() {
  if [ -n "${RATTLE_CORPUS:-}" ]; then printf '%s\n' "$RATTLE_CORPUS"; return 0; fi
  d=${RATTLE_CORPUS_DIR:-${TMPDIR:-/tmp}/rattle-corpus}
  pinned=$(sed -n 's/^commit="\(.*\)"/\1/p' "$root/scripts/fetch-corpus.sh")
  if [ -d "$d/.git" ] && [ "$(git -C "$d" rev-parse HEAD 2>/dev/null || true)" = "$pinned" ]; then
    printf '%s\n' "$d"
  fi
}

need_bin() { [ -x "$root/dist/rattle-lsp-$1" ] || { echo "missing dist/rattle-lsp-$1 (run without --skip-cross)"; return 1; }; }

check_version() { # BINARY-COMMAND... : output must be "rattle-lsp <version>"
  out=$("$@") || return 1
  [ "$out" = "rattle-lsp $version" ] || { echo "version output '$out', expected 'rattle-lsp $version'"; return 1; }
  echo "$out"
}

# A small two-crate workspace for the smoke test.
make_fixture() {
  d=$1
  mkdir -p "$d/lib/base/src" "$d/app/src"
  printf 'module(name = "w")\n' > "$d/MODULE.bazel"
  printf 'rattle_library(name = "base")\n' > "$d/lib/base/BUILD.bazel"
  printf 'rattle_binary(name = "app", deps = ["//lib/base"])\n' > "$d/app/BUILD.bazel"
  cat > "$d/lib/base/src/lib.rt" <<'EOT'
pub mod shapes;

/// Twice the number.
pub fn double(x: u32) -> u32
    requires { x > 0 }
{
    x + x
}
EOT
  cat > "$d/lib/base/src/shapes.rt" <<'EOT'
pub struct Point {
    pub x: u32,
}

impl Point {
    pub fn new(x: u32) -> Point {
        Point { x }
    }
}
EOT
  cat > "$d/app/src/main.rt" <<'EOT'
use base::double;
use base::shapes::Point;

fn main() -> u32 {
    let p = Point::new(3);
    helper(double(p.x))
}

fn helper(v: u32) -> u32 {
    double(v)
}
EOT
}

# ---- jobs ----------------------------------------------------------------

job_fmt() {
  ci_image_ready || return 1
  if RATTLE_RUST_IMAGE=$ci_image "$root/scripts/cargo.sh" fmt --all --check; then return 0; fi
  echo "fmt: the tree is not rustfmt-clean (diff above)."
  echo "fmt: fix with: RATTLE_RUST_IMAGE=$ci_image scripts/cargo.sh fmt --all"
  return 1
}

job_clippy() {
  ci_image_ready || return 1
  if RATTLE_RUST_IMAGE=$ci_image "$root/scripts/cargo.sh" clippy --workspace --all-targets -- -D warnings; then return 0; fi
  echo "clippy: findings above (-D warnings)."
  return 1
}

job_test() {
  c=$(corpus_dir)
  if [ -n "$c" ]; then
    echo "corpus: $c"
    RATTLE_CORPUS=$c "$root/scripts/cargo.sh" test --workspace || return 1
  else
    echo "corpus: none (set RATTLE_CORPUS or run scripts/fetch-corpus.sh); corpus tests skip themselves"
    "$root/scripts/cargo.sh" test --workspace || return 1
  fi
}

job_cross() {
  [ "$skip_cross" = 0 ] || skip "--skip-cross"
  "$root/scripts/build-release.sh" || return 1
  "$root/scripts/build-plugin.sh" || return 1
  if command -v claude >/dev/null 2>&1; then
    claude plugin validate "$root/dist/plugin" || return 1
  else
    echo "claude not on PATH: plugin validate not run"
  fi
}

job_macos() {
  need_bin darwin-arm64 || return 1
  check_version "$root/dist/rattle-lsp-darwin-arm64" --version || return 1
  if [ -x "$root/dist/plugin/bin/rattle-lsp" ]; then
    check_version "$root/dist/plugin/bin/rattle-lsp" --version || return 1
  else
    echo "dist/plugin/bin/rattle-lsp missing: launcher not run"
  fi
  fx="$logdir/fixture"
  make_fixture "$fx"
  echo "--- smoke: fixture"
  uv run --no-project "$root/scripts/e2e-smoke.py" "$root/dist/rattle-lsp-darwin-arm64" "$fx" \
    --file app/src/main.rt --find "double(p.x)" --query double --runs 5 || return 1
  c=$(corpus_dir)
  if [ -n "$c" ] && [ -f "$c/rattle/examples/ray_tracer/plain/src/light.rt" ]; then
    echo "--- smoke: corpus $c/rattle"
    uv run --no-project "$root/scripts/e2e-smoke.py" "$root/dist/rattle-lsp-darwin-arm64" "$c/rattle" \
      --file examples/ray_tracer/plain/src/light.rt --find "sunlight(sun, hit) +" --query Vec3 || return 1
  else
    echo "--- smoke: corpus not available, fixture only"
  fi
  if need_bin darwin-amd64 >/dev/null 2>&1; then
    if arch -x86_64 /usr/bin/true >/dev/null 2>&1; then
      check_version arch -x86_64 "$root/dist/rattle-lsp-darwin-amd64" --version || return 1
    else
      echo "darwin-amd64: Rosetta not available, not run"
    fi
  else
    echo "darwin-amd64: binary missing, not run"
  fi
}

job_linux() {
  need_bin linux-amd64 || return 1
  want="rattle-lsp $version"
  out=$(docker run --rm --platform linux/amd64 -v "$root/dist":/d:ro debian:trixie-slim /d/rattle-lsp-linux-amd64 --version) || return 1
  echo "linux-amd64: $out"
  [ "$out" = "$want" ] || { echo "expected '$want'"; return 1; }
  if [ -x "$root/dist/plugin/bin/rattle-lsp" ]; then
    out=$(docker run --rm --platform linux/amd64 -v "$root/dist/plugin":/p:ro debian:trixie-slim /p/bin/rattle-lsp --version) || return 1
    echo "linux-amd64 plugin launcher: $out"
    [ "$out" = "$want" ] || { echo "expected '$want'"; return 1; }
  fi
  if need_bin linux-arm64 >/dev/null 2>&1; then
    out=$(docker run --rm --platform linux/arm64 -v "$root/dist":/d:ro debian:trixie-slim /d/rattle-lsp-linux-arm64 --version) || return 1
    echo "linux-arm64: $out"
    [ "$out" = "$want" ] || { echo "expected '$want'"; return 1; }
  fi
}

# The VM sees only the files git tracks or does not ignore, and dist/ is
# ignored, so the windows binaries are staged into .ci-stage/ for the run.
job_windows() {
  [ "$skip_windows" = 0 ] || skip "--skip-windows"
  command -v winci >/dev/null 2>&1 || [ -x "$HOME/.local/bin/winci" ] || skip "winci not found"
  winci_bin=$(command -v winci 2>/dev/null || echo "$HOME/.local/bin/winci")
  st=$("$winci_bin" status 2>&1) || skip "winci status failed: $(echo "$st" | head -n 1)"
  echo "$st" | grep -q '^running: true' || skip "the Windows VM is not running (winci up starts it)"
  need_bin windows-amd64.exe || return 1
  need_bin windows-arm64.exe || return 1
  need_bin windows-launcher.exe || return 1
  [ -d "$root/dist/plugin/bin" ] || { echo "missing dist/plugin (run without --skip-cross)"; return 1; }
  mkdir -p "$stage"
  cp "$root/dist/rattle-lsp-windows-amd64.exe" "$root/dist/rattle-lsp-windows-arm64.exe" "$stage/"
  cp -R "$root/dist/plugin" "$stage/plugin"
  "$winci_bin" run --repo "$root" -- \
    "& .\\scripts\\ci\\win-handshake.ps1 .\\.ci-stage\\rattle-lsp-windows-arm64.exe $version; if (\$LASTEXITCODE -ne 0) { exit 1 }; & .\\scripts\\ci\\win-handshake.ps1 .\\.ci-stage\\rattle-lsp-windows-amd64.exe $version; if (\$LASTEXITCODE -ne 0) { exit 1 }; & .\\scripts\\ci\\win-plugin.ps1 .\\.ci-stage\\plugin $version; if (\$LASTEXITCODE -ne 0) { exit 1 }; foreach (\$t in @(@('.\\.ci-stage\\rattle-lsp-windows-arm64.exe','arm64'), @('.\\.ci-stage\\rattle-lsp-windows-amd64.exe','amd64'), @('.\\.ci-stage\\plugin\\bin\\rattle-lsp.exe','plugin-launcher'))) { & .\\scripts\\ci\\win-e2e.ps1 \$t[0] \$t[1]; if (\$LASTEXITCODE -ne 0) { exit 1 } }" \
    || return 1
}

# ---- runner --------------------------------------------------------------

run_job() {
  job=$1
  if [ "$stopped" = 1 ]; then
    summary="$summary
NOT RUN  $job (stopped after a failure)"
    return 0
  fi
  printf 'running  %s ...\n' "$job"
  start=$(date +%s)
  rc=0
  ( "job_$job" ) > "$logdir/$job.log" 2>&1 || rc=$?
  secs=$(( $(date +%s) - start ))
  case "$rc" in
    0) line="PASS     $job (${secs}s)" ;;
    77) line="SKIPPED  $job: $(cat "$logdir/$job.skip")" ;;
    *)
      line="FAIL     $job (${secs}s) log: $logdir/$job.log"
      failed=1
      echo "---- last lines of $job"; tail -n 25 "$logdir/$job.log"; echo "----"
      [ "$keep_going" = 1 ] || stopped=1
      ;;
  esac
  echo "$line"
  summary="$summary
$line"
}

for j in $all_jobs; do run_job "$j"; done

echo
echo "==== ci-local summary (version $version) ===="
echo "$summary" | sed '1{/^$/d;}'
echo "logs: $logdir"
if [ "$failed" = 0 ]; then echo "RESULT: PASS"; else echo "RESULT: FAIL"; exit 1; fi
