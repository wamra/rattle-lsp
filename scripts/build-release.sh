#!/bin/sh
# Cross-builds rattle-lsp for darwin/linux/windows x amd64/arm64 inside Docker
# (cargo-zigbuild + zig, image defined in scripts/cross/Dockerfile).
# Output: dist/rattle-lsp-<os>-<arch>[.exe]
# Env: RATTLE_CROSS_IMAGE (default rattle-lsp-cross:1), RATTLE_CROSS_REBUILD=1 forces an image rebuild.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
image=${RATTLE_CROSS_IMAGE:-rattle-lsp-cross:1}
out="$root/dist"

if [ "${RATTLE_CROSS_REBUILD:-0}" = 1 ] || ! docker image inspect "$image" >/dev/null 2>&1; then
  docker build -t "$image" "$root/scripts/cross"
fi
mkdir -p "$out"

# os-arch  rust-target  extension
targets="darwin-arm64:aarch64-apple-darwin:
darwin-amd64:x86_64-apple-darwin:
linux-arm64:aarch64-unknown-linux-musl:
linux-amd64:x86_64-unknown-linux-musl:
windows-arm64:aarch64-pc-windows-gnullvm:.exe
windows-amd64:x86_64-pc-windows-gnu:.exe"

echo "$targets" | while IFS=: read -r name triple ext; do
  echo "== $name ($triple)"
  rm -f "$out/rattle-lsp-$name$ext"
  docker run --rm \
    -v "$root":/work:ro -w /work \
    -v "$out":/out \
    -v rattle-lsp-cargo:/usr/local/cargo/registry \
    -v rattle-lsp-target-cross:/target -e CARGO_TARGET_DIR=/target \
    "$image" sh -c "cargo zigbuild --release --locked -p rattle-lsp --target $triple \
      && cp /target/$triple/release/rattle-lsp$ext /out/rattle-lsp-$name$ext"
done
# The Windows entry point of the plugin (bin/rattle-lsp.exe): an amd64 build,
# which runs natively on x64 and emulated on ARM64, and starts the binary that
# matches the machine.
echo "== windows-launcher (x86_64-pc-windows-gnu)"
rm -f "$out/rattle-lsp-windows-launcher.exe"
docker run --rm \
  -v "$root":/work:ro -w /work \
  -v "$out":/out \
  -v rattle-lsp-cargo:/usr/local/cargo/registry \
  -v rattle-lsp-target-cross:/target -e CARGO_TARGET_DIR=/target \
  "$image" sh -c "cargo zigbuild --release --locked -p rattle-lsp-select --target x86_64-pc-windows-gnu \
    && cp /target/x86_64-pc-windows-gnu/release/rattle-lsp-select.exe /out/rattle-lsp-windows-launcher.exe"
chmod +x "$out"/rattle-lsp-*
ls -l "$out"
