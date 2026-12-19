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

impl SymbolKind {
    /// A stable name, used to carry the kind through a protocol round trip.
    pub fn name(self) -> &'static str {
        match self {
            SymbolKind::Module => "module",
            SymbolKind::Struct => "struct",
            SymbolKind::Enum => "enum",
            SymbolKind::Variant => "variant",
            SymbolKind::Trait => "trait",
            SymbolKind::Impl => "impl",
            SymbolKind::Function => "function",
            SymbolKind::Method => "method",
            SymbolKind::Field => "field",
            SymbolKind::Const => "const",
            SymbolKind::Static => "static",
            SymbolKind::TypeAlias => "type_alias",
            SymbolKind::Variable => "variable",
            SymbolKind::Parameter => "parameter",
            SymbolKind::Macro => "macro",
        }
    }

    pub fn from_name(name: &str) -> Option<SymbolKind> {
        const ALL: [SymbolKind; 15] = [
            SymbolKind::Module,
            SymbolKind::Struct,
            SymbolKind::Enum,
            SymbolKind::Variant,
            SymbolKind::Trait,
            SymbolKind::Impl,
            SymbolKind::Function,
            SymbolKind::Method,
            SymbolKind::Field,
            SymbolKind::Const,
            SymbolKind::Static,
            SymbolKind::TypeAlias,
            SymbolKind::Variable,
            SymbolKind::Parameter,
            SymbolKind::Macro,
        ];
        ALL.into_iter().find(|k| k.name() == name)
    }
}

/// A byte range in a file identified by URI (the file need not be open).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub uri: Uri,
    pub range: ByteRange,
}

/// A reference and how sure the analysis is that it refers to the symbol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefHit {
    pub location: Location,
    /// The use is matched by name only, because the type it is used on is not known.
    pub candidate: bool,
}

/// The optional capabilities an analysis implements. The server advertises
/// and routes exactly these.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    pub workspace_symbols: bool,
    pub call_hierarchy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverInfo {
    pub markdown: String,
    pub range: Option<ByteRange>,
}

/// A workspace-wide symbol search hit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceSymbol {
    pub name: String,
    pub kind: SymbolKind,
    pub container: Option<String>,
    pub location: Location,
}

/// A call hierarchy node.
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

    /// The optional capabilities this analysis implements.
    fn features(&self) -> Features {
        Features::default()
    }

    /// Like [`Analysis::references`], with each hit marked as exact or a
    /// candidate. The default reports every hit as exact.
    fn references_ranked(&self, uri: &Uri, offset: u32, include_decl: bool) -> Vec<RefHit> {
        self.references(uri, offset, include_decl)
            .into_iter()
            .map(|location| RefHit { location, candidate: false })
            .collect()
    }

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

    #[test]
    fn kinds_round_trip_by_name_and_defaults_are_conservative() {
        for name in ["module", "struct", "enum", "variant", "trait", "impl", "function", "method", "field", "const", "static", "type_alias", "variable", "parameter", "macro"] {
            assert_eq!(SymbolKind::from_name(name).map(SymbolKind::name), Some(name));
        }
        assert_eq!(SymbolKind::from_name("nope"), None);
        let uri = Uri::from_str("file:///a.rt").unwrap();
        let a = NullAnalysis;
        assert_eq!(a.features(), Features::default());
        assert!(a.references_ranked(&uri, 0, true).is_empty());
    }
}
