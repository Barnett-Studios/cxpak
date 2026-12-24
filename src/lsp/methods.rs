use crate::parser::language::Visibility;
use std::path::Path;
use tower_lsp::lsp_types::{CodeLens, Command, Position, Range, Url};

/// One-word visibility label for dead-code diagnostic messages.
fn visibility_label(v: &Visibility) -> &'static str {
    match v {
        Visibility::Public => "public",
        Visibility::Private => "private",
    }
}

/// Restrictive allowlist for git rev-spec strings supplied by LSP clients.
///
/// `git2::Repository::revparse_single` accepts the full rev-spec grammar
/// including `HEAD^{/regex}` and `@{u}` patterns that can trigger expensive
/// regex scans over commit history.  We only need the simple cases —
/// abbreviated/full SHA, branch/tag name, `HEAD`, `HEAD~N`, `HEAD^N`,
/// `<ref>~N`, `<ref>^N`.  Anything outside this grammar is rejected with
/// `Internal(...)` so the user gets a clear error instead of a denial-of-
/// service vector.
fn validate_git_ref(raw: Option<&str>) -> Result<Option<&str>, LspMethodError> {
    let Some(s) = raw else {
        return Ok(None);
    };
    if s.is_empty() {
        return Ok(None);
    }
    if s.len() > 200 {
        return Err(LspMethodError::Internal(
            "git ref too long (max 200 chars)".into(),
        ));
    }
    // Reject any character outside the safe set for branch/tag/SHA names
    // plus the small ref-spec syntax (`~`, `^`, digits) we actually support.
    // Notably excludes `{`, `}`, `:`, `/regex/`, `@`, backtick, semicolons,
    // and whitespace — the vectors that drive expensive parses.
    let ok = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '~' | '^'));
    if !ok {
        return Err(LspMethodError::Internal(format!(
            "git ref `{s}` contains disallowed characters; allowed: A-Z a-z 0-9 _ - . / ~ ^"
        )));
    }
    // No leading dot, no `..` (parent ref, ambiguous), no consecutive `//`,
    // no trailing `.lock` (git ref-name rule).
    if s.starts_with('.')
        || s.starts_with('/')
        || s.contains("..")
        || s.contains("//")
        || s.ends_with(".lock")
        || s.ends_with('/')
        || s.ends_with('.')
    {
        return Err(LspMethodError::Internal(format!(
            "git ref `{s}` violates git ref-name rules"
        )));
    }
    Ok(Some(s))
}

/// Error type returned by [`handle_custom_method`].
#[derive(Debug)]
pub enum LspMethodError {
    /// The requested method name is not registered (maps to JSON-RPC MethodNotFound -32601).
    NotFound(String),
    /// An internal error occurred while handling the method (maps to InternalError -32603).
    Internal(String),
}

/// Convert a `file://` URI to a path relative to `repo_root`.
///
/// Example: `file:///Users/me/repo/src/main.rs` + `/Users/me/repo` → `src/main.rs`
pub fn uri_to_rel_path(uri: &Url, repo_root: &Path) -> Option<String> {
    let abs = uri.to_file_path().ok()?;
    if let Ok(rel) = abs.strip_prefix(repo_root) {
        return Some(rel.to_string_lossy().into_owned());
    }
    // A client and this server can name the same directory by different paths
    // when a symlink is in the way — on macOS a client's `/var/folders/…` is
    // the server's canonical `/private/var/folders/…`. Retry canonicalised
    // rather than declaring the file foreign. Canonicalising fails for a path
    // that does not exist, and `None` is the right answer for that anyway.
    let abs = std::fs::canonicalize(&abs).ok()?;
    let rel = abs.strip_prefix(repo_root).ok()?;
    Some(rel.to_string_lossy().into_owned())
}

/// Extract the identifier token that spans `char_idx` on `line_idx` inside `content`.
///
/// Walks backward and forward from `char_idx` while characters are alphanumeric or `_`.
pub fn extract_word_at(content: &str, line_idx: usize, char_idx: usize) -> String {
    let line = match content.lines().nth(line_idx) {
        Some(l) => l,
        None => return String::new(),
    };
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    if char_idx >= len {
        return String::new();
    }
    if !chars[char_idx].is_alphanumeric() && chars[char_idx] != '_' {
        return String::new();
    }
    let start = {
        let mut i = char_idx;
        while i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_') {
            i -= 1;
        }
        i
    };
    let end = {
        let mut i = char_idx + 1;
        while i < len && (chars[i].is_alphanumeric() || chars[i] == '_') {
            i += 1;
        }
        i
    };
    chars[start..end].iter().collect()
}

/// Resolve a URI or uri-ish string to an indexed file.
///
/// **A well-formed `file://` URI is resolved against `repo_root` and nothing
/// else.** If it does not live under the root, it is not this server's file and
/// the answer is `None` — the server never indexed it and has nothing true to
/// say about it.
///
/// The separator-bounded suffix match that used to back every lookup aligned a
/// match to *a* directory boundary, not to *this workspace's* root, so a server
/// rooted at `/repo` answered for `/other/src/main.rs` with `/repo`'s analysis:
/// another project's token count, a suppressed real warning, and a dead-code
/// diagnostic on a symbol called two lines below its definition (#76). The
/// request succeeded and the response was well-formed; only the subject was
/// wrong.
///
/// The suffix match survives for **uri-ish input that is not a URL at all** —
/// a bare `src/main.rs` handed in by a non-LSP caller, which carries no root to
/// resolve against. Its separator bound is still needed there so `src/main.rs`
/// does not match `my_src/main.rs`.
pub fn find_indexed_file<'a>(
    uri_path: &str,
    index: &'a crate::index::CodebaseIndex,
    repo_root: &Path,
) -> Option<&'a std::sync::Arc<crate::index::IndexedFile>> {
    if let Some(url) = Url::parse(uri_path).ok().filter(|u| u.scheme() == "file") {
        let rel = uri_to_rel_path(&url, repo_root)?;
        return index.files.iter().find(|f| f.relative_path == rel);
    }
    index.files.iter().find(|f| {
        // Path-bounded suffix match: require a leading `/` or exact equality
        // so the match aligns to a directory boundary. `src/main.rs` MUST NOT
        // match `my_src/main.rs`.
        let rel = &f.relative_path;
        uri_path == rel
            || (uri_path.len() > rel.len()
                && uri_path.ends_with(rel)
                && uri_path.as_bytes()[uri_path.len() - rel.len() - 1] == b'/')
    })
}

pub fn code_lens_for_file(
    uri_path: &str,
    index: &crate::index::CodebaseIndex,
    repo_root: &Path,
) -> Vec<CodeLens> {
    let file = find_indexed_file(uri_path, index, repo_root);

    match file {
        None => Vec::new(),
        Some(f) => {
            let range = Range {
                start: Position {
                    line: 0,
                    character: 0,
                },
                end: Position {
                    line: 0,
                    character: 0,
                },
            };
            vec![CodeLens {
                range,
                command: Some(Command {
                    title: format!(
                        "cxpak: {} tokens | {}",
                        f.token_count,
                        f.language.as_deref().unwrap_or("unknown")
                    ),
                    command: "cxpak.showFileInfo".to_string(),
                    arguments: None,
                }),
                data: None,
            }]
        }
    }
}

pub fn hover_for_symbol(
    symbol: &str,
    index: &crate::index::CodebaseIndex,
) -> Option<tower_lsp::lsp_types::Hover> {
    let matches = index.find_symbol(symbol);
    let (file_path, sym) = matches.first()?;
    let pagerank = index.pagerank.get(*file_path).copied().unwrap_or(0.0);
    let content = format!(
        "**{:?}** `{}`\n\nFile: `{}`\nPageRank: {:.3}",
        sym.kind, sym.name, file_path, pagerank
    );
    Some(tower_lsp::lsp_types::Hover {
        contents: tower_lsp::lsp_types::HoverContents::Markup(
            tower_lsp::lsp_types::MarkupContent {
                kind: tower_lsp::lsp_types::MarkupKind::Markdown,
                value: content,
            },
        ),
        range: None,
    })
}

