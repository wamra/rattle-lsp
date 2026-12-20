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
        Diag {
            range,
            severity,
            code: None,
            message: message.into(),
            related: Vec::new(),
        }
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
    /// `prepareRename` and `rename`.
    pub rename: bool,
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

/// A place named by a refusal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusalSite {
    pub uri: Uri,
    pub range: ByteRange,
    /// 1-based; 0 when the whole file is meant.
    pub line: u32,
    /// `path:line`, as it appears in the message.
    pub shown: String,
}

/// What a refusal carries: the sentence for the user and the places it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusalInfo {
    /// One sentence starting "Rename refused:".
    pub message: String,
    /// Up to three example places.
    pub sites: Vec<RefusalSite>,
    /// How many places there are in all.
    pub total: usize,
}

impl RefusalInfo {
    /// A refusal without places.
    pub fn new(message: impl Into<String>) -> Self {
        RefusalInfo {
            message: message.into(),
            sites: Vec::new(),
            total: 0,
        }
    }
}

/// Why a rename or prepareRename was refused. Every variant but
/// [`RenameRefusal::NotSupported`] carries the sentence and the places.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RenameRefusal {
    /// The analysis does not implement renaming.
    NotSupported,
    /// The position is not on a name, or the file is unknown.
    NothingToRename(RefusalInfo),
    /// A keyword, a built-in, `self`, `Self`, `crate`, `super`, a lifetime or an alias.
    NotAName(RefusalInfo),
    /// A kind of definition that is not renamed.
    UnsupportedTarget(RefusalInfo),
    /// A spelling or syntax shape that is not handled.
    UnsupportedForm(RefusalInfo),
    /// The name is inside a macro call, an attribute or a contract body.
    InsideMacroOrContract(RefusalInfo),
    /// The name does not resolve to a definition.
    UnresolvedName(RefusalInfo),
    /// The position stands for more than one definition.
    AmbiguousTarget(RefusalInfo),
    /// The definition, or a file to edit, is outside the workspace roots.
    OutsideWorkspace(RefusalInfo),
    IndexingIncomplete(RefusalInfo),
    /// Files that could use the name are not analysed.
    FilesNotAnalysed(RefusalInfo),
    /// Files that could use the name have syntax errors.
    SyntaxErrors(RefusalInfo),
    /// Uses that are matched by name only.
    CandidateUses(RefusalInfo),
    /// Uses of the same name that did not resolve.
    UnresolvedSameName(RefusalInfo),
    /// The name appears as text in a macro, attribute, contract or `.antt` file.
    TextualMention(RefusalInfo),
    /// An item macro or derive could define or use names in a scope that sees the item.
    IncompleteScope(RefusalInfo),
    /// The new name is not a valid identifier, or is a keyword.
    InvalidName(RefusalInfo),
    UnchangedName(RefusalInfo),
    /// The new name is already defined in the same scope.
    Collision(RefusalInfo),
    /// The new name would change what some use refers to.
    Capture(RefusalInfo),
    /// `mod name;`, or a module that holds one.
    FileBackedModule(RefusalInfo),
    LoneCarriageReturn(RefusalInfo),
    /// The item takes part in a trait.
    TraitMember(RefusalInfo),
    /// A file to edit is also indexed under another path (a symbolic link).
    AliasedFile(RefusalInfo),
    /// The edited text does not index as expected, or the workspace moved on while planning.
    VerificationFailed(RefusalInfo),
}

impl RenameRefusal {
    /// The sentence and places, for every variant but `NotSupported`.
    pub fn info(&self) -> Option<&RefusalInfo> {
        use RenameRefusal::*;
        match self {
            NotSupported => None,
            NothingToRename(i)
            | NotAName(i)
            | UnsupportedTarget(i)
            | UnsupportedForm(i)
            | InsideMacroOrContract(i)
            | UnresolvedName(i)
            | AmbiguousTarget(i)
            | OutsideWorkspace(i)
            | IndexingIncomplete(i)
            | FilesNotAnalysed(i)
            | SyntaxErrors(i)
            | CandidateUses(i)
            | UnresolvedSameName(i)
            | TextualMention(i)
            | IncompleteScope(i)
            | InvalidName(i)
            | UnchangedName(i)
            | Collision(i)
            | Capture(i)
            | FileBackedModule(i)
            | LoneCarriageReturn(i)
            | TraitMember(i)
            | AliasedFile(i)
            | VerificationFailed(i) => Some(i),
        }
    }

    pub fn message(&self) -> String {
        match self.info() {
            Some(i) => i.message.clone(),
            None => "Rename refused: rename is not supported.".to_owned(),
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
            .map(|location| RefHit {
                location,
                candidate: false,
            })
            .collect()
    }

    /// Text of any file this analysis knows, open or not. The server falls
    /// back to this to convert locations in files that are not open.
    fn text(&self, _uri: &Uri) -> Option<Arc<str>> {
        None
    }

    /// Called once after initialize with the local workspace folders.
    fn set_workspace_roots(&mut self, _roots: &[PathBuf]) {}

    /// Changes whenever a newer view of the workspace has landed in the
    /// background, so earlier answers may be out of date.
    fn generation(&self) -> u64 {
        0
    }

    /// Whether background work is still running; the server then checks
    /// [`Analysis::generation`] regularly while it waits for messages.
    fn busy(&self) -> bool {
        false
    }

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
    fn rename(
        &self,
        _uri: &Uri,
        _offset: u32,
        _new_name: &str,
    ) -> Result<RenameEdits, RenameRefusal> {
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
        assert!(
            RenameRefusal::Collision(RefusalInfo::new("Rename refused: x."))
                .message()
                .contains("x")
        );
        assert_eq!(
            RenameRefusal::NotSupported.message(),
            "Rename refused: rename is not supported."
        );
    }

    #[test]
    fn kinds_round_trip_by_name_and_defaults_are_conservative() {
        for name in [
            "module",
            "struct",
            "enum",
            "variant",
            "trait",
            "impl",
            "function",
            "method",
            "field",
            "const",
            "static",
            "type_alias",
            "variable",
            "parameter",
            "macro",
        ] {
            assert_eq!(
                SymbolKind::from_name(name).map(SymbolKind::name),
                Some(name)
            );
        }
        assert_eq!(SymbolKind::from_name("nope"), None);
        let uri = Uri::from_str("file:///a.rt").unwrap();
        let a = NullAnalysis;
        assert_eq!(a.features(), Features::default());
        assert!(a.references_ranked(&uri, 0, true).is_empty());
    }
}
