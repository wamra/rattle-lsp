//! The LSP main loop: handshake, dispatch, document sync and conversion of
//! analysis results into protocol types. Logs go to stderr only; stdout is
//! the protocol channel.

use std::collections::HashMap;
use std::fmt;
use std::ops::ControlFlow;
use std::panic::{catch_unwind, AssertUnwindSafe};

use lsp_server::{Connection, ErrorCode, Message, Notification, Request, Response};
use lsp_types::{
    CallHierarchyIncomingCall, CallHierarchyIncomingCallsParams, CallHierarchyItem,
    CallHierarchyOutgoingCall, CallHierarchyOutgoingCallsParams, CallHierarchyPrepareParams,
    CallHierarchyServerCapability, DidChangeTextDocumentParams, DidCloseTextDocumentParams,
    DidOpenTextDocumentParams, DidSaveTextDocumentParams, DocumentChanges, DocumentSymbol,
    DocumentSymbolParams, DocumentSymbolResponse, GotoDefinitionParams, GotoDefinitionResponse,
    Hover, HoverContents, HoverParams, HoverProviderCapability, InitializeParams, MarkupContent,
    MarkupKind, NumberOrString, OneOf, OptionalVersionedTextDocumentIdentifier,
    PrepareRenameResponse, PublishDiagnosticsParams, ReferenceParams, RenameOptions, RenameParams,
    SaveOptions, ServerCapabilities, SymbolInformation, TextDocumentEdit,
    TextDocumentPositionParams, TextDocumentSyncCapability, TextDocumentSyncKind,
    TextDocumentSyncOptions, Uri, WorkspaceEdit, WorkspaceSymbolParams, WorkspaceSymbolResponse,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::analysis::{self, Analysis, Features};
use crate::documents::Documents;
use crate::line_index::{LineIndex, PositionEncoding};
use crate::workspace::{Folder, Workspace};

/// A fatal server error: the session ended abnormally.
#[derive(Debug)]
pub struct ServerError(String);

impl ServerError {
    fn new(msg: impl Into<String>) -> Self {
        ServerError(msg.into())
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ServerError {}

/// A failure inside one handler; becomes a JSON-RPC error response.
#[derive(Debug)]
struct HandlerError {
    code: ErrorCode,
    message: String,
}

impl HandlerError {
    fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        HandlerError {
            code,
            message: message.into(),
        }
    }
}

type HandlerResult = Result<Value, HandlerError>;

fn log(msg: &str) {
    eprintln!("rattle-lsp: {msg}");
}

fn refused(r: &analysis::RenameRefusal) -> HandlerError {
    HandlerError::new(ErrorCode::RequestFailed, r.message())
}

fn not_open() -> HandlerError {
    HandlerError::new(
        ErrorCode::RequestFailed,
        "Rename refused: the document is not open.",
    )
}

fn parse<P: DeserializeOwned>(params: Value) -> Result<P, HandlerError> {
    serde_json::from_value(params)
        .map_err(|e| HandlerError::new(ErrorCode::InvalidParams, format!("invalid params: {e}")))
}

fn to_json<T: serde::Serialize>(value: T) -> HandlerResult {
    serde_json::to_value(value).map_err(|e| {
        HandlerError::new(
            ErrorCode::InternalError,
            format!("serialization failed: {e}"),
        )
    })
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_owned()
    }
}

/// Capabilities of the always-on features.
pub fn capabilities(encoding: PositionEncoding) -> ServerCapabilities {
    capabilities_for(encoding, &Features::default())
}

/// Capabilities that match exactly what the server wires up for an analysis
/// that implements `features`.
pub fn capabilities_for(encoding: PositionEncoding, features: &Features) -> ServerCapabilities {
    ServerCapabilities {
        position_encoding: Some(encoding.kind()),
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::INCREMENTAL),
                will_save: None,
                will_save_wait_until: None,
                save: Some(
                    SaveOptions {
                        include_text: Some(false),
                    }
                    .into(),
                ),
            },
        )),
        document_symbol_provider: Some(OneOf::Left(true)),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        workspace_symbol_provider: features.workspace_symbols.then_some(OneOf::Left(true)),
        call_hierarchy_provider: features
            .call_hierarchy
            .then_some(CallHierarchyServerCapability::Simple(true)),
        rename_provider: features.rename.then_some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: Default::default(),
        })),
        ..ServerCapabilities::default()
    }
}

