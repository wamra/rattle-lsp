//! Language server shell for Rattle (`.rt`): protocol handling, document
//! sync and position conversion, with the language analysis behind the
//! [`analysis::Analysis`] trait.

pub mod analysis;
pub mod cli;
pub mod documents;
pub mod ide;
pub mod line_index;
pub mod paths;
pub mod server;
pub mod workspace;

pub use analysis::{Analysis, NullAnalysis};
pub use ide::IdeAnalysis;
pub use server::{run, Server, ServerError};
