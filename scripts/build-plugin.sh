#!/bin/sh
# Stages the installable plugin tree into dist/plugin (or OUT), with the six
# binaries from dist/ (run scripts/build-release.sh first; it is run here if
# any binary is missing).
# Usage: scripts/build-plugin.sh [OUT]
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$root/dist/plugin}
case "$out" in
  "$root"/dist/*) ;;
  *) echo "build-plugin.sh: OUT must be inside $root/dist (it is deleted and rebuilt)" >&2; exit 2 ;;
esac

names="darwin-amd64 darwin-arm64 linux-amd64 linux-arm64 windows-amd64.exe windows-arm64.exe windows-launcher.exe"
missing=0
for n in $names; do [ -f "$root/dist/rattle-lsp-$n" ] || missing=1; done
[ "$missing" = 0 ] || "$root/scripts/build-release.sh"

rm -rf "$out"
mkdir -p "$out/.claude-plugin" "$out/bin"
for n in $names; do cp "$root/dist/rattle-lsp-$n" "$out/bin/"; done
cp "$root/scripts/plugin-launcher.sh" "$out/bin/rattle-lsp"
# Windows starts bin/rattle-lsp as a native process and appends .exe.
mv "$out/bin/rattle-lsp-windows-launcher.exe" "$out/bin/rattle-lsp.exe"
cp "$root/plugin/.claude-plugin/plugin.json" "$out/.claude-plugin/"
cp "$root/plugin/.lsp.json" "$out/"
cp "$root/NOTICE" "$root/THIRD_PARTY_NOTICES.md" "$root/README.md" "$out/"
if [ -f "$root/LICENSE" ]; then cp "$root/LICENSE" "$out/"; else echo "build-plugin.sh: warning: no LICENSE file" >&2; fi
chmod +x "$out"/bin/*
echo "staged $out"
