# Cross-compilation image: Rust + zig + cargo-zigbuild, all six release targets.
# Versions are pinned; bump them here only.
FROM rust:1-trixie
ARG ZIG_VERSION=0.14.1
ARG ZIGBUILD_VERSION=0.25.1
RUN apt-get update \
 && apt-get install -y --no-install-recommends xz-utils ca-certificates curl \
 && rm -rf /var/lib/apt/lists/*
RUN arch=$(uname -m) \
 && curl -fsSL "https://ziglang.org/download/${ZIG_VERSION}/zig-${arch}-linux-${ZIG_VERSION}.tar.xz" -o /tmp/zig.tar.xz \
 && mkdir /opt/zig && tar -xJf /tmp/zig.tar.xz -C /opt/zig --strip-components=1 \
 && rm /tmp/zig.tar.xz && ln -s /opt/zig/zig /usr/local/bin/zig
RUN cargo install --locked --version "${ZIGBUILD_VERSION}" cargo-zigbuild
RUN rustup target add \
    aarch64-apple-darwin x86_64-apple-darwin \
    aarch64-unknown-linux-musl x86_64-unknown-linux-musl \
    x86_64-pc-windows-gnu aarch64-pc-windows-gnullvm
