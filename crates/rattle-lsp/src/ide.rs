//! The language analysis behind the server: [`rattle_ide::Ide`] adapted to
//! the [`Analysis`] trait. Paths and URIs are converted here; everything the
//! analysis reports is in byte offsets.

use std::path::PathBuf;
use std::sync::Arc;

use lsp_types::Uri;
use rattle_ide::{
    CallEdgeData, CallItemData, Confidence, Config, Ide, Loc, Refusal, RefusalKind, SymKind,
    SymbolNode, WsSymbol,
};

use crate::analysis::{
    Analysis, ByteRange, CallEdge, CallItem, Diag, Features, FileEdit, HoverInfo, Location,
    PrepareRename, RefHit, RefusalInfo, RefusalSite, RenameEdits, RenameRefusal, Severity, Symbol,
    SymbolKind, TextEdit, WorkspaceSymbol,
};
use crate::paths::{path_to_uri, uri_to_path};

/// How many workspace symbols one query returns.
const WORKSPACE_SYMBOL_CAP: usize = 200;

pub struct IdeAnalysis {
    ide: Ide,
    scanning: bool,
}

impl Default for IdeAnalysis {
    fn default() -> Self {
        IdeAnalysis::new()
    }
}

impl IdeAnalysis {
    pub fn new() -> IdeAnalysis {
        IdeAnalysis {
            ide: Ide::new(Config::default()),
            scanning: false,
        }
    }

    /// The underlying analysis, for callers that need more than the protocol does.
    pub fn ide(&self) -> &Ide {
        &self.ide
    }
}

fn byte_range(s: rattle_ide::Span) -> ByteRange {
    ByteRange::new(s.start, s.end)
}

fn kind(k: SymKind) -> SymbolKind {
    match k {
        SymKind::Module => SymbolKind::Module,
        SymKind::Struct => SymbolKind::Struct,
        SymKind::Enum => SymbolKind::Enum,
        SymKind::Variant => SymbolKind::Variant,
        SymKind::Trait => SymbolKind::Trait,
        SymKind::Impl => SymbolKind::Impl,
        SymKind::Function => SymbolKind::Function,
        SymKind::Method => SymbolKind::Method,
        SymKind::Field => SymbolKind::Field,
        SymKind::Const => SymbolKind::Const,
        SymKind::Static => SymbolKind::Static,
        SymKind::TypeAlias => SymbolKind::TypeAlias,
        SymKind::Variable => SymbolKind::Variable,
        SymKind::Parameter => SymbolKind::Parameter,
        SymKind::Macro => SymbolKind::Macro,
    }
}

fn sym_kind(k: SymbolKind) -> SymKind {
    match k {
        SymbolKind::Module => SymKind::Module,
        SymbolKind::Struct => SymKind::Struct,
        SymbolKind::Enum => SymKind::Enum,
        SymbolKind::Variant => SymKind::Variant,
        SymbolKind::Trait => SymKind::Trait,
        SymbolKind::Impl => SymKind::Impl,
        SymbolKind::Function => SymKind::Function,
        SymbolKind::Method => SymKind::Method,
        SymbolKind::Field => SymKind::Field,
        SymbolKind::Const => SymKind::Const,
        SymbolKind::Static => SymKind::Static,
        SymbolKind::TypeAlias => SymKind::TypeAlias,
        SymbolKind::Variable => SymKind::Variable,
        SymbolKind::Parameter => SymKind::Parameter,
        SymbolKind::Macro => SymKind::Macro,
    }
}

fn location(loc: &Loc) -> Option<Location> {
    Some(Location {
        uri: path_to_uri(&loc.path)?,
        range: byte_range(loc.span),
    })
}

fn symbol(n: &SymbolNode) -> Symbol {
    Symbol {
        name: n.name.clone(),
        detail: n.detail.clone(),
        kind: kind(n.kind),
        range: byte_range(n.range),
        selection_range: byte_range(n.selection),
        children: n.children.iter().map(symbol).collect(),
    }
}

fn call_item(d: &CallItemData) -> Option<CallItem> {
    Some(CallItem {
        name: d.name.clone(),
        kind: kind(d.kind),
        detail: d.detail.clone(),
        uri: path_to_uri(&d.path)?,
        range: byte_range(d.range),
        selection_range: byte_range(d.selection),
    })
}

fn call_item_data(i: &CallItem) -> Option<CallItemData> {
    Some(CallItemData {
        name: i.name.clone(),
        kind: sym_kind(i.kind),
        detail: i.detail.clone(),
        path: uri_to_path(&i.uri)?,
        range: rattle_ide::Span::new(i.range.start, i.range.end),
        selection: rattle_ide::Span::new(i.selection_range.start, i.selection_range.end),
    })
}

