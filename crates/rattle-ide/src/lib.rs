//! Workspace analysis for Rattle: crates and modules from `BUILD.bazel`,
//! per-file item trees, import resolution across the crate graph, and the
//! editor features built on them (symbols, definition, references, hover,
//! call hierarchy) plus the reasons a rename would be unsafe.
//!
//! Every position is a byte offset into the file text. Every resolution says
//! how sure it is: see [`resolve::Res`].

pub mod antt;
pub mod bazel;
pub mod features;
pub mod ide;
pub mod index;
pub mod layout;
pub mod model;
pub mod rename;
pub mod resolve;
pub mod snapshot;
pub mod stats;
pub mod tables;
pub mod words;

pub use features::{
    CallEdgeData, CallItemData, DiagData, HoverData, Loc, RefLoc, SymKind, SymbolNode, Targets,
    WsSymbol,
};
pub use ide::{BuildHook, Ide};
pub use layout::{Config, NotAnalysed, NotAnalysedReason};
pub use model::{DefId, FileId, Span};
pub use rename::{
    apply_edits, rename_blockers, Blocker, BlockerKind, FileEdits, MentionPlace, Refusal,
    RefusalKind, RenamePlan, RenameTarget, Site, TextEditData, EXAMPLE_CAP,
};
pub use resolve::{CandKind, Cause, Confidence, Res};
pub use snapshot::Snapshot;