pub struct Server {
    connection: Connection,
    analysis: Box<dyn Analysis>,
    features: Features,
    documents: Documents,
    workspace: Workspace,
    encoding: PositionEncoding,
    /// The client accepts `documentChanges` in a workspace edit.
    document_changes: bool,
    shutdown_requested: bool,
    /// What was last published for each open document.
    published: HashMap<Uri, Vec<analysis::Diag>>,
    /// The analysis generation the diagnostics were last checked against.
    seen_generation: u64,
}

/// How often the loop looks for a newer analysis while background work runs.
const BACKGROUND_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// Runs a full session on `connection`: handshake, then the message loop
/// until `exit`. Returns `Ok` after a clean `shutdown` + `exit`.
pub fn run(connection: Connection, analysis: Box<dyn Analysis>) -> Result<(), ServerError> {
    Server::initialize(connection, analysis)?.main_loop()
}

impl Server {
    /// Performs the `initialize` handshake.
    pub fn initialize(
        connection: Connection,
        mut analysis: Box<dyn Analysis>,
    ) -> Result<Server, ServerError> {
        let (id, raw) = connection
            .initialize_start()
            .map_err(|e| ServerError::new(format!("initialize failed: {e}")))?;
        let params: InitializeParams = match serde_json::from_value(raw) {
            Ok(p) => p,
            Err(e) => {
                let resp = Response::new_err(
                    id,
                    ErrorCode::InvalidParams as i32,
                    format!("invalid initialize params: {e}"),
                );
                let _ = connection.sender.send(resp.into());
                return Err(ServerError::new(format!("invalid initialize params: {e}")));
            }
        };
        let offered = params
            .capabilities
            .general
            .as_ref()
            .and_then(|g| g.position_encodings.as_deref());
        let encoding = PositionEncoding::negotiate(offered);
        let document_changes = params
            .capabilities
            .workspace
            .as_ref()
            .and_then(|w| w.workspace_edit.as_ref())
            .and_then(|e| e.document_changes)
            .unwrap_or(false);
        #[allow(deprecated)]
        let root_uri = params.root_uri.clone();
        let folders = params
            .workspace_folders
            .unwrap_or_default()
            .into_iter()
            .map(|f| Folder {
                uri: f.uri,
                name: f.name,
            })
            .collect();
        let workspace = Workspace::new(root_uri, folders);

        let roots = workspace.roots();
        if catch_unwind(AssertUnwindSafe(|| analysis.set_workspace_roots(&roots))).is_err() {
            log("analysis panicked in set_workspace_roots");
        }

        let features = analysis.features();
        let result = serde_json::json!({
            "capabilities": capabilities_for(encoding, &features),
            "serverInfo": { "name": "rattle-lsp", "version": env!("CARGO_PKG_VERSION") },
        });
        connection
            .sender
            .send(Response::new_ok(id, result).into())
            .map_err(|_| ServerError::new("client disconnected during initialize"))?;

        Ok(Server {
            connection,
            analysis,
            features,
            documents: Documents::new(encoding),
            workspace,
            encoding,
            document_changes,
            shutdown_requested: false,
            published: HashMap::new(),
            seen_generation: 0,
        })
    }

    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    pub fn encoding(&self) -> PositionEncoding {
        self.encoding
    }

    fn send(&self, msg: impl Into<Message>) -> Result<(), ServerError> {
        self.connection
            .sender
            .send(msg.into())
            .map_err(|_| ServerError::new("client disconnected"))
    }

    pub fn main_loop(mut self) -> Result<(), ServerError> {
        loop {
            let received = if self.analysis.busy() {
                match self.connection.receiver.recv_timeout(BACKGROUND_POLL) {
                    Ok(m) => Ok(m),
                    Err(e) if e.is_timeout() => {
                        self.refresh_diagnostics();
                        continue;
                    }
                    Err(_) => Err(()),
                }
            } else {
                self.connection.receiver.recv().map_err(|_| ())
            };
            let msg = match received {
                Ok(m) => m,
                Err(()) if self.shutdown_requested => return Ok(()),
                Err(()) => return Err(ServerError::new("connection closed without exit")),
            };
            let outcome = self.dispatch(msg)?;
            if outcome.is_break() {
                return Ok(());
            }
            self.refresh_diagnostics();
        }
    }