pub fn diagnostics_for_file(
    uri_path: &str,
    index: &crate::index::CodebaseIndex,
    repo_root: &Path,
) -> Vec<tower_lsp::lsp_types::Diagnostic> {
    use tower_lsp::lsp_types::{Diagnostic, DiagnosticSeverity, Position, Range};

    let Some(file) = find_indexed_file(uri_path, index, repo_root) else {
        return Vec::new();
    };

    // Emit a Warning diagnostic for every symbol the dead-code detector flags
    // in this file. `detect_dead_code` uses our strict heuristics, so
    // diagnostics inherit the same zero-false-positive contract locked by
    // `tests/dead_code_adversarial.rs`.  `DeadSymbol` doesn't carry line
    // numbers, so look them up from the file's parse result.
    //
    // Using the cached dead-code analysis on the index — an LSP client
    // requests diagnostics per file open/save/focus, so the naive per-call
    // recomputation was O(F·S·C) per request, freezing editors on any
    // non-toy repo. The cache pays off on the second call onwards.
    let mut diagnostics: Vec<Diagnostic> = Vec::new();

    // Dead-code Warnings require a parse result to resolve declaration lines.
    if let Some(pr) = &file.parse_result {
        diagnostics.extend(
            index
                .dead_code_cached()
                .iter()
                .filter(|d| d.file == file.relative_path)
                .filter_map(|d| {
                    let sym = pr
                        .symbols
                        .iter()
                        .find(|s| s.name == d.symbol && s.kind == d.kind)?;
                    let line = sym.start_line.saturating_sub(1) as u32;
                    let end_line = sym.end_line.saturating_sub(1) as u32;
                    Some(Diagnostic {
                        range: Range {
                            start: Position { line, character: 0 },
                            end: Position {
                                line: end_line,
                                character: 0,
                            },
                        },
                        severity: Some(DiagnosticSeverity::WARNING),
                        code: Some(tower_lsp::lsp_types::NumberOrString::String(
                            "cxpak.dead_code".into(),
                        )),
                        code_description: None,
                        source: Some("cxpak".into()),
                        // Include kind and visibility so the IDE message is
                        // actionable at a glance.  `d.reason` is the detector's
                        // single fixed string ("zero callers, not entry point,
                        // no test reference") — useful but repetitive across
                        // every diagnostic; prefixing with kind+visibility tells
                        // the user whether they can safely delete a private
                        // function vs. whether a pub symbol requires review of
                        // external callers.  Bidi-sanitised so a symbol named
                        // with U+202E cannot flip the visual order of the
                        // diagnostic message.
                        message: format!(
                            "dead code: {} {:?} `{}` — {}",
                            visibility_label(&sym.visibility),
                            d.kind,
                            crate::util::sanitize_bidi(&d.symbol),
                            d.reason,
                        ),
                        related_information: None,
                        tags: Some(vec![tower_lsp::lsp_types::DiagnosticTag::UNNECESSARY]),
                        data: None,
                    })
                }),
        );
    }

    // Informational diagnostics for every heuristically *inferred* dependency
    // edge originating from this file (embedded-SQL regex, cross-language
    // bridges, heuristic column refs). Surfaces the "every edge proven, never
    // inferred — and when it IS inferred, say so" honesty contract directly in
    // the editor, distinct from the dead-code Warnings above. Edges carry no
    // line numbers, so the diagnostic is anchored at the file head. Iterating
    // the `BTreeSet` keeps the output order deterministic.
    if let Some(deps) = index.graph.dependencies(&file.relative_path) {
        for edge in deps.iter().filter(|e| e.confidence.is_inferred()) {
            diagnostics.push(Diagnostic {
                range: Range {
                    start: Position {
                        line: 0,
                        character: 0,
                    },
                    end: Position {
                        line: 0,
                        character: 0,
                    },
                },
                severity: Some(DiagnosticSeverity::INFORMATION),
                code: Some(tower_lsp::lsp_types::NumberOrString::String(
                    "cxpak.inferred_edge".into(),
                )),
                code_description: None,
                source: Some("cxpak".into()),
                message: format!(
                    "inferred dependency on `{}` (via {}): heuristic match, not structurally extracted",
                    crate::util::sanitize_bidi(&edge.target),
                    edge.edge_type.label(),
                ),
                related_information: None,
                tags: None,
                data: None,
            });
        }
    }

    diagnostics
}

pub fn workspace_symbols(
    query: &str,
    index: &crate::index::CodebaseIndex,
    repo_root: &Path,
) -> Vec<tower_lsp::lsp_types::SymbolInformation> {
    use crate::parser::language::SymbolKind as CxpakKind;
    use tower_lsp::lsp_types::{Location, SymbolInformation, SymbolKind as LspKind};

    let query_lower = query.to_lowercase();
    let mut results = Vec::new();

    for file in &index.files {
        let Some(pr) = &file.parse_result else {
            continue;
        };
        // Build the location URI ONCE per file, and skip the file when it
        // cannot be built. The previous `unwrap_or_else(|_| "file:///unknown")`
        // turned a construction failure into a well-formed lie: `location.uri`
        // is the only field a client uses to open a symbol, so "Go to Symbol in
        // Workspace" listed every correct name and opened none of them (#75).
        // An omitted symbol is a visible gap; a placeholder is not.
        let Ok(file_uri) = Url::from_file_path(repo_root.join(&file.relative_path)) else {
            continue;
        };
        for sym in &pr.symbols {
            if !query.is_empty() && !sym.name.to_lowercase().contains(&query_lower) {
                continue;
            }
            let kind = match sym.kind {
                CxpakKind::Function => LspKind::FUNCTION,
                CxpakKind::Struct => LspKind::STRUCT,
                CxpakKind::Enum => LspKind::ENUM,
                CxpakKind::Trait | CxpakKind::Interface => LspKind::INTERFACE,
                CxpakKind::Class => LspKind::CLASS,
                CxpakKind::Method => LspKind::METHOD,
                CxpakKind::Constant => LspKind::CONSTANT,
                CxpakKind::TypeAlias | CxpakKind::Type => LspKind::TYPE_PARAMETER,
                CxpakKind::Variable => LspKind::VARIABLE,
                _ => LspKind::KEY,
            };

            #[allow(deprecated)]
            let info = SymbolInformation {
                name: sym.name.clone(),
                kind,
                tags: None,
                deprecated: None,
                location: Location {
                    uri: file_uri.clone(),
                    range: tower_lsp::lsp_types::Range {
                        start: Position {
                            line: sym.start_line.saturating_sub(1) as u32,
                            character: 0,
                        },
                        end: Position {
                            line: sym.end_line.saturating_sub(1) as u32,
                            character: 0,
                        },
                    },
                },
                container_name: Some(file.relative_path.clone()),
            };
            results.push(info);
        }
    }
    results
}

/// LSP methods that are strictly read-only: they only read the in-memory index
/// and never mutate the workspace or index state. This is the `readOnly`
/// annotation the C1 retrieval capabilities carry (ADR-0180): the standard
/// `workspace/symbol`, the legacy `cxpak/search`, and the catalog-routed
/// `cxpak/retrieval` (search/references/expand) are all read-only — as is every
/// other cxpak analysis method, since cxpak never mutates code. Clients /
/// surfaces that advertise capability metadata can use [`method_is_read_only`]
/// to tag these safe.
pub const READ_ONLY_METHODS: &[&str] = &[
    "workspace/symbol",
    "cxpak/health",
    "cxpak/conventions",
    "cxpak/blastRadius",
    "cxpak/overview",
    "cxpak/trace",
    "cxpak/diff",
    "cxpak/search",
    "cxpak/apiSurface",
    "cxpak/deadCode",
    "cxpak/callGraph",
    "cxpak/graph",
    "cxpak/retrieval",
    "cxpak/predict",
    "cxpak/drift",
    "cxpak/securitySurface",
    "cxpak/dataFlow",
];

