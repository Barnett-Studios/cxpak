use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use tower_lsp::jsonrpc::Result as LspResult;
use tower_lsp::lsp_types::*;
use tower_lsp::{async_trait, Client, LanguageServer};

// Re-use the canonical SharedIndex alias from `commands::serve` so the
// LSP backend and the watcher's `process_watcher_changes` agree on the
// type at the call boundary.  The double-Arc lets long-running custom
// methods (predict, drift, securitySurface) take an O(1) snapshot, drop
// the read guard, and run against the snapshot — never blocking a
// concurrent watcher write.
type SharedIndex = crate::commands::serve::SharedIndex;
type SharedPath = Arc<std::path::PathBuf>;
type SharedDocuments = Arc<RwLock<HashMap<Url, String>>>;

pub struct CxpakLspBackend {
    pub client: Client,
    pub index: SharedIndex,
    pub path: SharedPath,
    pub documents: SharedDocuments,
    /// Set by `initialize` when the client's `rootUri` names a different tree
    /// than the one this server indexed; reported by `initialized`.
    root_mismatch: Arc<RwLock<Option<String>>>,
}

impl CxpakLspBackend {
    pub fn new(client: Client, index: SharedIndex, path: SharedPath) -> Self {
        Self {
            client,
            index,
            path,
            documents: Arc::new(RwLock::new(HashMap::new())),
            root_mismatch: Arc::new(RwLock::new(None)),
        }
    }

    fn lock_err(e: impl std::fmt::Display) -> tower_lsp::jsonrpc::Error {
        tower_lsp::jsonrpc::Error {
            code: tower_lsp::jsonrpc::ErrorCode::InternalError,
            message: format!("lock poisoned: {e}").into(),
            data: None,
        }
    }

    fn method_err(e: super::methods::LspMethodError) -> tower_lsp::jsonrpc::Error {
        use super::methods::LspMethodError;
        match e {
            LspMethodError::NotFound(m) => tower_lsp::jsonrpc::Error {
                code: tower_lsp::jsonrpc::ErrorCode::MethodNotFound,
                message: m.into(),
                data: None,
            },
            LspMethodError::Internal(m) => tower_lsp::jsonrpc::Error {
                code: tower_lsp::jsonrpc::ErrorCode::InternalError,
                message: m.into(),
                data: None,
            },
        }
    }

    // These three take no input. They still accept (and ignore) a `params`
    // argument so a client sending `params: {}` / `null` isn't rejected by
    // tower-lsp with -32602 while sibling no-arg methods (overview, apiSurface,
    // …) accept it — the custom-method surface stays uniform.
    pub async fn custom_health(
        &self,
        _params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/health", serde_json::Value::Null).await
    }

    pub async fn custom_conventions(
        &self,
        _params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/conventions", serde_json::Value::Null)
            .await
    }

    pub async fn custom_blast_radius(
        &self,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/blastRadius", params).await
    }

    pub async fn custom_dead_code(
        &self,
        _params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/deadCode", serde_json::Value::Null)
            .await
    }

    /// Take an O(1) snapshot of the index and immediately drop the read
    /// guard so the standard LSP handlers (code_lens / hover / diagnostic /
    /// symbol) and the custom-method dispatch below run lock-free against
    /// a stable snapshot.  Without this, e.g. `diagnostic` (which runs the
    /// full dead-code detector on first call per index) held the read
    /// guard for seconds and starved every concurrent watcher write.
    fn snapshot(&self) -> tower_lsp::jsonrpc::Result<Arc<crate::index::CodebaseIndex>> {
        let g = self.index.read().map_err(Self::lock_err)?;
        Ok(Arc::clone(&*g))
    }