    fn dispatch(&mut self, msg: Message) -> Result<ControlFlow<()>, ServerError> {
        match msg {
            Message::Request(req) => self.on_request(req)?,
            Message::Notification(n) if n.method == "exit" => {
                return if self.shutdown_requested {
                    Ok(ControlFlow::Break(()))
                } else {
                    Err(ServerError::new("exit received before shutdown"))
                };
            }
            Message::Notification(n) => self.on_notification(n)?,
            Message::Response(_) => {}
        }
        Ok(ControlFlow::Continue(()))
    }

    /// When a newer analysis has landed since the last look, publishes the
    /// diagnostics of every open document whose list changed.
    fn refresh_diagnostics(&mut self) {
        let generation = self.analysis.generation();
        if generation == self.seen_generation {
            return;
        }
        self.seen_generation = generation;
        for uri in self.documents.uris() {
            let current = match catch_unwind(AssertUnwindSafe(|| self.analysis.diagnostics(&uri))) {
                Ok(d) => d,
                Err(_) => continue,
            };
            if self.published.get(&uri) != Some(&current) {
                if let Err(e) = self.publish_diagnostics(&uri) {
                    log(&format!(
                        "publishing diagnostics for {}: {}",
                        uri.as_str(),
                        e.message
                    ));
                }
            }
        }
    }

    fn on_request(&mut self, req: Request) -> Result<(), ServerError> {
        let Request { id, method, params } = req;
        if method == "shutdown" {
            self.shutdown_requested = true;
            return self.send(Response::new_ok(id, Value::Null));
        }
        if self.shutdown_requested {
            return self.send(Response::new_err(
                id,
                ErrorCode::InvalidRequest as i32,
                "server is shutting down".to_owned(),
            ));
        }
        let outcome = catch_unwind(AssertUnwindSafe(|| self.handle_request(&method, params)));
        let resp = match outcome {
            Ok(Ok(value)) => Response::new_ok(id, value),
            Ok(Err(e)) => Response::new_err(id, e.code as i32, e.message),
            Err(payload) => {
                let msg = panic_message(payload.as_ref());
                log(&format!("panic while handling {method}: {msg}"));
                Response::new_err(
                    id,
                    ErrorCode::InternalError as i32,
                    format!("internal error while handling {method}: {msg}"),
                )
            }
        };
        self.send(resp)
    }

    fn handle_request(&self, method: &str, params: Value) -> HandlerResult {
        match method {
            "textDocument/documentSymbol" => self.document_symbol(parse(params)?),
            "textDocument/definition" => self.definition(parse(params)?),
            "textDocument/references" => self.references(parse(params)?),
            "textDocument/hover" => self.hover(parse(params)?),
            "workspace/symbol" if self.features.workspace_symbols => {
                self.workspace_symbol(parse(params)?)
            }
            "textDocument/prepareCallHierarchy" if self.features.call_hierarchy => {
                self.prepare_call_hierarchy(parse(params)?)
            }
            "callHierarchy/incomingCalls" if self.features.call_hierarchy => {
                self.incoming_calls(parse(params)?)
            }
            "callHierarchy/outgoingCalls" if self.features.call_hierarchy => {
                self.outgoing_calls(parse(params)?)
            }
            "textDocument/prepareRename" if self.features.rename => {
                self.prepare_rename(parse(params)?)
            }
            "textDocument/rename" if self.features.rename => self.rename(parse(params)?),
            _ => Err(HandlerError::new(
                ErrorCode::MethodNotFound,
                format!("method not found: {method}"),
            )),
        }
    }

