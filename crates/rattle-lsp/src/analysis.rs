//! The boundary between the protocol server and the language analysis.
//!
//! Everything here uses plain data with BYTE offsets into the file text; the
//! server converts to LSP positions through the line index of the target
//! file. Methods beyond the first group have default implementations so
//! that new capabilities can be added without breaking implementors.

use std::path::PathBuf;
use std::sync::Arc;

use lsp_types::Uri;

pub use crate::line_index::ByteRange;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Severity {
    Error,
    Warning,
    Information,
    Hint,
}

/// A diagnostic secondary location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Related {
    pub location: Location,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diag {
    pub range: ByteRange,
    pub severity: Severity,
    pub code: Option<String>,
    pub message: String,
    pub related: Vec<Related>,
}

impl Diag {
    pub fn new(range: ByteRange, severity: Severity, message: impl Into<String>) -> Self {
        Diag { range, severity, code: None, message: message.into(), related: Vec::new() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SymbolKind {
    Module,
    Struct,
    Enum,
    Variant,
    Trait,
    Impl,
    Function,
    Method,
    Field,
    Const,
    Static,
    TypeAlias,
    Variable,
    Parameter,
    Macro,
}

/// A document symbol with nested children.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub detail: Option<String>,
    pub kind: SymbolKind,
    /// The whole item.
    pub range: ByteRange,
    /// The name; must lie within `range`.
    pub selection_range: ByteRange,
    pub children: Vec<Symbol>,
}

/// A byte range in a file identified by URI (the file need not be open).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub uri: Uri,
    pub range: ByteRange,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverInfo {
    pub markdown: String,
    pub range: Option<ByteRange>,
}

/// A workspace-wide symbol search hit (not wired into the server yet).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub container: Option<String>,
    pub location: Location,
}

/// A call hierarchy node (not wired into the server yet).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallItem {
    pub name: String,
    pub kind: SymbolKind,
    pub detail: Option<String>,
    pub uri: Uri,
    pub range: ByteRange,
    pub selection_range: ByteRange,
}

/// An incoming or outgoing call edge: the other end plus the call sites,
/// which lie in the caller's file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallEdge {
    pub item: CallItem,
    pub call_sites: Vec<ByteRange>,
}

/// Result of `prepareRename`: the renameable range and the text to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrepareRename {
    pub range: ByteRange,
    pub placeholder: String,
}

/// Why a rename or prepareRename was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RenameRefusal {
    /// The analysis does not implement renaming.
    NotSupported,
    /// There is no symbol at the position.
    NothingToRename,
    /// The symbol cannot be renamed (for example it is defined elsewhere).
    NotRenameable(String),
    /// The new name is not a valid identifier.
    InvalidName(String),
    /// The new name would clash with an existing item.
    Conflict(String),
}

impl RenameRefusal {
    pub fn message(&self) -> String {
        match self {
            RenameRefusal::NotSupported => "rename is not supported".to_owned(),
            RenameRefusal::NothingToRename => "no symbol to rename at this position".to_owned(),
            RenameRefusal::NotRenameable(why) => format!("cannot rename: {why}"),
            RenameRefusal::InvalidName(why) => format!("invalid name: {why}"),
            RenameRefusal::Conflict(why) => format!("name conflict: {why}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEdit {
    pub range: ByteRange,
    pub new_text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEdit {
    pub uri: Uri,
    pub edits: Vec<TextEdit>,
}

/// The edits produced by a rename, grouped per file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenameEdits {
    pub files: Vec<FileEdit>,
}

/// Language analysis behind the server. Implementations may panic; the
/// server turns a panic inside a request into an internal-error response.
pub trait Analysis: Send {
    /// Sets the text of a file (open in the editor); `None` means closed.
    fn set_file(&mut self, uri: &Uri, text: Option<Arc<str>>);
    fn diagnostics(&self, uri: &Uri) -> Vec<Diag>;
    fn document_symbols(&self, uri: &Uri) -> Vec<Symbol>;
    fn definition(&self, uri: &Uri, offset: u32) -> Vec<Location>;
    fn references(&self, uri: &Uri, offset: u32, include_decl: bool) -> Vec<Location>;
    fn hover(&self, uri: &Uri, offset: u32) -> Option<HoverInfo>;

    /// Text of any file this analysis knows, open or not. The server falls
    /// back to this to convert locations in files that are not open.
    fn text(&self, _uri: &Uri) -> Option<Arc<str>> {
        None
    }

    /// Called once after initialize with the local workspace folders.
    fn set_workspace_roots(&mut self, _roots: &[PathBuf]) {}

    fn workspace_symbols(&self, _query: &str) -> Vec<WorkspaceSymbol> {
        Vec::new()
    }
    fn prepare_call_hierarchy(&self, _uri: &Uri, _offset: u32) -> Vec<CallItem> {
        Vec::new()
    }
    fn incoming_calls(&self, _item: &CallItem) -> Vec<CallEdge> {
        Vec::new()
    }
    fn outgoing_calls(&self, _item: &CallItem) -> Vec<CallEdge> {
        Vec::new()
    }
    fn prepare_rename(&self, _uri: &Uri, _offset: u32) -> Result<PrepareRename, RenameRefusal> {
        Err(RenameRefusal::NotSupported)
    }
    fn rename(&self, _uri: &Uri, _offset: u32, _new_name: &str) -> Result<RenameEdits, RenameRefusal> {
        Err(RenameRefusal::NotSupported)
    }
}

/// Analysis that knows nothing; every query is empty.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullAnalysis;

impl Analysis for NullAnalysis {
    fn set_file(&mut self, _uri: &Uri, _text: Option<Arc<str>>) {}
    fn diagnostics(&self, _uri: &Uri) -> Vec<Diag> {
        Vec::new()
    }
    fn document_symbols(&self, _uri: &Uri) -> Vec<Symbol> {
        Vec::new()
    }
    fn definition(&self, _uri: &Uri, _offset: u32) -> Vec<Location> {
        Vec::new()
    }
    fn references(&self, _uri: &Uri, _offset: u32, _include_decl: bool) -> Vec<Location> {
        Vec::new()
    }
    fn hover(&self, _uri: &Uri, _offset: u32) -> Option<HoverInfo> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn null_analysis_is_empty() {
        let uri = Uri::from_str("file:///a.rt").unwrap();
        let mut a = NullAnalysis;
        a.set_file(&uri, Some(Arc::from("x")));
        assert!(a.diagnostics(&uri).is_empty());
        assert!(a.document_symbols(&uri).is_empty());
        assert!(a.definition(&uri, 0).is_empty());
        assert!(a.references(&uri, 0, true).is_empty());
        assert!(a.hover(&uri, 0).is_none());
        assert!(a.text(&uri).is_none());
        assert!(a.workspace_symbols("x").is_empty());
        assert!(a.prepare_call_hierarchy(&uri, 0).is_empty());
        assert_eq!(a.prepare_rename(&uri, 0), Err(RenameRefusal::NotSupported));
        assert_eq!(a.rename(&uri, 0, "n"), Err(RenameRefusal::NotSupported));
        assert!(RenameRefusal::Conflict("x".into()).message().contains("x"));
    }
}