    /// Shared dispatcher that forwards a named method + params to
    /// `methods::handle_custom_method`. Each `custom_*` wrapper calls this
    /// with a constant method name so the registration surface stays clean
    /// while every method ends up at the real implementation.
    ///
    /// Snapshot-then-release pattern: take the read lock just long enough
    /// to clone the inner `Arc<CodebaseIndex>`, drop the guard, then run
    /// the (potentially seconds-long) handler against the snapshot.  A
    /// concurrent watcher write swap-installs a new Arc; readers in flight
    /// finish against the pre-swap snapshot.  Without this, custom methods
    /// like `predict` / `drift` / `securitySurface` held the read guard
    /// for their full duration, starving every concurrent watcher write.
    async fn dispatch(
        &self,
        method: &'static str,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        let snapshot = self.snapshot()?;
        match super::methods::handle_custom_method(method, params, &snapshot, self.path.as_path()) {
            Ok(Some(v)) => Ok(v),
            Ok(None) => Ok(serde_json::Value::Null),
            Err(e) => Err(Self::method_err(e)),
        }
    }

    pub async fn custom_overview(
        &self,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/overview", params).await
    }

    pub async fn custom_trace(
        &self,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/trace", params).await
    }

    pub async fn custom_diff(
        &self,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/diff", params).await
    }

    pub async fn custom_search(
        &self,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/search", params).await
    }

    pub async fn custom_api_surface(
        &self,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/apiSurface", params).await
    }

    pub async fn custom_call_graph(
        &self,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/callGraph", params).await
    }

    pub async fn custom_graph(
        &self,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/graph", params).await
    }

    /// Deterministic iterative retrieval (search/references/expand) over
    /// cxpak's own index — read-only (cxpak 3.0.0 Task C1, ADR-0180).
    pub async fn custom_retrieval(
        &self,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/retrieval", params).await
    }

    pub async fn custom_predict(
        &self,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/predict", params).await
    }

    pub async fn custom_drift(
        &self,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/drift", params).await
    }

    pub async fn custom_security_surface(
        &self,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/securitySurface", params).await
    }

    pub async fn custom_data_flow(
        &self,
        params: serde_json::Value,
    ) -> tower_lsp::jsonrpc::Result<serde_json::Value> {
        self.dispatch("cxpak/dataFlow", params).await
    }
}

#[async_trait]
impl LanguageServer for CxpakLspBackend {
    /// The client's `rootUri` is READ but does not win.
    ///
    /// The index is built from the CLI path before the handshake happens, so
    /// re-anchoring on a `rootUri` that names a different tree would serve one
    /// project's analysis under another project's URIs — which is exactly the
    /// defect #76 reports, reintroduced from the other end. The CLI path stays
    /// authoritative and a disagreement is reported instead of absorbed, so an
    /// editor that spawned the server from the wrong directory sees why its
    /// answers look foreign rather than trusting them. ADR-0209.
    async fn initialize(&self, params: InitializeParams) -> LspResult<InitializeResult> {
        #[allow(deprecated)]
        let client_root = params
            .workspace_folders
            .as_ref()
            .and_then(|f| f.first())
            .map(|f| f.uri.clone())
            .or(params.root_uri);
        if let Some(url) = client_root {
            let differs = url
                .to_file_path()
                .ok()
                .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
                .is_none_or(|p| p != *self.path.as_path());
            if differs {
                if let Ok(mut slot) = self.root_mismatch.write() {
                    *slot = Some(format!(
                        "cxpak: the client's workspace root {url} is not the tree this server                          indexed ({}). Every answer describes the indexed tree; restart the                          server with that path to analyse the client's.",
                        self.path.display()
                    ));
                }
            }
        }
        Ok(InitializeResult {
            capabilities: ServerCapabilities {
                text_document_sync: Some(TextDocumentSyncCapability::Kind(
                    TextDocumentSyncKind::FULL,
                )),
                code_lens_provider: Some(CodeLensOptions {
                    resolve_provider: Some(false),
                }),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                workspace_symbol_provider: Some(OneOf::Left(true)),
                diagnostic_provider: Some(DiagnosticServerCapabilities::Options(
                    DiagnosticOptions {
                        inter_file_dependencies: true,
                        workspace_diagnostics: true,
                        ..Default::default()
                    },
                )),
                ..Default::default()
            },
            ..Default::default()
        })
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        if let Ok(mut docs) = self.documents.write() {
            docs.insert(params.text_document.uri, params.text_document.text);
        }
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        if let (Ok(mut docs), Some(change)) = (
            self.documents.write(),
            params.content_changes.into_iter().last(),
        ) {
            // Full-document sync: last change carries the complete new content.
            docs.insert(params.text_document.uri, change.text);
        }
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        if let Ok(mut docs) = self.documents.write() {
            docs.remove(&params.text_document.uri);
        }
    }