    fn on_notification(&mut self, n: Notification) -> Result<(), ServerError> {
        let Notification { method, params } = n;
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            self.handle_notification(&method, params)
        }));
        match outcome {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
                log(&format!("notification {method}: {}", e.message));
                Ok(())
            }
            Err(payload) => {
                log(&format!(
                    "panic while handling {method}: {}",
                    panic_message(payload.as_ref())
                ));
                Ok(())
            }
        }
    }

    fn handle_notification(&mut self, method: &str, params: Value) -> Result<(), HandlerError> {
        match method {
            "textDocument/didOpen" => {
                let p: DidOpenTextDocumentParams = parse(params)?;
                let item = p.text_document;
                let doc = self
                    .documents
                    .open(item.uri.clone(), item.version, item.text);
                let text = doc.text.clone();
                self.analysis.set_file(&item.uri, Some(text));
                self.publish_diagnostics(&item.uri)
            }
            "textDocument/didChange" => {
                let p: DidChangeTextDocumentParams = parse(params)?;
                let uri = p.text_document.uri;
                let doc = self
                    .documents
                    .change(&uri, p.text_document.version, p.content_changes)
                    .map_err(|e| HandlerError::new(ErrorCode::InvalidParams, e.to_string()))?;
                let text = doc.text.clone();
                self.analysis.set_file(&uri, Some(text));
                self.publish_diagnostics(&uri)
            }
            "textDocument/didClose" => {
                let p: DidCloseTextDocumentParams = parse(params)?;
                let uri = p.text_document.uri;
                self.documents.close(&uri);
                self.analysis.set_file(&uri, None);
                self.publish_diagnostics(&uri)
            }
            "textDocument/didSave" => {
                let p: DidSaveTextDocumentParams = parse(params)?;
                self.publish_diagnostics(&p.text_document.uri)
            }
            // `initialized`, `$/cancelRequest`, `$/setTrace` and any other
            // notification need no action.
            _ => Ok(()),
        }
    }

    fn resolver(&self) -> Resolver<'_> {
        Resolver {
            documents: &self.documents,
            analysis: self.analysis.as_ref(),
            encoding: self.encoding,
            cache: HashMap::new(),
        }
    }

    /// Publishes the diagnostics for `uri`; an empty list when it is not open.
    fn publish_diagnostics(&mut self, uri: &Uri) -> Result<(), HandlerError> {
        let (diagnostics, version, raw) = match self.documents.get(uri) {
            Some(doc) => {
                let mut resolver = self.resolver();
                let raw = self.analysis.diagnostics(uri);
                (
                    raw.iter()
                        .map(|d| convert_diag(d, &doc.index, &mut resolver))
                        .collect(),
                    Some(doc.version),
                    Some(raw),
                )
            }
            None => (Vec::new(), None, None),
        };
        match raw {
            Some(r) => {
                self.published.insert(uri.clone(), r);
            }
            None => {
                self.published.remove(uri);
            }
        }
        let params = PublishDiagnosticsParams {
            uri: uri.clone(),
            diagnostics,
            version,
        };
        self.send(Notification::new(
            "textDocument/publishDiagnostics".to_owned(),
            params,
        ))
        .map_err(|e| HandlerError::new(ErrorCode::InternalError, e.to_string()))
    }

    fn document_symbol(&self, p: DocumentSymbolParams) -> HandlerResult {
        let uri = p.text_document.uri;
        let Some(doc) = self.documents.get(&uri) else {
            return to_json(DocumentSymbolResponse::Nested(Vec::new()));
        };
        let symbols: Vec<DocumentSymbol> = self
            .analysis
            .document_symbols(&uri)
            .iter()
            .map(|s| convert_symbol(s, &doc.index))
            .collect();
        to_json(DocumentSymbolResponse::Nested(symbols))
    }

    fn definition(&self, p: GotoDefinitionParams) -> HandlerResult {
        let pos = p.text_document_position_params;
        let uri = pos.text_document.uri;
        let Some(doc) = self.documents.get(&uri) else {
            return to_json(GotoDefinitionResponse::Array(Vec::new()));
        };
        let offset = doc.index.offset(pos.position);
        let locations = self.analysis.definition(&uri, offset);
        to_json(GotoDefinitionResponse::Array(
            self.resolver().locations(&locations),
        ))
    }

    fn references(&self, p: ReferenceParams) -> HandlerResult {
        let pos = p.text_document_position;
        let uri = pos.text_document.uri;
        let Some(doc) = self.documents.get(&uri) else {
            return to_json(Vec::<lsp_types::Location>::new());
        };
        let offset = doc.index.offset(pos.position);
        // Exact uses first, then the ones matched by name only.
        let mut hits = self
            .analysis
            .references_ranked(&uri, offset, p.context.include_declaration);
        hits.sort_by_key(|h| h.candidate);
        let locations: Vec<analysis::Location> = hits.into_iter().map(|h| h.location).collect();
        to_json(self.resolver().locations(&locations))
    }

    #[allow(deprecated)]
    fn workspace_symbol(&self, p: WorkspaceSymbolParams) -> HandlerResult {
        let mut resolver = self.resolver();
        let symbols: Vec<SymbolInformation> = self
            .analysis
            .workspace_symbols(&p.query)
            .iter()
            .filter_map(|s| {
                Some(SymbolInformation {
                    name: s.name.clone(),
                    kind: convert_kind(s.kind),
                    tags: None,
                    deprecated: None,
                    location: resolver.location(&s.location)?,
                    container_name: s.container.clone(),
                })
            })
            .collect();
        to_json(WorkspaceSymbolResponse::Flat(symbols))
    }

    fn prepare_call_hierarchy(&self, p: CallHierarchyPrepareParams) -> HandlerResult {
        let pos = p.text_document_position_params;
        let uri = pos.text_document.uri;
        let Some(doc) = self.documents.get(&uri) else {
            return Ok(Value::Null);
        };
        let offset = doc.index.offset(pos.position);
        let mut resolver = self.resolver();
        let items: Vec<CallHierarchyItem> = self
            .analysis
            .prepare_call_hierarchy(&uri, offset)
            .iter()
            .filter_map(|i| convert_call_item(i, &mut resolver))
            .collect();
        if items.is_empty() {
            Ok(Value::Null)
        } else {
            to_json(items)
        }
    }

    fn incoming_calls(&self, p: CallHierarchyIncomingCallsParams) -> HandlerResult {
        let item = parse_call_item(&p.item)?;
        let mut resolver = self.resolver();
        let calls: Vec<CallHierarchyIncomingCall> = self
            .analysis
            .incoming_calls(&item)
            .iter()
            .filter_map(|e| {
                let from = convert_call_item(&e.item, &mut resolver)?;
                let from_ranges = call_site_ranges(&e.call_sites, &e.item.uri, &mut resolver);
                Some(CallHierarchyIncomingCall { from, from_ranges })
            })
            .collect();
        to_json(calls)
    }

    fn outgoing_calls(&self, p: CallHierarchyOutgoingCallsParams) -> HandlerResult {
        let item = parse_call_item(&p.item)?;
        let mut resolver = self.resolver();
        let calls: Vec<CallHierarchyOutgoingCall> = self
            .analysis
            .outgoing_calls(&item)
            .iter()
            .filter_map(|e| {
                let to = convert_call_item(&e.item, &mut resolver)?;
                // The call sites are in the caller, which is the item asked about.
                let from_ranges = call_site_ranges(&e.call_sites, &item.uri, &mut resolver);
                Some(CallHierarchyOutgoingCall { to, from_ranges })
            })
            .collect();
        to_json(calls)
    }

    fn prepare_rename(&self, p: TextDocumentPositionParams) -> HandlerResult {
        let uri = p.text_document.uri;
        let Some(doc) = self.documents.get(&uri) else {
            return Err(not_open());
        };
        let offset = doc.index.offset(p.position);
        match self.analysis.prepare_rename(&uri, offset) {
            Ok(r) => to_json(PrepareRenameResponse::RangeWithPlaceholder {
                range: doc.index.range(r.range),
                placeholder: r.placeholder,
            }),
            Err(refusal) => Err(refused(&refusal)),
        }
    }

    fn rename(&self, p: RenameParams) -> HandlerResult {
        let pos = p.text_document_position;
        let uri = pos.text_document.uri;
        let Some(doc) = self.documents.get(&uri) else {
            return Err(not_open());
        };
        let offset = doc.index.offset(pos.position);
        let edits = match self.analysis.rename(&uri, offset, &p.new_name) {
            Ok(e) => e,
            Err(refusal) => return Err(refused(&refusal)),
        };
        let mut resolver = self.resolver();
        let mut per_file: Vec<(Uri, Option<i32>, Vec<lsp_types::TextEdit>)> = Vec::new();
        for f in &edits.files {
            // A range that cannot be converted would put an edit in the wrong place: give up instead.
            let Some(index) = resolver.index(&f.uri) else {
                return Err(HandlerError::new(
                    ErrorCode::RequestFailed,
                    format!(
                        "Rename refused: the text of {} is not available.",
                        f.uri.as_str()
                    ),
                ));
            };
            let list = f
                .edits
                .iter()
                .map(|e| lsp_types::TextEdit {
                    range: index.range(e.range),
                    new_text: e.new_text.clone(),
                })
                .collect();
            let version = self.documents.get(&f.uri).map(|d| d.version);
            per_file.push((f.uri.clone(), version, list));
        }
        let edit = if self.document_changes {
            WorkspaceEdit {
                changes: None,
                document_changes: Some(DocumentChanges::Edits(
                    per_file
                        .into_iter()
                        .map(|(uri, version, edits)| TextDocumentEdit {
                            text_document: OptionalVersionedTextDocumentIdentifier { uri, version },
                            edits: edits.into_iter().map(OneOf::Left).collect(),
                        })
                        .collect(),
                )),
                change_annotations: None,
            }
        } else {
            WorkspaceEdit {
                changes: Some(
                    per_file
                        .into_iter()
                        .map(|(uri, _, edits)| (uri, edits))
                        .collect(),
                ),
                document_changes: None,
                change_annotations: None,
            }
        };
        to_json(edit)
    }

    fn hover(&self, p: HoverParams) -> HandlerResult {
        let pos = p.text_document_position_params;
        let uri = pos.text_document.uri;
        let Some(doc) = self.documents.get(&uri) else {
            return Ok(Value::Null);
        };
        let offset = doc.index.offset(pos.position);
        match self.analysis.hover(&uri, offset) {
            None => Ok(Value::Null),
            Some(info) => to_json(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: info.markdown,
                }),
                range: info.range.map(|r| doc.index.range(r)),
            }),
        }
    }
}