fn edges(list: Vec<CallEdgeData>) -> Vec<CallEdge> {
    list.into_iter()
        .filter_map(|e| {
            Some(CallEdge {
                item: call_item(&e.item)?,
                call_sites: e.call_sites.into_iter().map(byte_range).collect(),
            })
        })
        .collect()
}

fn path_of(uri: &Uri) -> Option<PathBuf> {
    uri_to_path(uri)
}

fn refusal(r: Refusal) -> RenameRefusal {
    let info = RefusalInfo {
        message: r.message(),
        sites: r
            .sites
            .iter()
            .filter_map(|s| {
                Some(RefusalSite {
                    uri: path_to_uri(&s.path)?,
                    range: byte_range(s.span),
                    line: s.line,
                    shown: s.shown.clone(),
                })
            })
            .collect(),
        total: r.total,
    };
    use RefusalKind as K;
    match r.kind {
        K::NothingToRename => RenameRefusal::NothingToRename(info),
        K::NotAName => RenameRefusal::NotAName(info),
        K::UnsupportedTarget => RenameRefusal::UnsupportedTarget(info),
        K::UnsupportedForm => RenameRefusal::UnsupportedForm(info),
        K::InsideMacroOrContract => RenameRefusal::InsideMacroOrContract(info),
        K::UnresolvedName => RenameRefusal::UnresolvedName(info),
        K::AmbiguousTarget => RenameRefusal::AmbiguousTarget(info),
        K::OutsideWorkspace => RenameRefusal::OutsideWorkspace(info),
        K::IndexingIncomplete => RenameRefusal::IndexingIncomplete(info),
        K::FilesNotAnalysed => RenameRefusal::FilesNotAnalysed(info),
        K::SyntaxErrors => RenameRefusal::SyntaxErrors(info),
        K::CandidateUses => RenameRefusal::CandidateUses(info),
        K::UnresolvedSameName => RenameRefusal::UnresolvedSameName(info),
        K::TextualMention => RenameRefusal::TextualMention(info),
        K::IncompleteScope => RenameRefusal::IncompleteScope(info),
        K::InvalidName => RenameRefusal::InvalidName(info),
        K::UnchangedName => RenameRefusal::UnchangedName(info),
        K::Collision => RenameRefusal::Collision(info),
        K::Capture => RenameRefusal::Capture(info),
        K::FileBackedModule => RenameRefusal::FileBackedModule(info),
        K::LoneCarriageReturn => RenameRefusal::LoneCarriageReturn(info),
        K::TraitMember => RenameRefusal::TraitMember(info),
        K::AliasedFile => RenameRefusal::AliasedFile(info),
        K::VerificationFailed => RenameRefusal::VerificationFailed(info),
    }
}

impl IdeAnalysis {
    /// The snapshot may lag the text of an open buffer for a moment (a build in
    /// progress skips publishing). A rename works on exact texts, so it waits for none of them to differ.
    fn check_fresh(
        &self,
        snap: &rattle_ide::Snapshot,
        p: &std::path::Path,
    ) -> Result<(), RenameRefusal> {
        let in_snapshot = snap
            .id_of(p)
            .and_then(|id| snap.file(id))
            .map(|f| f.text.clone());
        match (in_snapshot, self.ide.text(p)) {
            (Some(a), Some(b)) if a == b => Ok(()),
            _ => Err(RenameRefusal::VerificationFailed(RefusalInfo::new(
                "Rename refused: the workspace changed while the rename was being prepared; try again.",
            ))),
        }
    }
}

impl Analysis for IdeAnalysis {
    fn set_file(&mut self, uri: &Uri, text: Option<Arc<str>>) {
        if let Some(p) = path_of(uri) {
            self.ide.set_file(&p, text);
        }
    }

    fn diagnostics(&self, uri: &Uri) -> Vec<Diag> {
        let Some(p) = path_of(uri) else {
            return Vec::new();
        };
        self.ide
            .snapshot()
            .diagnostics(&p)
            .into_iter()
            .map(|d| Diag::new(byte_range(d.span), Severity::Error, d.message))
            .collect()
    }

    fn document_symbols(&self, uri: &Uri) -> Vec<Symbol> {
        let Some(p) = path_of(uri) else {
            return Vec::new();
        };
        self.ide
            .snapshot()
            .document_symbols(&p)
            .iter()
            .map(symbol)
            .collect()
    }

    fn definition(&self, uri: &Uri, offset: u32) -> Vec<Location> {
        let Some(p) = path_of(uri) else {
            return Vec::new();
        };
        self.ide
            .snapshot()
            .definition(&p, offset)
            .iter()
            .filter_map(location)
            .collect()
    }