    async fn initialized(&self, _params: InitializedParams) {
        self.client
            .log_message(
                MessageType::INFO,
                format!("cxpak LSP initialized for {}", self.path.display()),
            )
            .await;

        // Emitted here rather than from `initialize`: the spec does not promise
        // a client is listening for notifications before the handshake ends.
        let mismatch = self.root_mismatch.read().ok().and_then(|g| g.clone());
        if let Some(msg) = mismatch {
            self.client.log_message(MessageType::WARNING, msg).await;
        }

        let path = Arc::clone(&self.path);
        let index = Arc::clone(&self.index);
        let client = self.client.clone();
        tokio::spawn(async move {
            let watcher_or_err: Result<_, String> = crate::daemon::watcher::FileWatcher::new(&path)
                .map_err(|e| format!("cxpak: watcher failed: {e}"));
            let watcher = match watcher_or_err {
                Ok(w) => w,
                Err(msg) => {
                    client.log_message(MessageType::WARNING, msg).await;
                    return;
                }
            };
            loop {
                if let Some(first) = watcher.recv_timeout(std::time::Duration::from_secs(1)) {
                    let mut changes = vec![first];
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    changes.extend(watcher.drain());
                    crate::commands::serve::process_watcher_changes(&changes, &path, &index);
                    client
                        .log_message(
                            MessageType::INFO,
                            format!("cxpak: re-indexed {} changed files", changes.len()),
                        )
                        .await;
                }
            }
        });
    }

    async fn shutdown(&self) -> LspResult<()> {
        Ok(())
    }

    async fn code_lens(&self, params: CodeLensParams) -> LspResult<Option<Vec<CodeLens>>> {
        let uri = params.text_document.uri.to_string();
        let idx = self.snapshot()?;
        let lenses = super::methods::code_lens_for_file(&uri, &idx, &self.path);
        Ok(if lenses.is_empty() {
            None
        } else {
            Some(lenses)
        })
    }

    async fn hover(&self, params: HoverParams) -> LspResult<Option<Hover>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let position = params.text_document_position_params.position;
        let line_idx = position.line as usize;
        let char_idx = position.character as usize;

        let path = uri.to_file_path().ok();

        // Judged before any content source, because an open buffer need not be on disk.
        if let Some(path) = &path {
            let credentials = crate::scanner::build_credential_matcher(&self.path)
                .map_err(|_| tower_lsp::jsonrpc::Error::internal_error())?;
            if crate::scanner::is_credential_match(&credentials, path) {
                return Ok(None);
            }
        }

        let index = self.snapshot()?;

        // Locate the file via the shared path-bounded resolver so a URI like
        // `file:///.../my_src/main.rs` does NOT falsely match an indexed
        // `src/main.rs` from a different crate in the same workspace.
        let file = super::methods::find_indexed_file(uri.as_str(), &index, &self.path);

        // Prefer the in-memory document (most recent editor state) over the indexed
        // content, falling back to disk when the URI is not open in the editor.
        let in_memory = self
            .documents
            .read()
            .ok()
            .and_then(|docs| docs.get(uri).cloned());