/// Converts analysis locations to LSP locations, building a line index for
/// files that are not open from the text the analysis can supply.
struct Resolver<'a> {
    documents: &'a Documents,
    analysis: &'a dyn Analysis,
    encoding: PositionEncoding,
    cache: HashMap<Uri, Option<LineIndex>>,
}

impl Resolver<'_> {
    fn index(&mut self, uri: &Uri) -> Option<&LineIndex> {
        let (documents, analysis, encoding) = (self.documents, self.analysis, self.encoding);
        self.cache
            .entry(uri.clone())
            .or_insert_with(|| match documents.get(uri) {
                Some(doc) => Some(doc.index.clone()),
                None => analysis.text(uri).map(|t| LineIndex::new(t, encoding)),
            })
            .as_ref()
    }

    fn location(&mut self, loc: &analysis::Location) -> Option<lsp_types::Location> {
        let Some(index) = self.index(&loc.uri) else {
            log(&format!(
                "no text for {}; dropping location",
                loc.uri.as_str()
            ));
            return None;
        };
        Some(lsp_types::Location {
            uri: loc.uri.clone(),
            range: index.range(loc.range),
        })
    }

    fn locations(&mut self, locs: &[analysis::Location]) -> Vec<lsp_types::Location> {
        locs.iter().filter_map(|l| self.location(l)).collect()
    }
}

