#!/bin/sh
# Prepares a release on this machine and PRINTS the commands that publish it.
# It never pushes, tags, commits or creates anything remote; the only things it
# writes are dist/ (binaries, plugin tree) and dist/SHA256SUMS.
#
# Usage: scripts/release-local.sh [--allow-dirty] vX.Y.Z
#
# Checks: the working tree is clean and on main, VERSION matches the workspace
# version in Cargo.toml and the version in plugin/.claude-plugin/plugin.json,
# and the tag does not exist yet. Then it builds the six binaries and the
# plugin tree, writes SHA-256 sums of the dist/ binaries, runs
# `claude plugin validate dist/plugin`, and prints the publish commands:
# push main, create and push the tag, and create or update the orphan `plugin`
# branch whose tree is exactly dist/plugin (built with a temporary index and
# `git commit-tree`, so the main working tree and index are not touched).
#
# --allow-dirty is for testing this script only: it skips the clean-tree and
# branch checks. Do not use it for a real release.
#
# Run scripts/ci-local.sh until every job passes before publishing.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

allow_dirty=0
version=""
for a in "$@"; do
  case "$a" in
    --allow-dirty) allow_dirty=1 ;;
    -h|--help) sed -n '2,/^set -eu/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
    -*) echo "release-local.sh: unknown option $a" >&2; exit 2 ;;
    *) [ -z "$version" ] || { echo "release-local.sh: one VERSION only" >&2; exit 2; }; version=$a ;;
  esac
done
[ -n "$version" ] || { echo "usage: scripts/release-local.sh [--allow-dirty] vX.Y.Z" >&2; exit 2; }

die() { echo "release-local.sh: $*" >&2; exit 1; }

case "$version" in
  v[0-9]*.[0-9]*.[0-9]*) ;;
  *) die "VERSION must look like vX.Y.Z, got $version" ;;
esac
plain=${version#v}
case "$plain" in
  *[!0-9.]*|*..*|.*|*.) die "VERSION must be vMAJOR.MINOR.PATCH with digits only, got $version" ;;
esac

# ---- checks ---------------------------------------------------------------

branch=$(git symbolic-ref --short -q HEAD || true)
if [ "$allow_dirty" = 0 ]; then
  [ "$branch" = main ] || die "not on main (on '${branch:-a detached HEAD}')"
  [ -z "$(git status --porcelain)" ] || die "the working tree is not clean"
else
  echo "warning: --allow-dirty: the clean-tree and branch checks are skipped" >&2
fi

cargo_version=$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -n 1)
plugin_version=$(sed -n 's/^ *"version": *"\(.*\)".*/\1/p' plugin/.claude-plugin/plugin.json | head -n 1)
[ "$cargo_version" = "$plain" ] || die "Cargo.toml workspace version is '$cargo_version', VERSION is $version"
[ "$plugin_version" = "$plain" ] || die "plugin.json version is '$plugin_version', VERSION is $version"

if git rev-parse -q --verify "refs/tags/$version" >/dev/null; then
  die "tag $version already exists; every release needs a new, higher number"
fi
last_tag=$(git describe --tags --abbrev=0 2>/dev/null || true)

# ---- build ----------------------------------------------------------------

scripts/build-release.sh
scripts/build-plugin.sh

sums="$root/dist/SHA256SUMS"
if command -v sha256sum >/dev/null 2>&1; then
  sha() { sha256sum "$@"; }
else
  sha() { shasum -a 256 "$@"; }
fi
( cd dist && sha rattle-lsp-* > SHA256SUMS )
echo "== SHA-256 sums ($sums)"
cat "$sums"

echo "== plugin validation"
if command -v claude >/dev/null 2>&1; then
  claude plugin validate dist/plugin || die "claude plugin validate failed"
else
  die "claude is not on the PATH, so the plugin cannot be validated"
fi

# ---- the commands to publish (printed, not run) -----------------------------

commit=$(git rev-parse --short HEAD)
cat <<EOT

== Ready: $version from main at $commit. Nothing has been pushed or tagged.

Before publishing, classify what changed since the last tag (semantic version:
patch = fixes only, minor = backward-compatible feature, major = breaking):

    git log --oneline ${last_tag:+$last_tag..}HEAD

Run scripts/ci-local.sh until every job passes. Then, from $root:

    # 1. main and the tag
    git push origin main
    git tag -a $version -m 'rattle-lsp $version'
    git push origin $version

    # 2. the orphan 'plugin' branch: its tree is exactly dist/plugin
    #    (temporary index; the working tree and index of main are untouched)
    export GIT_AUTHOR_NAME=wamra GIT_AUTHOR_EMAIL=wamra@users.noreply.github.com
    export GIT_COMMITTER_NAME=wamra GIT_COMMITTER_EMAIL=wamra@users.noreply.github.com
    gitdir=\$(git rev-parse --absolute-git-dir)
    idx=\$(mktemp -u)
    tree=\$(cd dist/plugin && GIT_DIR=\$gitdir GIT_WORK_TREE=\$PWD GIT_INDEX_FILE=\$idx sh -c 'git add -A -f . && git write-tree')
    rm -f "\$idx"
    git fetch origin plugin 2>/dev/null || true
    parent=\$(git rev-parse -q --verify refs/remotes/origin/plugin || true)
    new=\$(git commit-tree "\$tree" \${parent:+-p \$parent} -m 'rattle-lsp $version plugin')
    git push origin "\$new:refs/heads/plugin"

    # 3. check what was published
    git ls-remote origin refs/heads/main refs/tags/$version refs/heads/plugin

Checksums of the binaries: $sums
EOT