    fn references(&self, uri: &Uri, offset: u32, include_decl: bool) -> Vec<Location> {
        self.references_ranked(uri, offset, include_decl)
            .into_iter()
            .map(|h| h.location)
            .collect()
    }

    fn references_ranked(&self, uri: &Uri, offset: u32, include_decl: bool) -> Vec<RefHit> {
        let Some(p) = path_of(uri) else {
            return Vec::new();
        };
        self.ide
            .snapshot()
            .references(&p, offset, include_decl)
            .iter()
            .filter_map(|r| {
                Some(RefHit {
                    location: location(&r.loc)?,
                    candidate: r.confidence == Confidence::Candidate,
                })
            })
            .collect()
    }

    fn hover(&self, uri: &Uri, offset: u32) -> Option<HoverInfo> {
        let p = path_of(uri)?;
        let h = self.ide.snapshot().hover(&p, offset)?;
        Some(HoverInfo {
            markdown: h.markdown,
            range: Some(byte_range(h.range)),
        })
    }

    fn text(&self, uri: &Uri) -> Option<Arc<str>> {
        self.ide.text(&path_of(uri)?)
    }

    fn set_workspace_roots(&mut self, roots: &[PathBuf]) {
        // The scan runs on its own thread; `initialize` is not held up.
        self.scanning = true;
        let _ = self.ide.start_scan(roots);
    }

    fn generation(&self) -> u64 {
        self.ide.generation()
    }

    fn busy(&self) -> bool {
        self.scanning && !self.ide.indexing_complete()
    }

    fn features(&self) -> Features {
        Features {
            workspace_symbols: true,
            call_hierarchy: true,
            rename: true,
        }
    }

    fn workspace_symbols(&self, query: &str) -> Vec<WorkspaceSymbol> {
        self.ide
            .snapshot()
            .workspace_symbols(query, WORKSPACE_SYMBOL_CAP)
            .iter()
            .filter_map(|s: &WsSymbol| {
                Some(WorkspaceSymbol {
                    name: s.name.clone(),
                    kind: kind(s.kind),
                    container: s.container.clone(),
                    location: location(&s.loc)?,
                })
            })
            .collect()
    }

    fn prepare_call_hierarchy(&self, uri: &Uri, offset: u32) -> Vec<CallItem> {
        let Some(p) = path_of(uri) else {
            return Vec::new();
        };
        self.ide
            .snapshot()
            .prepare_call_hierarchy(&p, offset)
            .iter()
            .filter_map(call_item)
            .collect()
    }

    fn incoming_calls(&self, item: &CallItem) -> Vec<CallEdge> {
        let Some(d) = call_item_data(item) else {
            return Vec::new();
        };
        edges(self.ide.snapshot().incoming_calls(&d))
    }

    fn outgoing_calls(&self, item: &CallItem) -> Vec<CallEdge> {
        let Some(d) = call_item_data(item) else {
            return Vec::new();
        };
        edges(self.ide.snapshot().outgoing_calls(&d))
    }

    fn prepare_rename(&self, uri: &Uri, offset: u32) -> Result<PrepareRename, RenameRefusal> {
        let Some(p) = path_of(uri) else {
            return Err(RenameRefusal::NothingToRename(RefusalInfo::new(
                "Rename refused: the document is not a local file.",
            )));
        };
        let snap = self.ide.snapshot();
        self.check_fresh(&snap, &p)?;
        let t = snap.prepare_rename(&p, offset).map_err(refusal)?;
        Ok(PrepareRename {
            range: byte_range(t.span),
            placeholder: t.placeholder,
        })
    }

    fn rename(&self, uri: &Uri, offset: u32, new_name: &str) -> Result<RenameEdits, RenameRefusal> {
        let Some(p) = path_of(uri) else {
            return Err(RenameRefusal::NothingToRename(RefusalInfo::new(
                "Rename refused: the document is not a local file.",
            )));
        };
        let snap = self.ide.snapshot();
        self.check_fresh(&snap, &p)?;
        let plan = snap
            .plan_rename(&p, offset, new_name, self.ide.config())
            .map_err(refusal)?;
        let mut files = Vec::with_capacity(plan.files.len());
        for fe in &plan.files {
            self.check_fresh(&snap, &fe.path)?;
            let Some(uri) = path_to_uri(&fe.path) else {
                return Err(RenameRefusal::OutsideWorkspace(RefusalInfo::new(
                    "Rename refused: a file to edit has no URI.",
                )));
            };
            let edits = fe
                .edits
                .iter()
                .map(|e| TextEdit {
                    range: byte_range(e.span),
                    new_text: e.new_text.clone(),
                })
                .collect();
            files.push(FileEdit { uri, edits });
        }
        Ok(RenameEdits { files })
    }
}