fn convert_severity(s: analysis::Severity) -> lsp_types::DiagnosticSeverity {
    use lsp_types::DiagnosticSeverity as D;
    match s {
        analysis::Severity::Error => D::ERROR,
        analysis::Severity::Warning => D::WARNING,
        analysis::Severity::Information => D::INFORMATION,
        analysis::Severity::Hint => D::HINT,
    }
}

fn convert_diag(
    d: &analysis::Diag,
    index: &LineIndex,
    resolver: &mut Resolver<'_>,
) -> lsp_types::Diagnostic {
    let related: Vec<lsp_types::DiagnosticRelatedInformation> = d
        .related
        .iter()
        .filter_map(|r| {
            resolver
                .location(&r.location)
                .map(|location| lsp_types::DiagnosticRelatedInformation {
                    location,
                    message: r.message.clone(),
                })
        })
        .collect();
    lsp_types::Diagnostic {
        range: index.range(d.range),
        severity: Some(convert_severity(d.severity)),
        code: d.code.clone().map(NumberOrString::String),
        source: Some("rattle".to_owned()),
        message: d.message.clone(),
        related_information: if related.is_empty() {
            None
        } else {
            Some(related)
        },
        ..lsp_types::Diagnostic::default()
    }
}

fn convert_kind(k: analysis::SymbolKind) -> lsp_types::SymbolKind {
    use analysis::SymbolKind as K;
    use lsp_types::SymbolKind as L;
    match k {
        K::Module => L::MODULE,
        K::Struct => L::STRUCT,
        K::Enum => L::ENUM,
        K::Variant => L::ENUM_MEMBER,
        K::Trait => L::INTERFACE,
        K::Impl => L::OBJECT,
        K::Function => L::FUNCTION,
        K::Method => L::METHOD,
        K::Field => L::FIELD,
        K::Const => L::CONSTANT,
        K::Static => L::VARIABLE,
        K::TypeAlias => L::CLASS,
        K::Variable | K::Parameter => L::VARIABLE,
        K::Macro => L::FUNCTION,
    }
}

