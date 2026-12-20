# Third-party notices

rattle-lsp is released under the license in `LICENSE`. Code adapted from the
upstream Rattle repository is listed in `NOTICE`.

The crates below are the dependencies locked in `Cargo.lock`. Some are used only
at build time (`proc-macro2`, `quote`, `syn`, `serde_derive`, `serde_repr`,
`unicode-ident`); the others are compiled into the binary, together with the
Rust standard library (MIT OR Apache-2.0, copyright The Rust Project
Contributors). Each crate's license text and copyright notice are in its
repository.

| Crate | Version | License | Source |
|---|---|---|---|
| bitflags | 1.3.2 | MIT/Apache-2.0 | <https://github.com/bitflags/bitflags> |
| countme | 3.0.1 | MIT OR Apache-2.0 | <https://github.com/matklad/countme> |
| crossbeam-channel | 0.5.17 | MIT OR Apache-2.0 | <https://github.com/crossbeam-rs/crossbeam> |
| crossbeam-utils | 0.8.23 | MIT OR Apache-2.0 | <https://github.com/crossbeam-rs/crossbeam> |
| fluent-uri | 0.1.4 | MIT | <https://github.com/yescallop/fluent-uri-rs> |
| hashbrown | 0.14.5 | MIT OR Apache-2.0 | <https://github.com/rust-lang/hashbrown> |
| itoa | 1.0.19 | MIT OR Apache-2.0 | <https://github.com/dtolnay/itoa> |
| log | 0.4.35 | MIT OR Apache-2.0 | <https://github.com/rust-lang/log> |
| lsp-server | 0.7.9 | MIT OR Apache-2.0 | <https://github.com/rust-lang/rust-analyzer/tree/master/lib/lsp-server> |
| lsp-types | 0.97.0 | MIT | <https://github.com/gluon-lang/lsp-types> |
| memchr | 2.8.4 | Unlicense OR MIT | <https://github.com/BurntSushi/memchr> |
| proc-macro2 | 1.0.107 | MIT OR Apache-2.0 | <https://github.com/dtolnay/proc-macro2> |
| quote | 1.0.47 | MIT OR Apache-2.0 | <https://github.com/dtolnay/quote> |
| rowan | 0.16.1 | MIT OR Apache-2.0 | <https://github.com/rust-analyzer/rowan> |
| rustc-hash | 1.1.0 | Apache-2.0/MIT | <https://github.com/rust-lang-nursery/rustc-hash> |
| serde | 1.0.230 | MIT OR Apache-2.0 | <https://github.com/serde-rs/serde> |
| serde_core | 1.0.230 | MIT OR Apache-2.0 | <https://github.com/serde-rs/serde> |
| serde_derive | 1.0.230 | MIT OR Apache-2.0 | <https://github.com/serde-rs/serde> |
| serde_json | 1.0.157 | MIT OR Apache-2.0 | <https://github.com/serde-rs/json> |
| serde_repr | 0.1.21 | MIT OR Apache-2.0 | <https://github.com/dtolnay/serde-repr> |
| syn | 3.0.10 | MIT OR Apache-2.0 | <https://github.com/dtolnay/syn> |
| text-size | 1.1.1 | MIT OR Apache-2.0 | <https://github.com/rust-analyzer/text-size> |
| unicode-ident | 1.0.27 | (MIT OR Apache-2.0) AND Unicode-3.0 | <https://github.com/dtolnay/unicode-ident> |
| zmij | 1.0.23 | MIT | <https://github.com/dtolnay/zmij> |