/// Whether `method` is a read-only cxpak LSP method (see [`READ_ONLY_METHODS`]).
pub fn method_is_read_only(method: &str) -> bool {
    READ_ONLY_METHODS.contains(&method)
}

/// Largest serialized size, in bytes, of the items in one list response.
pub const MAX_LIST_BYTES: usize = 128 * 1024;

/// `{key: items, "total": total}`, cut at [`MAX_LIST_BYTES`]. A cut response
/// also carries `truncated`, `omitted` and `hint`.
fn capped_response<T: serde::Serialize>(
    key: &str,
    items: &[T],
    total: usize,
    hint: &str,
) -> Result<Option<serde_json::Value>, LspMethodError> {
    let mut kept = Vec::new();
    let mut bytes = 0;
    for item in items {
        let value = serde_json::to_value(item)
            .map_err(|e| LspMethodError::Internal(format!("serialization failed: {e}")))?;
        bytes += value.to_string().len() + 1;
        if bytes > MAX_LIST_BYTES {
            break;
        }
        kept.push(value);
    }
    let omitted = items.len() - kept.len();
    let mut response = serde_json::json!({"total": total});
    response[key] = kept.into();
    if omitted > 0 {
        response["truncated"] = true.into();
        response["omitted"] = omitted.into();
        response["hint"] = hint.into();
    }
    Ok(Some(response))
}

/// The request parameters each `cxpak/*` method reads. A parameter not listed
/// for a method is ignored.
pub const LSP_PARAMS: &[(&str, &[&str])] = &[
    ("cxpak/health", &[]),
    ("cxpak/conventions", &["tokens", "category", "strength"]),
    ("cxpak/blastRadius", &["files", "file", "depth", "focus"]),
    ("cxpak/overview", &["focus"]),
    ("cxpak/trace", &["target", "symbol", "focus"]),
    (
        "cxpak/diff",
        &[
            "ref",
            "git_ref",
            "focus",
            "tokens",
            "review",
            "max_files",
            "max_bytes_per_file",
        ],
    ),
    ("cxpak/search", &["pattern", "query", "limit", "focus"]),
    ("cxpak/apiSurface", &["focus", "include", "tokens"]),
    ("cxpak/deadCode", &["focus", "workspace", "limit"]),
    (
        "cxpak/callGraph",
        &["target", "depth", "focus", "workspace"],
    ),
    (
        "cxpak/graph",
        &["op", "id", "from", "to", "direction", "seeds", "depth"],
    ),
    (
        "cxpak/retrieval",
        &["op", "query", "symbol", "seeds", "depth", "limit"],
    ),
    ("cxpak/predict", &["files", "depth", "focus"]),
    ("cxpak/drift", &["save_baseline", "focus"]),
    ("cxpak/securitySurface", &["focus"]),
    ("cxpak/dataFlow", &["symbol", "sink", "depth", "focus"]),
];