        let content: String = if let Some(text) = in_memory {
            text
        } else {
            match file {
                Some(f) => f.content.clone(),
                None => {
                    // Not indexed: read it from disk only if a scan would list it.
                    let on_disk = path
                        .and_then(|p| {
                            crate::scanner::Scanner::new(&self.path)
                                .ok()?
                                .scannable_path(&p)
                        })
                        .and_then(|p| std::fs::read_to_string(p).ok());
                    match on_disk {
                        Some(c) => c,
                        None => return Ok(None),
                    }
                }
            }
        };

        let word = super::methods::extract_word_at(&content, line_idx, char_idx);
        if word.is_empty() {
            return Ok(None);
        }

        Ok(super::methods::hover_for_symbol(&word, &index))
    }

    async fn diagnostic(
        &self,
        params: DocumentDiagnosticParams,
    ) -> LspResult<DocumentDiagnosticReportResult> {
        let uri = params.text_document.uri.to_string();
        let idx = self.snapshot()?;
        let diags = super::methods::diagnostics_for_file(&uri, &idx, &self.path);
        Ok(DocumentDiagnosticReportResult::Report(
            DocumentDiagnosticReport::Full(RelatedFullDocumentDiagnosticReport {
                related_documents: None,
                full_document_diagnostic_report: FullDocumentDiagnosticReport {
                    result_id: None,
                    items: diags,
                },
            }),
        ))
    }

    /// `initialize` advertises `diagnosticProvider.workspaceDiagnostics:
    /// true` (#115), so this must answer rather than fall through to
    /// tower-lsp's default `Err(Error::method_not_found())`. It delegates
    /// to the same `diagnostics_for_file` logic backing `textDocument/
    /// diagnostic` (the `diagnostic` method above), run once per document
    /// this server knows about — the open-document set tracked in
    /// `self.documents` by `did_open`/`did_change`/`did_close`.
    ///
    /// Clone the URI list and release the lock before running diagnostics
    /// (snapshot-then-release, matching `snapshot()` above): a workspace
    /// pull over many documents must not hold `self.documents` for its
    /// full duration and starve a concurrent `did_change`.
    async fn workspace_diagnostic(
        &self,
        _params: WorkspaceDiagnosticParams,
    ) -> LspResult<WorkspaceDiagnosticReportResult> {
        let uris: Vec<Url> = {
            let docs = self.documents.read().map_err(Self::lock_err)?;
            docs.keys().cloned().collect()
        };
        let idx = self.snapshot()?;
        let items = uris
            .into_iter()
            .map(|uri| {
                let diags = super::methods::diagnostics_for_file(uri.as_str(), &idx, &self.path);
                WorkspaceDocumentDiagnosticReport::Full(WorkspaceFullDocumentDiagnosticReport {
                    uri,
                    version: None,
                    full_document_diagnostic_report: FullDocumentDiagnosticReport {
                        result_id: None,
                        items: diags,
                    },
                })
            })
            .collect();
        Ok(WorkspaceDiagnosticReportResult::Report(
            WorkspaceDiagnosticReport { items },
        ))
    }

    #[allow(deprecated)]
    async fn symbol(
        &self,
        params: WorkspaceSymbolParams,
    ) -> LspResult<Option<Vec<SymbolInformation>>> {
        let idx = self.snapshot()?;
        let symbols = super::methods::workspace_symbols(&params.query, &idx, &self.path);
        Ok(if symbols.is_empty() {
            None
        } else {
            Some(symbols)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_struct_fields_are_accessible() {
        // CxpakLspBackend requires a real tower_lsp::Client which cannot be
        // constructed outside of LspService::new. This test verifies the struct
        // and type aliases compile correctly.
        fn _assert_types() {
            let _: fn(Client, SharedIndex, SharedPath) -> CxpakLspBackend = CxpakLspBackend::new;
        }
    }
}