#[allow(deprecated)]
fn convert_symbol(s: &analysis::Symbol, index: &LineIndex) -> DocumentSymbol {
    let children: Vec<DocumentSymbol> = s
        .children
        .iter()
        .map(|c| convert_symbol(c, index))
        .collect();
    DocumentSymbol {
        name: s.name.clone(),
        detail: s.detail.clone(),
        kind: convert_kind(s.kind),
        tags: None,
        deprecated: None,
        range: index.range(s.range),
        selection_range: index.range(s.selection_range),
        children: if children.is_empty() {
            None
        } else {
            Some(children)
        },
    }
}

fn convert_call_item(
    item: &analysis::CallItem,
    resolver: &mut Resolver<'_>,
) -> Option<CallHierarchyItem> {
    let index = resolver.index(&item.uri)?;
    Some(CallHierarchyItem {
        name: item.name.clone(),
        kind: convert_kind(item.kind),
        tags: None,
        detail: item.detail.clone(),
        uri: item.uri.clone(),
        range: index.range(item.range),
        selection_range: index.range(item.selection_range),
        // The analysis item, so the follow-up request needs no conversion back.
        data: Some(serde_json::json!({
            "kind": item.kind.name(),
            "range": [item.range.start, item.range.end],
            "selection": [item.selection_range.start, item.selection_range.end],
        })),
    })
}

fn parse_call_item(item: &CallHierarchyItem) -> Result<analysis::CallItem, HandlerError> {
    let bad = || {
        HandlerError::new(
            ErrorCode::InvalidParams,
            "call hierarchy item has no valid data",
        )
    };
    let data = item.data.as_ref().ok_or_else(bad)?;
    let pair = |key: &str| -> Option<analysis::ByteRange> {
        let a = data.get(key)?.as_array()?;
        let s = u32::try_from(a.first()?.as_u64()?).ok()?;
        let e = u32::try_from(a.get(1)?.as_u64()?).ok()?;
        Some(analysis::ByteRange::new(s, e))
    };
    let kind = data
        .get("kind")
        .and_then(Value::as_str)
        .and_then(analysis::SymbolKind::from_name)
        .ok_or_else(bad)?;
    Ok(analysis::CallItem {
        name: item.name.clone(),
        kind,
        detail: item.detail.clone(),
        uri: item.uri.clone(),
        range: pair("range").ok_or_else(bad)?,
        selection_range: pair("selection").ok_or_else(bad)?,
    })
}

fn call_site_ranges(
    sites: &[analysis::ByteRange],
    uri: &Uri,
    resolver: &mut Resolver<'_>,
) -> Vec<lsp_types::Range> {
    match resolver.index(uri) {
        Some(index) => sites.iter().map(|r| index.range(*r)).collect(),
        None => Vec::new(),
    }
}