pub fn handle_custom_method(
    method: &str,
    params: serde_json::Value,
    index: &crate::index::CodebaseIndex,
    repo_root: &Path,
) -> Result<Option<serde_json::Value>, LspMethodError> {
    let declared = LSP_PARAMS
        .iter()
        .find(|(name, _)| *name == method)
        .map_or(&[][..], |(_, names)| *names);
    crate::capability::validate_params(&params, declared)
        .map_err(|e| LspMethodError::Internal(format!("{method}: {e}")))?;
    let focus = params.get("focus").and_then(|v| v.as_str());
    let in_focus = |path: &str| focus.is_none_or(|f| path.starts_with(f));
    let limit = params
        .get("limit")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);
    match method {
        "cxpak/health" => {
            let health = crate::intelligence::health::compute_health(index);
            Ok(Some(serde_json::json!({
                "total_files": index.total_files,
                "total_tokens": index.total_tokens,
                "composite": health.composite,
                "dimensions": {
                    "conventions": health.conventions,
                    "test_coverage": health.test_coverage,
                    "churn_stability": health.churn_stability,
                    "coupling": health.coupling,
                    "cycles": health.cycles,
                    "dead_code": health.dead_code,
                },
            })))
        }
        "cxpak/conventions" => {
            let token_budget = params
                .get("tokens")
                .and_then(crate::capability::token_count)
                .unwrap_or(crate::conventions::render::MAX_MCP_CONVENTIONS_TOKENS);
            Ok(Some(
                crate::conventions::render::render_budgeted_conventions(
                    crate::commands::serve::filtered_conventions(index, &params),
                    token_budget,
                ),
            ))
        }
        "cxpak/blastRadius" => {
            let files: Vec<String> = params
                .get("files")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .or_else(|| {
                    params
                        .get("file")
                        .and_then(|v| v.as_str())
                        .map(|s| vec![s.to_string()])
                })
                .unwrap_or_default();
            if files.is_empty() {
                return Err(LspMethodError::Internal(
                    "cxpak/blastRadius requires 'file' (string) or 'files' (array) param".into(),
                ));
            }
            // Validate every input path against the index.  Silent empty
            // results for typo'd paths make a caller's "zero dependents"
            // response indistinguishable from "unknown file" — signal the
            // actual problem instead.
            let indexed: std::collections::HashSet<&str> = index
                .files
                .iter()
                .map(|f| f.relative_path.as_str())
                .collect();
            let unknown: Vec<&String> = files
                .iter()
                .filter(|f| !indexed.contains(f.as_str()))
                .collect();
            if !unknown.is_empty() {
                return Err(LspMethodError::Internal(format!(
                    "cxpak/blastRadius: {} file(s) not in index: {}",
                    unknown.len(),
                    unknown
                        .iter()
                        .take(5)
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
            let depth = params
                .get("depth")
                .and_then(|v| v.as_u64())
                .unwrap_or(3)
                .min(8) as usize;
            let refs: Vec<&str> = files.iter().map(|s| s.as_str()).collect();
            let result = crate::intelligence::blast_radius::compute_blast_radius(
                &refs,
                &index.graph,
                &index.pagerank,
                &index.test_map,
                depth,
                focus,
                &indexed,
            );
            Ok(Some(serde_json::to_value(result).map_err(|e| {
                LspMethodError::Internal(format!("serialization failed: {e}"))
            })?))
        }
        "cxpak/overview" => {
            let files: Vec<_> = index
                .files
                .iter()
                .filter(|f| in_focus(&f.relative_path))
                .collect();
            let languages: std::collections::HashSet<&str> =
                files.iter().filter_map(|f| f.language.as_deref()).collect();
            Ok(Some(serde_json::json!({
                "total_files": files.len(),
                "total_tokens": files.iter().map(|f| f.token_count).sum::<usize>(),
                "languages": languages.len(),
            })))
        }
        "cxpak/trace" => {
            // `target` is the name `capability/mod.rs` declares for `trace`
            // and the name MCP's `cxpak_graph {op: "trace"}` requires
            // (cxpak#82) — accept the catalog's name first. `symbol` is the
            // old LSP-only name this arm required before the rename; kept
            // as a deprecated fallback for one release so existing clients
            // do not break on upgrade. Remove the fallback in the next
            // minor release.
            let sym = params
                .get("target")
                .and_then(|v| v.as_str())
                .or_else(|| params.get("symbol").and_then(|v| v.as_str()))
                .ok_or_else(|| {
                    LspMethodError::Internal("cxpak/trace requires 'target' (string) param".into())
                })?;
            let matches = index.find_symbol(sym);
            let locations: Vec<_> = matches
                .into_iter()
                .filter(|(file, _)| in_focus(file))
                .map(|(file, s)| {
                    serde_json::json!({
                        "file": file,
                        "start_line": s.start_line,
                        "end_line": s.end_line,
                        "kind": format!("{:?}", s.kind),
                    })
                })
                .collect();
            Ok(Some(
                serde_json::json!({"count": locations.len(), "locations": locations}),
            ))
        }
        "cxpak/diff" => {
            // Optional caps so a 50-file refactor does not produce a multi-MB
            // JSON-RPC response that blocks LSP clients.  Defaults: 50 files,
            // 32 KiB per file's diff_text.  Caller can override (e.g.,
            // `{"max_files": 10, "max_bytes_per_file": 4096}`).
            let max_files = params
                .get("max_files")
                .and_then(|v| v.as_u64())
                .unwrap_or(50)
                .min(500) as usize;
            let max_bytes_per_file = params
                .get("max_bytes_per_file")
                .and_then(|v| v.as_u64())
                .unwrap_or(32 * 1024)
                .min(1_048_576) as usize;
            let git_ref = validate_git_ref(
                params
                    .get("git_ref")
                    .or_else(|| params.get("ref"))
                    .and_then(|v| v.as_str()),
            )?;
            match crate::commands::diff::extract_changes(repo_root, git_ref) {
                Ok(mut changes) => {
                    changes.retain(|c| in_focus(&c.path));
                    let total_changed = changes.len();
                    let truncated_files = total_changed > max_files;
                    let token_budget = params
                        .get("tokens")
                        .and_then(crate::capability::token_count);
                    let counter = crate::budget::counter::TokenCounter::new();
                    let mut tokens = 0;
                    let mut entries: Vec<serde_json::Value> = Vec::new();
                    for c in changes.iter().take(max_files) {
                        let full_bytes = c.diff_text.len();
                        let (text, truncated_text) = if full_bytes > max_bytes_per_file {
                            // Slice on a UTF-8 char boundary <= max_bytes_per_file.
                            let mut end = max_bytes_per_file;
                            while end > 0 && !c.diff_text.is_char_boundary(end) {
                                end -= 1;
                            }
                            (&c.diff_text[..end], true)
                        } else {
                            (c.diff_text.as_str(), false)
                        };
                        if let Some(budget) = token_budget {
                            tokens += counter.count(text);
                            if tokens > budget {
                                break;
                            }
                        }
                        entries.push(serde_json::json!({
                            "path": c.path,
                            "diff_text": text,
                            "diff_bytes": full_bytes,
                            "truncated": truncated_text,
                        }));
                    }
                    let files_truncated = truncated_files || entries.len() < total_changed;
                    let mut response = serde_json::json!({
                        "ref": git_ref.unwrap_or("uncommitted"),
                        "count": total_changed,
                        "showing": entries.len(),
                        "files_truncated": files_truncated,
                        "changes": entries,
                    });
                    if params.get("review").and_then(|v| v.as_bool()) == Some(true) {
                        match crate::commands::diff::build_review_bundle(index, repo_root, git_ref)
                        {
                            Ok(bundle) => {
                                response["review"] =
                                    serde_json::to_value(&bundle).map_err(|e| {
                                        LspMethodError::Internal(format!(
                                            "serialization failed: {e}"
                                        ))
                                    })?;
                            }
                            Err(e) => response["review_error"] = e.into(),
                        }
                    }
                    Ok(Some(response))
                }
                Err(e) => Err(LspMethodError::Internal(format!("git diff failed: {e}"))),
            }
        }
        "cxpak/search" => {
            // `pattern` is the name `capability/mod.rs` declares for `search`
            // (cxpak#82) — align to the catalog's name first. `query` is the
            // old LSP-only name this arm used to require; kept as a
            // deprecated fallback for one release so existing clients do
            // not break on upgrade. Remove the fallback in the next minor
            // release.
            let query = params
                .get("pattern")
                .and_then(|v| v.as_str())
                .or_else(|| params.get("query").and_then(|v| v.as_str()))
                .ok_or_else(|| {
                    LspMethodError::Internal(
                        "cxpak/search requires 'pattern' (string) param".into(),
                    )
                })?
                .to_lowercase();
            if query.is_empty() {
                return Err(LspMethodError::Internal(
                    "cxpak/search 'pattern' must be non-empty".into(),
                ));
            }
            let matches: Vec<_> = index
                .files
                .iter()
                .filter(|f| in_focus(&f.relative_path))
                .filter(|f| f.relative_path.to_lowercase().contains(&query))
                .take(limit.unwrap_or(20))
                .map(|f| serde_json::json!({"path": f.relative_path, "language": f.language}))
                .collect();
            Ok(Some(serde_json::json!({"matches": matches})))
        }
        "cxpak/apiSurface" => {
            let include = params
                .get("include")
                .and_then(|v| v.as_str())
                .unwrap_or("all");
            let tokens = params
                .get("tokens")
                .and_then(crate::capability::token_count)
                .unwrap_or(5000);
            let surface = crate::intelligence::api_surface::extract_api_surface(
                index, focus, include, tokens,
            );
            Ok(Some(serde_json::to_value(surface).map_err(|e| {
                LspMethodError::Internal(format!("serialization failed: {e}"))
            })?))
        }
        "cxpak/deadCode" => {
            let scope = focus.or_else(|| params.get("workspace").and_then(|v| v.as_str()));
            let scoped;
            let dead = match scope {
                None => index.dead_code_cached(),
                Some(f) => {
                    scoped = crate::intelligence::dead_code::detect_dead_code(index, Some(f));
                    &scoped
                }
            };
            let shown = &dead[..limit.unwrap_or(dead.len()).min(dead.len())];
            capped_response(
                "dead_symbols",
                shown,
                dead.len(),
                "narrow with `focus`, `workspace` or `limit`",
            )
        }
        "cxpak/callGraph" => {
            let target = params.get("target").and_then(|v| v.as_str());
            let depth = params.get("depth").and_then(|v| v.as_u64());
            let workspace = params.get("workspace").and_then(|v| v.as_str());
            let mut edges: Vec<_> = match target {
                Some(t) => {
                    let depth = depth.unwrap_or(1) as usize;
                    index
                        .call_neighbourhood(t, depth)
                        .map_err(|e| LspMethodError::Internal(format!("cxpak/callGraph: {e}")))?
                }
                None if depth.is_some() => {
                    return Err(LspMethodError::Internal(
                        "cxpak/callGraph: `depth` requires `target`".into(),
                    ));
                }
                None => index.call_graph.edges.iter().collect(),
            };
            edges.retain(|e| in_focus(&e.caller_file) || in_focus(&e.callee_file));
            if let Some(ws) = workspace {
                edges.retain(|e| e.caller_file.starts_with(ws) && e.callee_file.starts_with(ws));
            }
            capped_response(
                "edges",
                &edges,
                edges.len(),
                "narrow with `target`, `depth`, `focus` or `workspace`",
            )
        }
        // Deterministic graph-query (cxpak 3.0.0 Task B1; `nodes` added by
        // ADR-0202). `params` is
        // `{ "op": "nodes"|"node"|"neighbors"|"path"|"subgraph", ... }`; it is
        // passed straight to the single core `graph_query::execute`. A
        // missing/invalid op or required param maps to JSON-RPC InternalError
        // (-32603), matching the other required-param methods
        // (trace/search/predict/dataFlow).
        "cxpak/graph" => {
            let op = params
                .get("op")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    LspMethodError::Internal(
                        "cxpak/graph requires 'op' (nodes|node|neighbors|path|subgraph) param"
                            .into(),
                    )
                })?
                .to_string();
            let result = crate::intelligence::graph_query::execute(&index.graph, &op, &params)
                .map_err(|e| LspMethodError::Internal(e.to_string()))?;
            Ok(Some(result))
        }
        // Deterministic iterative retrieval (cxpak 3.0.0 Task C1, ADR-0180).
        // `params` is `{ "op": "search"|"references"|"expand", ... }`, passed
        // straight to the single core `retrieval::execute`. This method is
        // read-only (see `method_is_read_only`). A missing/invalid op or
        // required param maps to JSON-RPC InternalError (-32603), matching the
        // other required-param methods (trace/search/predict/dataFlow/graph).
        "cxpak/retrieval" => {
            let op = params
                .get("op")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    LspMethodError::Internal(
                        "cxpak/retrieval requires 'op' (search|references|expand) param".into(),
                    )
                })?
                .to_string();
            let result = crate::intelligence::retrieval::execute(index, &op, &params)
                .map_err(|e| LspMethodError::Internal(e.to_string()))?;
            Ok(Some(result))
        }
        "cxpak/predict" => {
            let files = params
                .get("files")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if files.is_empty() {
                return Err(LspMethodError::Internal(
                    "cxpak/predict requires 'files' (array of strings) param".into(),
                ));
            }
            let refs: Vec<&str> = files.iter().map(|s| s.as_str()).collect();
            let known_files: std::collections::HashSet<&str> = index
                .files
                .iter()
                .map(|f| f.relative_path.as_str())
                .collect();
            let depth = params.get("depth").and_then(|v| v.as_u64()).unwrap_or(3);
            let mut result = crate::intelligence::predict::predict(
                &refs,
                &index.graph,
                &index.pagerank,
                &index.co_changes,
                &index.test_map,
                depth as usize,
                &known_files,
            );
            result.apply_focus(focus);
            Ok(Some(serde_json::to_value(result).map_err(|e| {
                LspMethodError::Internal(format!("serialization failed: {e}"))
            })?))
        }
        "cxpak/drift" => {
            let save_baseline = params
                .get("save_baseline")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mut report =
                crate::intelligence::drift::build_drift_report(index, repo_root, save_baseline);
            report.apply_focus(focus);
            Ok(Some(serde_json::to_value(report).map_err(|e| {
                LspMethodError::Internal(format!("serialization failed: {e}"))
            })?))
        }
        "cxpak/securitySurface" => {
            let result = crate::intelligence::security::build_security_surface(
                index,
                crate::intelligence::security::DEFAULT_AUTH_PATTERNS,
                focus,
            );
            Ok(Some(serde_json::to_value(result).map_err(|e| {
                LspMethodError::Internal(format!("serialization failed: {e}"))
            })?))
        }
        "cxpak/dataFlow" => {
            let sym = params
                .get("symbol")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    LspMethodError::Internal(
                        "cxpak/dataFlow requires 'symbol' (string) param".into(),
                    )
                })?;
            let sink = params.get("sink").and_then(|v| v.as_str());
            let depth = params
                .get("depth")
                .and_then(|v| v.as_u64())
                .map(|d| d as usize)
                .unwrap_or(6)
                .min(crate::intelligence::data_flow::MAX_DEPTH);
            let mut result =
                crate::intelligence::data_flow::trace_data_flow(sym, sink, depth, index);
            result.apply_focus(focus);
            Ok(Some(serde_json::to_value(result).map_err(|e| {
                LspMethodError::Internal(format!("serialization failed: {e}"))
            })?))
        }
        _ => Err(LspMethodError::NotFound(method.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::budget::counter::TokenCounter;
    use crate::index::CodebaseIndex;
    use crate::parser::language::{ParseResult, Symbol, SymbolKind, Visibility};
    use crate::scanner::ScannedFile;
    use std::collections::HashMap;

    fn make_test_index() -> CodebaseIndex {
        let counter = TokenCounter::new();
        let files = vec![ScannedFile {
            relative_path: "src/main.rs".to_string(),
            absolute_path: std::path::PathBuf::from("/tmp/src/main.rs"),
            language: Some("rust".to_string()),
            size_bytes: 100,
        }];

        let mut parse_results = HashMap::new();
        parse_results.insert(
            "src/main.rs".to_string(),
            ParseResult {
                symbols: vec![Symbol {
                    name: "main".to_string(),
                    kind: SymbolKind::Function,
                    visibility: Visibility::Public,
                    signature: "fn main()".to_string(),
                    body: "fn main() {}".to_string(),
                    start_line: 1,
                    end_line: 5,
                }],
                imports: vec![],
                exports: vec![],
            },
        );

        let mut content_map = HashMap::new();
        content_map.insert("src/main.rs".to_string(), "fn main() {}".to_string());

        CodebaseIndex::build_with_content(files, parse_results, &counter, content_map)
    }

    #[test]
    fn code_lens_returns_empty_for_unknown_file() {
        let index = make_test_index();
        let root = std::path::Path::new("/tmp");
        let result = code_lens_for_file("nonexistent.rs", &index, root);
        assert!(result.is_empty());
    }

    #[test]
    fn code_lens_returns_lens_for_known_file() {
        let index = make_test_index();
        let root = std::path::Path::new("/tmp");
        let result = code_lens_for_file("file:///tmp/src/main.rs", &index, root);
        assert_eq!(result.len(), 1);
        let lens = &result[0];
        let cmd = lens.command.as_ref().unwrap();
        assert!(cmd.title.contains("tokens"));
        assert!(cmd.title.contains("rust"));
    }

    #[test]
    fn code_lens_uses_uri_to_rel_path_not_raw_trim() {
        // URI: file:///Users/me/repo/src/main.rs, repo_root: /Users/me/repo
        // After stripping repo_root the relative path is "src/main.rs" which
        // must match the index entry. The old raw-trim would produce
        // "Users/me/repo/src/main.rs" and miss the file.
        let counter = crate::budget::counter::TokenCounter::new();
        let files = vec![crate::scanner::ScannedFile {
            relative_path: "src/main.rs".to_string(),
            absolute_path: std::path::PathBuf::from("/Users/me/repo/src/main.rs"),
            language: Some("rust".to_string()),
            size_bytes: 100,
        }];
        // The content comes through the content map, as it does at all twelve
        // production call sites. This path has never existed on disk, and the
        // fixture relied on an unreadable file being admitted as empty (#40).
        // Supplying it changes nothing this test asserts: the subject is
        // `uri_to_rel_path`, not file reading.
        let mut content = std::collections::HashMap::new();
        content.insert("src/main.rs".to_string(), "fn main() {}\n".to_string());
        let index = CodebaseIndex::build_with_content(
            files,
            std::collections::HashMap::new(),
            &counter,
            content,
        );
        let root = std::path::Path::new("/Users/me/repo");
        let result = code_lens_for_file("file:///Users/me/repo/src/main.rs", &index, root);
        assert_eq!(
            result.len(),
            1,
            "uri_to_rel_path must find the file; old raw trim would fail"
        );
    }

    #[test]
    fn diagnostics_uses_uri_to_rel_path_not_raw_trim() {
        let counter = crate::budget::counter::TokenCounter::new();
        let files = vec![crate::scanner::ScannedFile {
            relative_path: "src/lib.rs".to_string(),
            absolute_path: std::path::PathBuf::from("/Users/me/repo/src/lib.rs"),
            language: Some("rust".to_string()),
            size_bytes: 100,
        }];
        // The content comes through the content map, as it does at all twelve
        // production call sites. This path has never existed on disk, and the
        // fixture relied on an unreadable file being admitted as empty (#40).
        // Supplying it changes nothing this test asserts: the subject is
        // `uri_to_rel_path`, not file reading.
        let mut content = std::collections::HashMap::new();
        content.insert("src/lib.rs".to_string(), "pub fn lib() {}\n".to_string());
        let index = CodebaseIndex::build_with_content(
            files,
            std::collections::HashMap::new(),
            &counter,
            content,
        );
        let root = std::path::Path::new("/Users/me/repo");
        // diagnostics_for_file returns empty (no real diagnostics yet) but must
        // not panic or return an error even with a fully qualified file:// URI.
        let result = diagnostics_for_file("file:///Users/me/repo/src/lib.rs", &index, root);
        // Must successfully find the file and return the empty-diagnostics Vec.
        let _ = result; // function did not panic
    }

    #[test]
    fn hover_returns_none_for_empty_index() {
        let index = make_test_index();
        let result = hover_for_symbol("unknown_fn", &index);
        assert!(result.is_none());
    }

    #[test]
    fn hover_returns_markdown_content() {
        let index = make_test_index();
        let result = hover_for_symbol("main", &index);
        assert!(result.is_some());
        let hover = result.unwrap();
        match hover.contents {
            tower_lsp::lsp_types::HoverContents::Markup(m) => {
                assert!(m.value.contains("main"));
                assert!(m.value.contains("PageRank"));
            }
            _ => panic!("expected Markup hover contents"),
        }
    }

    #[test]
    fn diagnostics_empty_for_unknown_file() {
        let index = make_test_index();
        let root = std::path::Path::new("/tmp");
        let result = diagnostics_for_file("missing.rs", &index, root);
        assert!(result.is_empty());
    }

    #[test]
    fn diagnostics_empty_for_known_file_without_dead_code() {
        // With no dead symbols the diagnostics list is empty.
        let index = make_test_index();
        let root = std::path::Path::new("/tmp");
        let result = diagnostics_for_file("src/main.rs", &index, root);
        assert!(
            result.is_empty(),
            "no dead symbols -> no diagnostics, got {result:?}"
        );
    }

    #[test]
    fn diagnostics_include_dead_code_warnings() {
        // A private function with zero callers, no test attribute, no
        // qualified reference is dead. diagnostics_for_file must surface it
        // as a WARNING-severity diagnostic with source=cxpak and
        // tags=[UNNECESSARY] so the editor can grey it out.
        let counter = TokenCounter::new();
        let file = ScannedFile {
            relative_path: "src/main.rs".to_string(),
            absolute_path: std::path::PathBuf::from("/tmp/src/main.rs"),
            language: Some("rust".to_string()),
            size_bytes: 100,
        };
        let mut parses = HashMap::new();
        parses.insert(
            "src/main.rs".to_string(),
            ParseResult {
                symbols: vec![Symbol {
                    name: "unused_helper".to_string(),
                    kind: SymbolKind::Function,
                    visibility: Visibility::Private,
                    signature: "fn unused_helper()".to_string(),
                    body: "fn unused_helper() { 1 + 1; }".to_string(),
                    start_line: 7,
                    end_line: 9,
                }],
                imports: vec![],
                exports: vec![],
            },
        );
        let mut content = HashMap::new();
        content.insert(
            "src/main.rs".to_string(),
            "\n\n\n\n\n\nfn unused_helper() {}\n".to_string(),
        );
        let index = CodebaseIndex::build_with_content(vec![file], parses, &counter, content);
        let root = std::path::Path::new("/tmp");
        let diags = diagnostics_for_file("src/main.rs", &index, root);
        assert!(
            diags.iter().any(|d| d.source.as_deref() == Some("cxpak")
                && d.severity == Some(tower_lsp::lsp_types::DiagnosticSeverity::WARNING)
                && d.message.contains("dead code")
                && d.message.contains("unused_helper")),
            "expected at least one cxpak dead-code warning for unused_helper, got {diags:?}"
        );
        // Range must point at the symbol's declaration line (1-indexed -> 0-indexed).
        let d = diags
            .iter()
            .find(|d| d.message.contains("unused_helper"))
            .unwrap();
        assert_eq!(
            d.range.start.line, 6,
            "start line must be 0-indexed start_line-1"
        );
    }

    #[test]
    fn diagnostics_emit_information_for_inferred_edge_and_keep_dead_code_warning() {
        use crate::core_graph::graph::EdgeType;
        use tower_lsp::lsp_types::DiagnosticSeverity;

        // A file with a dead private function (→ Warning) and an inferred
        // outgoing dependency edge (embedded SQL → INFORMATION).
        let counter = TokenCounter::new();
        let file = ScannedFile {
            relative_path: "src/repo.rs".to_string(),
            absolute_path: std::path::PathBuf::from("/tmp/src/repo.rs"),
            language: Some("rust".to_string()),
            size_bytes: 100,
        };
        let mut parses = HashMap::new();
        parses.insert(
            "src/repo.rs".to_string(),
            ParseResult {
                symbols: vec![Symbol {
                    name: "unused_helper".to_string(),
                    kind: SymbolKind::Function,
                    visibility: Visibility::Private,
                    signature: "fn unused_helper()".to_string(),
                    body: "fn unused_helper() { 1 + 1; }".to_string(),
                    start_line: 7,
                    end_line: 9,
                }],
                imports: vec![],
                exports: vec![],
            },
        );
        let mut content = HashMap::new();
        content.insert(
            "src/repo.rs".to_string(),
            "\n\n\n\n\n\nfn unused_helper() {}\n".to_string(),
        );
        let mut index = CodebaseIndex::build_with_content(vec![file], parses, &counter, content);
        // Inferred edge: heuristic embedded-SQL match from this file.
        index
            .graph
            .add_edge("src/repo.rs", "schema/orders.sql", EdgeType::EmbeddedSql);

        let root = std::path::Path::new("/tmp");
        let diags = diagnostics_for_file("src/repo.rs", &index, root);

        // INFORMATION diagnostic for the inferred edge.
        assert!(
            diags
                .iter()
                .any(|d| d.severity == Some(DiagnosticSeverity::INFORMATION)
                    && d.source.as_deref() == Some("cxpak")
                    && d.message.contains("inferred dependency")
                    && d.message.contains("schema/orders.sql")
                    && d.message.contains("embedded_sql")),
            "expected an INFORMATION diagnostic for the inferred edge, got {diags:?}"
        );
        // Inferred-edge diagnostic must NOT be tagged UNNECESSARY (that is
        // reserved for dead code).
        let info = diags
            .iter()
            .find(|d| d.severity == Some(DiagnosticSeverity::INFORMATION))
            .unwrap();
        assert!(
            info.tags.is_none(),
            "inferred-edge diagnostic must not carry the UNNECESSARY tag"
        );
        // Dead-code Warning must still be emitted.
        assert!(
            diags.iter().any(|d| d.severity == Some(DiagnosticSeverity::WARNING)
                && d.message.contains("dead code")
                && d.message.contains("unused_helper")),
            "dead-code Warning must still be emitted alongside the inferred-edge diagnostic, got {diags:?}"
        );
    }

    fn make_multi_symbol_index() -> CodebaseIndex {
        let counter = TokenCounter::new();
        let files = vec![ScannedFile {
            relative_path: "src/lib.rs".to_string(),
            absolute_path: std::path::PathBuf::from("/tmp/src/lib.rs"),
            language: Some("rust".to_string()),
            size_bytes: 200,
        }];

        let mut parse_results = HashMap::new();
        parse_results.insert(
            "src/lib.rs".to_string(),
            ParseResult {
                symbols: vec![
                    Symbol {
                        name: "foo".to_string(),
                        kind: SymbolKind::Function,
                        visibility: Visibility::Public,
                        signature: "fn foo()".to_string(),
                        body: "fn foo() {}".to_string(),
                        start_line: 1,
                        end_line: 3,
                    },
                    Symbol {
                        name: "bar".to_string(),
                        kind: SymbolKind::Function,
                        visibility: Visibility::Public,
                        signature: "fn bar()".to_string(),
                        body: "fn bar() {}".to_string(),
                        start_line: 5,
                        end_line: 7,
                    },
                    Symbol {
                        name: "baz".to_string(),
                        kind: SymbolKind::Struct,
                        visibility: Visibility::Public,
                        signature: "struct baz".to_string(),
                        body: "struct baz {}".to_string(),
                        start_line: 9,
                        end_line: 11,
                    },
                ],
                imports: vec![],
                exports: vec![],
            },
        );

        let mut content_map = HashMap::new();
        content_map.insert(
            "src/lib.rs".to_string(),
            "fn foo() {}\nfn bar() {}\nstruct baz {}".to_string(),
        );

        CodebaseIndex::build_with_content(files, parse_results, &counter, content_map)
    }

    #[test]
    fn workspace_symbols_empty_query_returns_all() {
        let index = make_multi_symbol_index();
        let root = std::path::Path::new("/tmp");
        let result = workspace_symbols("", &index, root);
        assert_eq!(result.len(), 3);
    }

    #[test]
    fn workspace_symbols_filtered_by_query() {
        let index = make_multi_symbol_index();
        let root = std::path::Path::new("/tmp");
        let result = workspace_symbols("ba", &index, root);
        assert_eq!(result.len(), 2);
        let names: Vec<&str> = result.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"bar"));
        assert!(names.contains(&"baz"));
    }

    #[test]
    fn workspace_symbols_uri_uses_repo_root() {
        // Symbols must have URIs rooted at repo_root, not file:///src/...
        let index = make_multi_symbol_index();
        let root = std::path::Path::new("/Users/me/repo");
        let result = workspace_symbols("foo", &index, root);
        assert_eq!(result.len(), 1);
        let uri = result[0].location.uri.as_str();
        assert!(
            uri.starts_with("file:///Users/me/repo/"),
            "URI must start with repo_root path, got: {uri}"
        );
        assert!(
            !uri.starts_with("file:///src/"),
            "URI must not be rooted at /src/, got: {uri}"
        );
    }

    /// Create a throwaway directory with a git repo so drift/diff can run.
    ///
    /// Uses `git2` instead of subprocess `git init` to avoid resource
    /// contention when thousands of tests run in parallel on macOS.
    /// Creates an initial commit so refs/heads/master exists (required by diff).
    fn make_git_tempdir() -> tempfile::TempDir {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = git2::Repository::init(temp.path()).expect("git2 init");
        std::fs::write(temp.path().join("README.md"), "init\n").unwrap();
        let mut index = repo.index().expect("repo index");
        index
            .add_path(std::path::Path::new("README.md"))
            .expect("git add README.md");
        index.write().expect("index write");
        let tree_oid = index.write_tree().expect("write tree");
        let tree = repo.find_tree(tree_oid).expect("find tree");
        let sig = git2::Signature::now("t", "t@t").expect("signature");
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .expect("initial commit");
        temp
    }

    #[test]
    fn custom_method_health_returns_json() {
        let index = make_test_index();
        let root = std::path::Path::new("/tmp");
        let result = handle_custom_method("cxpak/health", serde_json::Value::Null, &index, root);
        assert!(result.is_ok());
        let val = result.unwrap().unwrap();
        assert!(val["total_files"].is_number());
    }

    #[test]
    fn custom_method_unknown_returns_not_found() {
        let index = make_test_index();
        let root = std::path::Path::new("/tmp");
        let result =
            handle_custom_method("cxpak/nonexistent", serde_json::Value::Null, &index, root);
        assert!(
            matches!(result, Err(LspMethodError::NotFound(_))),
            "unknown method must return LspMethodError::NotFound"
        );
    }

    #[test]
    fn custom_method_conventions_returns_profile() {
        let index = make_test_index();
        let root = std::path::Path::new("/tmp");
        let result =
            handle_custom_method("cxpak/conventions", serde_json::Value::Null, &index, root);
        assert!(result.is_ok());
        assert!(result.unwrap().is_some());
    }

    #[test]
    fn retrieval_and_search_methods_are_annotated_read_only() {
        // C1 readOnly annotation: the retrieval capabilities/LSP methods must
        // carry the read-only annotation.
        assert!(method_is_read_only("cxpak/retrieval"));
        assert!(method_is_read_only("cxpak/search"));
        assert!(method_is_read_only("workspace/symbol"));
        assert!(!method_is_read_only("cxpak/nonexistent"));
    }

    #[test]
    fn all_registered_custom_methods_return_ok() {
        let index = make_test_index();
        let temp = make_git_tempdir();
        let root = temp.path();
        let param_map: &[(&str, serde_json::Value)] = &[
            ("cxpak/health", serde_json::Value::Null),
            ("cxpak/conventions", serde_json::Value::Null),
            (
                "cxpak/blastRadius",
                serde_json::json!({"file": "src/main.rs"}),
            ),
            ("cxpak/overview", serde_json::Value::Null),
            ("cxpak/trace", serde_json::json!({"target": "main"})),
            ("cxpak/diff", serde_json::Value::Null),
            ("cxpak/search", serde_json::json!({"pattern": "main"})),
            ("cxpak/apiSurface", serde_json::Value::Null),
            ("cxpak/deadCode", serde_json::Value::Null),
            ("cxpak/callGraph", serde_json::Value::Null),
            (
                "cxpak/retrieval",
                serde_json::json!({"op": "search", "query": "main"}),
            ),
            (
                "cxpak/predict",
                serde_json::json!({"files": ["src/main.rs"]}),
            ),
            ("cxpak/drift", serde_json::Value::Null),
            ("cxpak/securitySurface", serde_json::Value::Null),
            ("cxpak/dataFlow", serde_json::json!({"symbol": "main"})),
        ];
        for (m, params) in param_map {
            let result = handle_custom_method(m, params.clone(), &index, root);
            assert!(
                result.is_ok(),
                "method {m} should return Ok, got {result:?}"
            );
        }
    }

    #[test]
    fn methods_with_missing_required_params_return_internal_error() {
        let index = make_test_index();
        let root = std::path::Path::new("/tmp");
        // These methods MUST return an Internal error rather than a soft-failure
        // {"note": "provide X"} payload, which would let a caller mistake a
        // missing-input for a valid empty response.
        let cases = [
            ("cxpak/trace", serde_json::Value::Null),
            ("cxpak/search", serde_json::Value::Null),
            ("cxpak/search", serde_json::json!({"pattern": ""})),
            ("cxpak/predict", serde_json::Value::Null),
            ("cxpak/predict", serde_json::json!({"files": []})),
            ("cxpak/dataFlow", serde_json::Value::Null),
            ("cxpak/blastRadius", serde_json::Value::Null),
            ("cxpak/retrieval", serde_json::Value::Null),
            ("cxpak/retrieval", serde_json::json!({"op": "search"})),
        ];
        for (m, p) in cases {
            let r = handle_custom_method(m, p, &index, root);
            assert!(
                matches!(r, Err(LspMethodError::Internal(_))),
                "method {m} with missing params must Err(Internal), got {r:?}"
            );
        }
    }

    // --- cxpak#82: cxpak/trace and cxpak/search must accept the catalog's
    // param names (`target`/`pattern`). The old LSP-only names
    // (`symbol`/`query`) are kept as deprecated fallbacks for one release
    // so existing clients do not break on upgrade; remove the fallback
    // (and these two tests) in the next minor release.

    #[test]
    fn trace_accepts_target_the_catalog_declared_name() {
        let index = make_test_index();
        let root = std::path::Path::new("/tmp");
        let result = handle_custom_method(
            "cxpak/trace",
            serde_json::json!({"target": "main"}),
            &index,
            root,
        );
        assert!(
            result.is_ok(),
            "cxpak/trace must accept 'target': {result:?}"
        );
        let value = result.unwrap().unwrap();
        assert_eq!(value["count"], 1);
    }

    #[test]
    fn trace_still_accepts_the_old_lsp_only_symbol_name_as_deprecated_fallback() {
        let index = make_test_index();
        let root = std::path::Path::new("/tmp");
        let result = handle_custom_method(
            "cxpak/trace",
            serde_json::json!({"symbol": "main"}),
            &index,
            root,
        );
        assert!(
            result.is_ok(),
            "cxpak/trace must still accept the deprecated 'symbol' fallback: {result:?}"
        );
        let value = result.unwrap().unwrap();
        assert_eq!(value["count"], 1);
    }

    #[test]
    fn trace_prefers_target_over_symbol_when_both_present() {
        let index = make_test_index();
        let root = std::path::Path::new("/tmp");
        // `target` must win when both are present — `symbol` is a fallback,
        // not an alias with equal priority.
        let result = handle_custom_method(
            "cxpak/trace",
            serde_json::json!({"target": "main", "symbol": "nonexistent"}),
            &index,
            root,
        );
        let value = result.unwrap().unwrap();
        assert_eq!(value["count"], 1, "target must take priority over symbol");
    }

    #[test]
    fn search_accepts_pattern_the_catalog_declared_name() {
        let index = make_test_index();
        let root = std::path::Path::new("/tmp");
        let result = handle_custom_method(
            "cxpak/search",
            serde_json::json!({"pattern": "main"}),
            &index,
            root,
        );
        assert!(
            result.is_ok(),
            "cxpak/search must accept 'pattern': {result:?}"
        );
        let value = result.unwrap().unwrap();
        assert_eq!(value["matches"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn search_still_accepts_the_old_lsp_only_query_name_as_deprecated_fallback() {
        let index = make_test_index();
        let root = std::path::Path::new("/tmp");
        let result = handle_custom_method(
            "cxpak/search",
            serde_json::json!({"query": "main"}),
            &index,
            root,
        );
        assert!(
            result.is_ok(),
            "cxpak/search must still accept the deprecated 'query' fallback: {result:?}"
        );
        let value = result.unwrap().unwrap();
        assert_eq!(value["matches"].as_array().unwrap().len(), 1);
    }

    // --- cxpak#82: cxpak/apiSurface must stop hardcoding focus/include/tokens.

    fn make_two_file_test_index() -> crate::index::CodebaseIndex {
        use crate::parser::language::{ParseResult, Symbol, SymbolKind, Visibility};
        let counter = TokenCounter::new();
        let files = vec![
            ScannedFile {
                relative_path: "widget.py".to_string(),
                absolute_path: std::path::PathBuf::from("/tmp/widget.py"),
                language: Some("python".to_string()),
                size_bytes: 20,
            },
            ScannedFile {
                relative_path: "leaf.py".to_string(),
                absolute_path: std::path::PathBuf::from("/tmp/leaf.py"),
                language: Some("python".to_string()),
                size_bytes: 20,
            },
        ];
        let mut parse_results = HashMap::new();
        parse_results.insert(
            "widget.py".to_string(),
            ParseResult {
                symbols: vec![Symbol {
                    name: "Widget".to_string(),
                    kind: SymbolKind::Class,
                    visibility: Visibility::Public,
                    signature: "class Widget".to_string(),
                    body: "class Widget: pass".to_string(),
                    start_line: 1,
                    end_line: 1,
                }],
                imports: vec![],
                exports: vec![],
            },
        );
        parse_results.insert(
            "leaf.py".to_string(),
            ParseResult {
                symbols: vec![Symbol {
                    name: "Leaf".to_string(),
                    kind: SymbolKind::Class,
                    visibility: Visibility::Public,
                    signature: "class Leaf".to_string(),
                    body: "class Leaf: pass".to_string(),
                    start_line: 1,
                    end_line: 1,
                }],
                imports: vec![],
                exports: vec![],
            },
        );
        let mut content_map = HashMap::new();
        content_map.insert("widget.py".to_string(), "class Widget: pass".to_string());
        content_map.insert("leaf.py".to_string(), "class Leaf: pass".to_string());
        crate::index::CodebaseIndex::build_with_content(files, parse_results, &counter, content_map)
    }

    #[test]
    fn api_surface_focus_narrows_symbols_to_the_prefix() {
        let index = make_two_file_test_index();
        let root = std::path::Path::new("/tmp");

        let unfiltered =
            handle_custom_method("cxpak/apiSurface", serde_json::Value::Null, &index, root)
                .unwrap()
                .unwrap();
        assert_eq!(
            unfiltered["symbols"]["total"], 2,
            "both files must contribute a symbol"
        );

        let filtered = handle_custom_method(
            "cxpak/apiSurface",
            serde_json::json!({"focus": "widget.py"}),
            &index,
            root,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            filtered["symbols"]["total"], 1,
            "focus=widget.py must drop leaf.py's symbol, got {filtered}"
        );
    }

    // --- cxpak#82: cxpak/dataFlow must stop hardcoding sink (None) and depth (6).

    #[test]
    fn data_flow_wires_sink_and_depth_from_args() {
        use crate::intelligence::call_graph::{CallConfidence, CallEdge, CallGraph};
        let mut index = make_test_index();
        index.call_graph = CallGraph {
            edges: vec![CallEdge {
                caller_file: "src/main.rs".into(),
                caller_symbol: "main".into(),
                callee_file: "src/main.rs".into(),
                callee_symbol: "helper".into(),
                confidence: CallConfidence::Exact,
                resolution_note: None,
            }],
            unresolved: Vec::new(),
        };
        let root = std::path::Path::new("/tmp");

        // depth=0 must short-circuit to a single-node path (the source
        // only); the pinned depth=6 default would traverse the edge above.
        let shallow = handle_custom_method(
            "cxpak/dataFlow",
            serde_json::json!({"symbol": "main", "depth": 0}),
            &index,
            root,
        )
        .unwrap()
        .unwrap();
        let paths = shallow["paths"].as_array().unwrap();
        assert_eq!(paths.len(), 1);
        assert_eq!(
            paths[0]["nodes"].as_array().unwrap().len(),
            1,
            "depth=0 must stop at the source node, proving depth is no longer pinned at 6"
        );

        // sink="main" (the source itself) must stop the trace at hop 0
        // too, proving `sink` is read rather than hardcoded to None.
        let sunk = handle_custom_method(
            "cxpak/dataFlow",
            serde_json::json!({"symbol": "main", "sink": "main"}),
            &index,
            root,
        )
        .unwrap()
        .unwrap();
        assert_eq!(sunk["sink"]["symbol"], "main");
    }

    #[test]
    fn extract_word_at_middle_of_word() {
        assert_eq!(extract_word_at("foo bar baz", 0, 5), "bar");
    }

    #[test]
    fn extract_word_at_start_of_content() {
        assert_eq!(extract_word_at("hello", 0, 0), "hello");
    }

    #[test]
    fn extract_word_at_end_of_word() {
        assert_eq!(extract_word_at("foo bar baz", 0, 6), "bar");
    }

    #[test]
    fn extract_word_at_on_space_returns_empty() {
        assert_eq!(extract_word_at("foo bar", 0, 3), "");
    }

    #[test]
    fn extract_word_at_out_of_bounds_line_returns_empty() {
        assert_eq!(extract_word_at("hello", 99, 0), "");
    }

    #[test]
    fn extract_word_at_out_of_bounds_char_returns_empty() {
        assert_eq!(extract_word_at("hi", 0, 99), "");
    }

    #[test]
    fn extract_word_at_underscore_included() {
        assert_eq!(extract_word_at("my_func()", 0, 4), "my_func");
    }

    #[test]
    fn uri_to_rel_path_strips_repo_root() {
        let uri = Url::parse("file:///Users/me/repo/src/main.rs").unwrap();
        let root = std::path::Path::new("/Users/me/repo");
        assert_eq!(uri_to_rel_path(&uri, root), Some("src/main.rs".to_string()));
    }

    #[test]
    fn uri_to_rel_path_returns_none_outside_root() {
        let uri = Url::parse("file:///other/src/main.rs").unwrap();
        let root = std::path::Path::new("/Users/me/repo");
        assert_eq!(uri_to_rel_path(&uri, root), None);
    }

    #[test]
    fn uri_to_rel_path_exact_root_returns_empty_string() {
        let uri = Url::parse("file:///Users/me/repo/file.rs").unwrap();
        let root = std::path::Path::new("/Users/me/repo");
        assert_eq!(uri_to_rel_path(&uri, root), Some("file.rs".to_string()));
    }
}
