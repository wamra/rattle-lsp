# CI image for scripts/ci-local.sh: the rust image plus the rustfmt and clippy
# components (the plain image does not ship them). scripts/cargo.sh runs it
# through RATTLE_RUST_IMAGE.
FROM rust:1-trixie
RUN rustup component add rustfmt clippy
