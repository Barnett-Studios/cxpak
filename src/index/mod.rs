pub mod graph;
pub mod ranking;
pub mod symbols;

use crate::budget::counter::TokenCounter;
use crate::core_graph::conventions::ConventionProfile;
use crate::core_graph::graph::DependencyGraph;
use crate::core_graph::intel::CallGraph;
use crate::core_graph::intel::DeadSymbol;
use crate::core_graph::intel::HealthScore;
use crate::intelligence::call_graph::CallSites;
use crate::parser::language::ParseResult;
use crate::scanner::ScannedFile;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

// The index data model (`CodebaseIndex`, `IndexedFile`, `LanguageStats`) and
// its pure query methods now live in `core_graph` (cxpak 3.0.0 Phase 0
// de-cycle, ADR-0007). Re-exported here so the historical
// `crate::index::{CodebaseIndex, IndexedFile, LanguageStats}` paths — used
// crate-wide and by external tests — keep resolving unchanged. The pure helper
// free functions are also re-exported for the in-crate callers below.
pub(crate) use crate::core_graph::index::{compute_term_frequencies, split_identifier};
pub use crate::core_graph::index::{CodebaseIndex, IndexedFile, LanguageStats};

impl CodebaseIndex {
    /// Return the cached HealthScore, computing it lazily on first call.
    ///
    /// `compute_health` runs five O(F) scoring passes; without this cache
    /// every `GET /v1/health` poll repeated the work.  Shared across
    /// clones via Arc; invalidated alongside `dead_code_cache` on every
    /// `process_watcher_changes` tick.
    pub fn health_cached(&self) -> &HealthScore {
        self.health_cache
            .get_or_init(|| crate::intelligence::health::compute_health(self))
    }

    /// Return the global dead-code analysis for this index, computing it
    /// lazily on first call and reusing the memoized result thereafter.
    ///
    /// This is the hot path for LSP `diagnostics_for_file` and the SPA
    /// dashboard. A full scan is O(F·S·C) where F = files, S = symbols,
    /// C = cross-file content scans; at index-build scale (300 files ×
    /// 50 symbols × 300 files) running it per diagnostic request froze
    /// editors on any non-toy repo. The cache reduces each subsequent
    /// access to pointer deref + bounds check.
    pub fn dead_code_cached(&self) -> &[DeadSymbol] {
        self.dead_code_cache
            .get_or_init(|| crate::intelligence::dead_code::detect_dead_code(self, None))
    }
}

/// The largest file cxpak will read into memory, from `CXPAK_MAX_FILE_BYTES`.
pub(crate) fn max_file_bytes() -> u64 {
    parse_cap(std::env::var("CXPAK_MAX_FILE_BYTES").ok().as_deref())
}

/// Parse the cap, falling back to the default on anything unusable.
///
/// Separated from the env read so it can be tested without touching process
/// state. Default 5 MiB: comfortably above any hand-written source file, and
/// far below the checked-in multi-GB generated `.sql`/`.json` this exists to
/// stop. Zero and unparseable values take the default rather than disabling the
/// cap — a limit that silently becomes infinite is the failure being guarded
/// against, not a way to opt out of it.
pub(crate) fn parse_cap(raw: Option<&str>) -> u64 {
    const DEFAULT: u64 = 5 * 1024 * 1024;
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT)
}

/// Whether a file of this size is left out of the index, warning when it is.
pub(crate) fn over_cap(path: &std::path::Path, size_bytes: u64, cap_bytes: u64) -> bool {
    let over = size_bytes > cap_bytes;
    if over {
        eprintln!(
            "cxpak: warning: skipping {}: {size_bytes} bytes is over the {cap_bytes} byte cap \
             (raise CXPAK_MAX_FILE_BYTES to index it)",
            path.display()
        );
    }
    over
}

/// A scanned file's content, or `None` when it cannot be represented (#40).
///
/// Never returns an empty string for a file that could not be read.
/// `read_to_string(..).unwrap_or_default()` made four different conditions —
/// a permission error, a non-UTF-8 encoding, a file too large to hold, and a
/// genuinely empty file — indistinguishable, and the first three then entered
/// the index carrying real `size_bytes` and zero tokens.
///
/// The consequence was not one bad run. `serve` hashed that empty content into
/// the stat-index under the file's REAL `(mtime_ns, size_bytes)` key, so a
/// later successful read with unchanged stat hit the index, reused
/// `sha256("")`, left the fingerprint unchanged, and the derived cache went on
/// serving analysis built over a file cxpak had never read.
///
/// A caller receiving `None` must skip the file entirely rather than index it
/// as empty: an unreadable file is not in the index, and contributes to neither
/// `total_files`, `total_bytes`, nor the language stats. Anything else keeps the
/// two states confusable, which is the defect.
pub(crate) fn read_indexable(
    path: &std::path::Path,
    size_bytes: u64,
    cap_bytes: u64,
) -> Option<String> {
    if over_cap(path, size_bytes, cap_bytes) {
        return None;
    }
    match std::fs::read_to_string(path) {
        Ok(content) => Some(content),
        // Covers both the IO failure and `InvalidData` for content that is not
        // UTF-8, which is why the message carries the OS error rather than a
        // category of our own.
        Err(e) => {
            eprintln!("cxpak: warning: skipping {}: {e}", path.display());
            None
        }
    }
}

/// `(mtime_ns, size_bytes)` for `path`, or `None` if `path` cannot be stat'd.
/// The settle-check building block below compares two of these taken around
/// a read; `None` only compares equal to `None`, so a stat that starts
/// failing or starts succeeding between the two calls is itself treated as
/// "not settled".
fn stat_fingerprint(path: &std::path::Path) -> Option<(Option<u64>, u64)> {
    let m = std::fs::metadata(path).ok()?;
    let mtime_ns = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as u64);
    Some((mtime_ns, m.len()))
}

/// How long after a file's mtime the settle check waits before trusting a
/// read of it. It must cover the filesystem's mtime granularity plus the lag
/// between the kernel's coarse timestamp clock and `SystemTime::now()` (up
/// to one scheduler tick each, 10 ms at HZ=100). Filesystems with coarser
/// mtimes (FAT's 2 s, some network mounts) are not covered, nor are network
/// mounts whose server clock runs behind local time: a fresh file there looks
/// old, so no wait happens and the same-tick race remains.
const MTIME_TICK_WINDOW: std::time::Duration = std::time::Duration::from_millis(50);

/// Nanoseconds to wait so that `now_ns` is at least `window_ns` past
/// `mtime_ns`. An mtime more than one window ahead of `now_ns` (gross clock
/// skew, tarball extraction) is not waited on: an edit stamps `now`, which is
/// earlier than that mtime, so the pre/post comparison already catches it.
/// A mtime at most one window ahead (small skew: fine-grained stamp vs the
/// coarse clock, an NFS server slightly ahead, an NTP step) can share a tick
/// with a later edit, so it is waited out, capped at `2 * window_ns`.
fn mtime_tick_wait(mtime_ns: u64, now_ns: u64, window_ns: u64) -> u64 {
    if mtime_ns > now_ns.saturating_add(window_ns) {
        return 0;
    }
    mtime_ns.saturating_add(window_ns).saturating_sub(now_ns)
}

/// Sleep until at least [`MTIME_TICK_WINDOW`] has passed since `mtime_ns`,
/// so that any later write to the file gets a strictly later mtime. Returns
/// whether it slept.
fn wait_out_mtime_tick(mtime_ns: u64) -> bool {
    let window_ns = MTIME_TICK_WINDOW.as_nanos() as u64;
    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let wait_ns = mtime_tick_wait(mtime_ns, now_ns, window_ns);
    if wait_ns == 0 {
        return false;
    }
    std::thread::sleep(std::time::Duration::from_nanos(wait_ns));
    true
}

/// Core settle check (cxpak#36 follow-up): run `read` and require the stat
/// it ran under (`pre`, taken by the caller before invoking this) to still
/// hold after `read` returns.
///
/// Reading content and then stat'ing the mtime afterward has a TOCTOU
/// window: an edit landing between the read and the stat caches content from
/// *before* the edit under an mtime recorded *after* it, so a later
/// incremental pass sees a `(mtime, size)` pair that matches the file's
/// current disk state even though the cached content predates it — the same
/// staleness class #36 fixes in the comparison, just moved to the read
/// boundary instead.
///
/// A disagreement between `pre` and the post-read stat means the file was
/// still being edited during this pass: rather than cache a `(content,
/// mtime)` pair that may not match either the before- or after-edit disk
/// state, this returns `None` — the caller skips the file exactly as it
/// already does for an unreadable file, and the next incremental/full
/// rebuild picks it up once it has settled.
///
/// `read` is a parameter (not a hardcoded `read_indexable` call) so a test
/// can inject a closure that mutates the file *during* the read, landing
/// deterministically inside the pre/post stat window — proving the settle
/// check actually catches a race rather than relying on a timing-dependent
/// background thread that may or may not land inside that window in CI.
///
/// The pre/post comparison alone is blind to an edit that lands in the same
/// mtime tick as `pre` with the same byte size: the kernel stamps mtime from
/// a coarse clock (about 1-10 ms on ext4), so both stats agree even though
/// the bytes read are no longer the bytes on disk. Before reading, this
/// therefore waits until `pre`'s tick is safely over (see
/// [`wait_out_mtime_tick`]) and re-stats: any edit from then on carries a
/// later mtime and is caught by the comparison, and an edit still inside the
/// tick has already happened by the time the read starts.
fn settled_read_with(
    path: &std::path::Path,
    pre: Option<(Option<u64>, u64)>,
    read: impl FnOnce() -> Option<String>,
) -> Option<(String, Option<u64>)> {
    if let Some((Some(mtime_ns), _)) = pre {
        if wait_out_mtime_tick(mtime_ns) && stat_fingerprint(path) != pre {
            return None;
        }
    }
    let content = read()?;
    let post = stat_fingerprint(path);
    if pre != post {
        return None;
    }
    Some((content, post.and_then(|(mtime_ns, _)| mtime_ns)))
}

/// [`read_indexable`] wrapped in the [`settled_read_with`] stat-read-stat
/// check, with the read step injectable for deterministic race testing.
fn read_indexable_settled_with(
    path: &std::path::Path,
    size_bytes: u64,
    cap_bytes: u64,
    read: impl FnOnce(&std::path::Path, u64, u64) -> Option<String>,
) -> Option<(String, Option<u64>)> {
    let pre = stat_fingerprint(path);
    settled_read_with(path, pre, || read(path, size_bytes, cap_bytes))
}

/// Read `path`'s content together with an mtime that is guaranteed to
/// describe exactly the content just read. See [`settled_read_with`] for
/// why this is needed; this is the production entry point ([`read_indexable`]
/// as the read step, no injection).
///
/// Retries the settle check once before giving up (review follow-up on
/// cxpak#36): a single mid-read edit is ordinarily a narrow, transient
/// window, and for a one-shot build (a CLI command with no later
/// `incremental_rebuild` on the same `CodebaseIndex`) silently dropping the
/// file on the first collision would mean this run never indexes it at all
/// — there is no "next pass" coming to pick it up. If the retry also fails
/// to settle, the file is being edited continuously (or faster than this
/// process can keep up with); that case is logged — visible, not silent —
/// and still skipped rather than caching a potentially-mismatched pair.
fn read_indexable_settled(
    path: &std::path::Path,
    size_bytes: u64,
    cap_bytes: u64,
) -> Option<(String, Option<u64>)> {
    if let Some(result) = read_indexable_settled_with(path, size_bytes, cap_bytes, read_indexable) {
        return Some(result);
    }
    if let Some(result) = read_indexable_settled_with(path, size_bytes, cap_bytes, read_indexable) {
        return Some(result);
    }
    eprintln!(
        "cxpak: warning: skipping {}: changed while being read, twice in a row (not settling)",
        path.display()
    );
    None
}

/// Content read from disk together with an mtime proven to describe exactly
/// that content (cxpak#36 follow-up).
///
/// Fields are private and the only public constructor is
/// [`SettledRead::from_disk`], which runs the [`settled_read_with`]
/// stat-read-stat check. A caller cannot construct a `SettledRead` from an
/// arbitrary `(content, mtime)` pair it assembled itself — "this content and
/// this mtime came from the same settled read" is therefore a property the
/// type system enforces, not a contract a doc comment merely asks a future
/// caller to honor (see [`CodebaseIndex::build_with_settled_content`]).
#[derive(Debug, Clone)]
pub struct SettledRead {
    content: String,
    mtime_ns: Option<u64>,
}

impl SettledRead {
    /// Read `path` from disk with the settled stat-read-stat check. `None`
    /// means either an unreadable file (see [`read_indexable`]'s contract)
    /// or a mid-read edit that left this pass's read unverifiable.
    pub fn from_disk(path: &std::path::Path, size_bytes: u64, cap_bytes: u64) -> Option<Self> {
        let (content, mtime_ns) = read_indexable_settled(path, size_bytes, cap_bytes)?;
        Some(Self { content, mtime_ns })
    }

    pub fn content(&self) -> &str {
        &self.content
    }

    pub fn mtime_ns(&self) -> Option<u64> {
        self.mtime_ns
    }

    /// Consume `self` into its parts, for callers (e.g.
    /// [`CodebaseIndex::build_with_settled_content`]) that are about to move
    /// the content into an `IndexedFile` anyway and would otherwise pay an
    /// extra clone.
    pub(crate) fn into_parts(self) -> (String, Option<u64>) {
        (self.content, self.mtime_ns)
    }
}

/// Everything derived from one file's content: the unit of work the artifact
/// store persists (ADR-0210).
pub(crate) struct FileArtifacts {
    pub(crate) parse_result: Option<ParseResult>,
    pub(crate) token_count: usize,
    pub(crate) term_frequencies: HashMap<String, u32>,
}

// Per-file work runs on rayon threads sharing one counter and one registry.
const _: fn() = || {
    fn sync<T: Sync>() {}
    sync::<TokenCounter>();
    sync::<crate::parser::LanguageRegistry>();
};

/// Parse `content` with the tree-sitter grammar for `language`, if one is
/// registered. `None` for an unknown language or a failed parse.
pub(crate) fn parse_source(
    content: &str,
    language: Option<&str>,
    registry: &crate::parser::LanguageRegistry,
) -> Option<ParseResult> {
    let lang = registry.get(language?)?;
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&lang.ts_language()).ok();
    let tree = parser.parse(content, None)?;
    Some(lang.extract(content, &tree))
}

/// Parse, count tokens and compute term frequencies for one file's content.
pub(crate) fn compute_file_artifacts(
    content: &str,
    language: Option<&str>,
    registry: &crate::parser::LanguageRegistry,
    counter: &TokenCounter,
) -> FileArtifacts {
    FileArtifacts {
        parse_result: parse_source(content, language, registry),
        token_count: counter.count_or_zero(content),
        term_frequencies: compute_term_frequencies(content),
    }
}

/// One file ready for index assembly: scan metadata, the settled content and
/// its per-file artifacts.
pub(crate) struct ArtifactFile {
    pub(crate) relative_path: String,
    pub(crate) language: Option<String>,
    pub(crate) size_bytes: u64,
    pub(crate) content: String,
    pub(crate) mtime_ns: Option<u64>,
    pub(crate) artifacts: FileArtifacts,
    /// Stored call sites already validated against `content` and `language`
    /// (ADR-0212); `None` computes them when the call graph is built.
    pub(crate) call_sites: Option<CallSites>,
}

/// Graph, PageRank and call graph restored from a derived-cache hit, so
/// `finish_build` does not compute what it would immediately overwrite.
pub(crate) struct Precomputed {
    pub(crate) graph: DependencyGraph,
    pub(crate) pagerank: HashMap<String, f64>,
    pub(crate) call_graph: CallGraph,
}

impl CodebaseIndex {
    pub fn build(
        files: Vec<ScannedFile>,
        parse_results: HashMap<String, ParseResult>,
        counter: &TokenCounter,
    ) -> Self {
        let mut language_stats: HashMap<String, LanguageStats> = HashMap::new();
        let mut indexed_files = Vec::new();
        let mut total_tokens = 0usize;
        let mut total_bytes = 0u64;
        let mut term_frequencies = HashMap::new();

        let cap_bytes = max_file_bytes();
        for file in &files {
            let Some((content, mtime_ns)) =
                read_indexable_settled(&file.absolute_path, file.size_bytes, cap_bytes)
            else {
                continue;
            };
            let token_count = counter.count_or_zero(&content);
            total_tokens += token_count;
            total_bytes += file.size_bytes;

            if let Some(lang) = &file.language {
                let stats = language_stats.entry(lang.clone()).or_insert(LanguageStats {
                    file_count: 0,
                    total_bytes: 0,
                    total_tokens: 0,
                });
                stats.file_count += 1;
                stats.total_bytes += file.size_bytes;
                stats.total_tokens += token_count;
            }

            term_frequencies.insert(
                file.relative_path.clone(),
                compute_term_frequencies(&content),
            );

            let parse_result = parse_results.get(&file.relative_path).cloned();
            indexed_files.push(Arc::new(IndexedFile {
                relative_path: file.relative_path.clone(),
                language: file.language.clone(),
                size_bytes: file.size_bytes,
                token_count,
                parse_result,
                content,
                mtime_ns,
            }));
        }

        Self::finish_build(
            indexed_files,
            language_stats,
            total_tokens,
            total_bytes,
            term_frequencies,
            None,
            HashMap::new(),
        )
        .0
    }

    // `all_public_symbols`, `all_imports`, `find_symbol`, `find_content_matches`
    // are pure queries over the data model and now live in `core_graph::index`
    // (cxpak 3.0.0 Phase 0 de-cycle). The orchestration constructors below stay
    // here.

    /// Construction tail shared by `build`, `build_with_content`,
    /// `build_with_settled_content` and `from_artifacts`: wraps the already-populated per-file
    /// data into a `CodebaseIndex` and runs the schema/graph/pagerank/
    /// test_map/call_graph/cross-language passes, which are identical
    /// regardless of how each file's content was obtained.
    fn finish_build(
        indexed_files: Vec<Arc<IndexedFile>>,
        language_stats: HashMap<String, LanguageStats>,
        total_tokens: usize,
        total_bytes: u64,
        term_frequencies: HashMap<String, HashMap<String, u32>>,
        precomputed: Option<Precomputed>,
        call_sites: HashMap<String, CallSites>,
    ) -> (Self, HashMap<String, CallSites>) {
        let domains = crate::context_quality::expansion::detect_domains(&indexed_files);

        let mut index = Self {
            total_files: indexed_files.len(),
            total_bytes,
            total_tokens,
            files: indexed_files,
            language_stats,
            term_frequencies,
            domains,
            schema: None,
            graph: DependencyGraph::new(),
            pagerank: HashMap::new(),
            test_map: HashMap::new(),
            call_graph: CallGraph::default(),
            conventions: ConventionProfile::default(),
            co_changes: Vec::new(),
            cross_lang_edges: Vec::new(),
            #[cfg(feature = "embeddings")]
            embedding_index: None,
            dead_code_cache: Arc::new(OnceLock::new()),
            health_cache: Arc::new(OnceLock::new()),
            scan_scope: None,
        };
        index.schema = crate::schema::detect::build_schema_index(&index);
        let restored = precomputed.is_some();
        match precomputed {
            Some(p) => {
                index.graph = p.graph;
                index.pagerank = p.pagerank;
                index.call_graph = p.call_graph;
            }
            None => {
                index.graph = crate::index::graph::build_dependency_graph(
                    &index.files,
                    index.schema.as_ref(),
                );
                index.pagerank =
                    crate::intelligence::pagerank::compute_pagerank(&index.graph, 0.85, 100);
            }
        }
        let all_paths: std::collections::HashSet<String> = index
            .files
            .iter()
            .map(|f| f.relative_path.clone())
            .collect();
        let crate_name = crate::index::graph::detect_crate_name(&index.files);
        index.test_map = crate::intelligence::test_map::build_test_map(
            &index.files,
            &all_paths,
            crate_name.as_deref(),
        );
        let mut computed_call_sites = HashMap::new();
        if !restored {
            let (call_graph, computed) =
                crate::intelligence::call_graph::build_call_graph_cached(&index, &call_sites);
            index.call_graph = call_graph;
            computed_call_sites = computed;
        }

        // v1.5.0: detect cross-language boundaries (HTTP, FFI, gRPC, GraphQL,
        // SharedSchema, CommandExec) and inject them as CrossLanguage edges
        // so PageRank, blast-radius, and auto_context all see them. A restored
        // graph already holds those edges, so they are detected but not
        // injected again.
        let cross_edges = crate::intelligence::cross_lang::detect_cross_lang_edges(&index);
        if !restored {
            for e in &cross_edges {
                index.graph.add_edge(
                    &e.source_file,
                    &e.target_file,
                    crate::index::graph::EdgeType::CrossLanguage(e.bridge_type.clone()),
                );
            }
        }
        index.cross_lang_edges = cross_edges;

        // NOTE: embedding_index is NOT built here. It's built at server startup
        // via build_embedding_index() — model download should not block CLI commands.
        // NOTE: conventions is NOT built here. It's built after index construction
        // via build_convention_profile() — needs repo_path for git2 access.
        (index, computed_call_sites)
    }

    /// Build a `CodebaseIndex` using pre-read file content instead of reading from disk.
    ///
    /// `content` maps `relative_path` -> file contents.  When an entry is present the
    /// provided string is used directly; missing entries fall back to a disk read so
    /// that callers are not required to pre-read every file.
    ///
    /// **Explicit TOCTOU exception (review follow-up on cxpak#36):** when an
    /// entry IS present, this stamps `IndexedFile.mtime_ns` with a stat taken
    /// *after* receiving the caller's already-read `content` — there is no
    /// read happening in this function to bracket with a pre/post stat, so
    /// unlike the disk-read fallback below it is **not** proven to describe
    /// the same instant as `content`. This is a deliberate, scoped
    /// exception, not an oversight: every current caller of this branch
    /// (`commands::onboard`, `commands::graph`, both via
    /// `cache::parse::parse_with_cache`) builds a one-shot `CodebaseIndex`
    /// for a single CLI invocation that exits immediately after — nothing
    /// ever calls `incremental_rebuild` on that instance, and
    /// `IndexedFile.mtime_ns` has no other reader in the codebase, so the
    /// unverified stamp is inert for them. A caller that keeps the index
    /// alive across edits (`commands::serve`'s long-lived watch process) has
    /// a real TOCTOU exposure here and MUST use
    /// [`CodebaseIndex::build_with_settled_content`] instead, which proves
    /// content and mtime came from the same read via the [`SettledRead`]
    /// type rather than trusting this best-effort stamp.
    pub fn build_with_content(
        files: Vec<ScannedFile>,
        parse_results: HashMap<String, ParseResult>,
        counter: &TokenCounter,
        content: HashMap<String, String>,
    ) -> Self {
        let mut language_stats: HashMap<String, LanguageStats> = HashMap::new();
        let mut indexed_files = Vec::new();
        let mut total_tokens = 0usize;
        let mut total_bytes = 0u64;
        let mut term_frequencies = HashMap::new();

        let cap_bytes = max_file_bytes();
        for file in &files {
            // The content map is the caller's already-successful read. Only the
            // miss falls through to disk, and only that path can fail.
            //
            // The caller-provided branch has no read to bracket with a
            // before/after stat: freshness of `c` relative to the stat taken
            // here is the caller's contract, not something verifiable from
            // inside this function. The disk-read branch uses the settled
            // read/stat pair (cxpak#36 follow-up) so a mid-read edit is never
            // cached under a mismatched mtime.
            let (file_content, mtime_ns) = match content.get(&file.relative_path).cloned() {
                Some(c) => {
                    let mtime_ns = stat_fingerprint(&file.absolute_path).and_then(|(ns, _)| ns);
                    (c, mtime_ns)
                }
                None => {
                    let Some((c, mtime_ns)) =
                        read_indexable_settled(&file.absolute_path, file.size_bytes, cap_bytes)
                    else {
                        continue;
                    };
                    (c, mtime_ns)
                }
            };
            let token_count = counter.count_or_zero(&file_content);
            total_tokens += token_count;
            total_bytes += file.size_bytes;

            if let Some(lang) = &file.language {
                let stats = language_stats.entry(lang.clone()).or_insert(LanguageStats {
                    file_count: 0,
                    total_bytes: 0,
                    total_tokens: 0,
                });
                stats.file_count += 1;
                stats.total_bytes += file.size_bytes;
                stats.total_tokens += token_count;
            }

            term_frequencies.insert(
                file.relative_path.clone(),
                compute_term_frequencies(&file_content),
            );

            let parse_result = parse_results.get(&file.relative_path).cloned();
            indexed_files.push(Arc::new(IndexedFile {
                relative_path: file.relative_path.clone(),
                language: file.language.clone(),
                size_bytes: file.size_bytes,
                token_count,
                parse_result,
                content: file_content,
                mtime_ns,
            }));
        }

        Self::finish_build(
            indexed_files,
            language_stats,
            total_tokens,
            total_bytes,
            term_frequencies,
            None,
            HashMap::new(),
        )
        .0
    }

    /// Build a `CodebaseIndex` from content that is already proven to have
    /// settled against disk (cxpak#36 follow-up on the `build_with_content`
    /// TOCTOU: a caller handing in raw `(String, mtime)` pairs there has no
    /// way to prove they came from the same read, and nothing stopped a
    /// future call site from skipping the settle check).
    ///
    /// `settled` maps `relative_path` -> [`SettledRead`], whose only public
    /// constructor is [`SettledRead::from_disk`] — the stat-read-stat check
    /// cxpak#36 introduced. A caller cannot fabricate a `SettledRead` with a
    /// content/mtime pair that was never actually verified together; "is
    /// this settled?" is therefore a property the type system enforces, not
    /// a contract a doc comment merely asks callers to honor. A path missing
    /// from `settled` falls through to the same enforced disk read.
    pub fn build_with_settled_content(
        files: Vec<ScannedFile>,
        parse_results: HashMap<String, ParseResult>,
        counter: &TokenCounter,
        mut settled: HashMap<String, SettledRead>,
    ) -> Self {
        let cap_bytes = max_file_bytes();
        let artifact_files = files
            .into_iter()
            .filter_map(|file| {
                let (content, mtime_ns) = match settled.remove(&file.relative_path) {
                    Some(s) => s.into_parts(),
                    None => {
                        SettledRead::from_disk(&file.absolute_path, file.size_bytes, cap_bytes)?
                            .into_parts()
                    }
                };
                let artifacts = FileArtifacts {
                    parse_result: parse_results.get(&file.relative_path).cloned(),
                    token_count: counter.count_or_zero(&content),
                    term_frequencies: compute_term_frequencies(&content),
                };
                Some(ArtifactFile {
                    relative_path: file.relative_path,
                    language: file.language,
                    size_bytes: file.size_bytes,
                    content,
                    mtime_ns,
                    artifacts,
                    call_sites: None,
                })
            })
            .collect();
        Self::from_artifacts(artifact_files, None)
    }

    /// Assemble an index from files whose per-file artifacts are already
    /// computed (or restored from the artifact store), in input order. With
    /// `precomputed` set, the graph, PageRank and call graph are restored
    /// instead of recomputed (ADR-0210).
    pub(crate) fn from_artifacts(
        files: Vec<ArtifactFile>,
        precomputed: Option<Precomputed>,
    ) -> Self {
        Self::from_artifacts_with_call_sites(files, precomputed).0
    }

    /// [`Self::from_artifacts`], also returning the call sites computed for
    /// files that had none stored, for the caller to persist (ADR-0212).
    pub(crate) fn from_artifacts_with_call_sites(
        files: Vec<ArtifactFile>,
        precomputed: Option<Precomputed>,
    ) -> (Self, HashMap<String, CallSites>) {
        let mut language_stats: HashMap<String, LanguageStats> = HashMap::new();
        let mut indexed_files = Vec::with_capacity(files.len());
        let mut total_tokens = 0usize;
        let mut total_bytes = 0u64;
        let mut term_frequencies = HashMap::with_capacity(files.len());

        let mut call_sites = HashMap::new();
        for file in files {
            if let Some(sites) = file.call_sites {
                call_sites.insert(file.relative_path.clone(), sites);
            }
            let FileArtifacts {
                parse_result,
                token_count,
                term_frequencies: file_terms,
            } = file.artifacts;
            total_tokens += token_count;
            total_bytes += file.size_bytes;

            if let Some(lang) = &file.language {
                let stats = language_stats.entry(lang.clone()).or_insert(LanguageStats {
                    file_count: 0,
                    total_bytes: 0,
                    total_tokens: 0,
                });
                stats.file_count += 1;
                stats.total_bytes += file.size_bytes;
                stats.total_tokens += token_count;
            }

            term_frequencies.insert(file.relative_path.clone(), file_terms);
            indexed_files.push(Arc::new(IndexedFile {
                relative_path: file.relative_path,
                language: file.language,
                size_bytes: file.size_bytes,
                token_count,
                parse_result,
                content: file.content,
                mtime_ns: file.mtime_ns,
            }));
        }

        Self::finish_build(
            indexed_files,
            language_stats,
            total_tokens,
            total_bytes,
            term_frequencies,
            precomputed,
            call_sites,
        )
    }

    /// Rebuild the cached dependency graph from current files and schema.
    ///
    /// Call this after mutating `schema` post-construction to ensure the graph
    /// includes schema-aware edges.
    pub fn rebuild_graph(&mut self) {
        self.graph = crate::index::graph::build_dependency_graph(&self.files, self.schema.as_ref());
        self.call_graph = crate::intelligence::call_graph::build_call_graph(self);
        // Re-inject cross-language edges so incremental rebuilds don't lose
        // the HttpCall / FfiBinding / GrpcCall / etc. edges that were detected
        // during the original full build.
        for e in &self.cross_lang_edges {
            self.graph.add_edge(
                &e.source_file,
                &e.target_file,
                crate::index::graph::EdgeType::CrossLanguage(e.bridge_type.clone()),
            );
        }
    }

    /// Incrementally update the dependency graph for a set of `changed` files
    /// (content modifications) and `removed` files, producing a graph that is
    /// **bit-for-bit equal to a full [`rebuild_graph`]** (ADR-0166).
    ///
    /// Exactness reasoning — a per-file delta is only exact when the change
    /// cannot ripple into *unchanged* files' edges:
    /// - **Structural changes** (any removal, or a `changed` path that is not
    ///   yet a graph node, i.e. an addition) alter the path universe, so an
    ///   unchanged file's import could newly resolve to / stop resolving to the
    ///   added/removed path. The per-file delta cannot see that ripple.
    /// - **Schema present** — FK / view / function / ORM / migration / embedded
    ///   -SQL edges derive from the `SchemaIndex` and file content scans; a
    ///   per-file import delta would miss them.
    ///
    /// In either case we fall back to a full `rebuild_graph` (still far cheaper
    /// than re-parsing, which the caller already did). Otherwise — pure content
    /// modifications of existing files with no data layer — we recompute only
    /// the changed files' import edges, which is exact because every other
    /// file's edges are a pure function of unchanged inputs.
    pub fn rebuild_graph_delta(
        &mut self,
        changed: &std::collections::HashSet<String>,
        removed: &std::collections::HashSet<String>,
    ) {
        let structural = self.schema.is_some()
            || !removed.is_empty()
            || changed.iter().any(|p| !self.graph.contains_node(p))
            || {
                let indexed: std::collections::HashSet<&str> = self
                    .files
                    .iter()
                    .map(|f| f.relative_path.as_str())
                    .collect();
                changed.iter().any(|p| !indexed.contains(p.as_str()))
            };
        if structural {
            self.rebuild_graph();
            return;
        }

        // Pure content modifications, no schema → exact per-file import delta.
        for p in changed {
            self.graph.remove_edges_for(p);
        }
        let all_paths: std::collections::HashSet<&str> = self
            .files
            .iter()
            .map(|f| f.relative_path.as_str())
            .collect();
        let crate_name = crate::index::graph::detect_crate_name(&self.files);
        for p in changed {
            if let Some(file) = self.files.iter().find(|f| &f.relative_path == p) {
                for (target, edge_type) in
                    crate::index::graph::edges_for_file(file, &all_paths, crate_name.as_deref())
                {
                    self.graph.add_edge(p, &target, edge_type);
                }
            }
        }
        // Re-inject cross-language edges for the changed files (mirrors
        // `rebuild_graph`; only the changed files' cross-lang edges were dropped
        // by `remove_edges_for`, so re-adding just those keeps parity).
        for e in self
            .cross_lang_edges
            .iter()
            .filter(|e| changed.contains(&e.source_file))
        {
            self.graph.add_edge(
                &e.source_file,
                &e.target_file,
                crate::index::graph::EdgeType::CrossLanguage(e.bridge_type.clone()),
            );
        }
        // Keep the call graph consistent with the delta (mirrors `rebuild_graph`).
        self.call_graph = crate::intelligence::call_graph::build_call_graph(self);
    }

    /// Rebuild the index incrementally: re-parse only files whose mtime/size differs.
    ///
    /// The staleness check compares `(mtime_ns, size_bytes)` with `!=`, not a
    /// strict "newer than" ordering on a whole-second mtime: a same-size edit
    /// landing within the same wall-clock second as the prior index still
    /// changes the nanosecond mtime, and a `!=` comparison also catches an
    /// mtime that moves *backward* (e.g. a `git checkout`/rebase that resets
    /// mtime to an earlier value) — both were silently skipped by the old
    /// `new > old` check (cxpak#36).
    ///
    /// Steps:
    /// 1. Scan current files, compare mtime against stored IndexedFile.mtime_ns.
    /// 2. Call upsert_file() for changed/new files.
    /// 3. Call remove_file() for deleted files.
    /// 4. Call rebuild_graph() to recompute the dependency graph.
    /// 5. Recompute PageRank and test_map.
    pub fn incremental_rebuild(
        &mut self,
        current_files: &[crate::scanner::ScannedFile],
        parse_results: &std::collections::HashMap<String, crate::parser::language::ParseResult>,
        counter: &TokenCounter,
    ) {
        self.incremental_rebuild_with_reader(current_files, parse_results, counter, read_indexable)
    }

    /// [`incremental_rebuild`](Self::incremental_rebuild) with the read step
    /// injectable, for deterministic race testing of the settle check
    /// (cxpak#36 follow-up) without a timing-dependent background thread. The
    /// public `incremental_rebuild` always calls this with [`read_indexable`]
    /// itself — the injection seam exists for `#[cfg(test)]` callers only.
    fn incremental_rebuild_with_reader(
        &mut self,
        current_files: &[crate::scanner::ScannedFile],
        parse_results: &std::collections::HashMap<String, crate::parser::language::ParseResult>,
        counter: &TokenCounter,
        read: impl Fn(&std::path::Path, u64, u64) -> Option<String>,
    ) {
        let current_paths: std::collections::HashSet<String> = current_files
            .iter()
            .map(|f| f.relative_path.clone())
            .collect();

        // Remove files that no longer exist
        let to_remove: Vec<String> = self
            .files
            .iter()
            .filter(|f| !current_paths.contains(&f.relative_path))
            .map(|f| f.relative_path.clone())
            .collect();
        let mut removed: std::collections::HashSet<String> = to_remove.iter().cloned().collect();
        for path in &to_remove {
            self.remove_file(path);
        }

        // Upsert changed or new files, tracking which paths actually changed so
        // the graph can be rebuilt by edge-delta rather than from scratch.
        let mut changed: std::collections::HashSet<String> = std::collections::HashSet::new();
        for file in current_files {
            let pre_stat = stat_fingerprint(&file.absolute_path);
            let mtime_ns = pre_stat.and_then(|(ns, _)| ns);

            let needs_update = match self
                .files
                .iter()
                .find(|f| f.relative_path == file.relative_path)
            {
                None => true, // new file
                Some(existing) => match (existing.mtime_ns, mtime_ns) {
                    (Some(old), Some(new)) => new != old || file.size_bytes != existing.size_bytes,
                    _ => true, // no mtime available: always re-parse
                },
            };

            if needs_update {
                if over_cap(&file.absolute_path, file.size_bytes, max_file_bytes()) {
                    let before = self.files.len();
                    self.remove_file(&file.relative_path);
                    if self.files.len() < before {
                        removed.insert(file.relative_path.clone());
                    }
                    continue;
                }

                // Settle-check (cxpak#36 follow-up): `pre_stat` was taken
                // above, before this read; `settled_read_with` re-stats after
                // the read and returns `None` if the file changed again in
                // between. Caching `content` under `mtime_ns` in that case
                // would record a pair that matches neither the before- nor
                // after-edit disk state — skip and let the next
                // incremental_rebuild pass, which will see a fresh mismatch
                // against `existing.mtime_ns`, pick it up.
                let Some((content, mtime_ns)) =
                    settled_read_with(&file.absolute_path, pre_stat, || {
                        read(&file.absolute_path, file.size_bytes, max_file_bytes())
                    })
                else {
                    continue;
                };
                let parse_result = parse_results.get(&file.relative_path).cloned();
                self.upsert_file(
                    &file.relative_path,
                    file.language.as_deref(),
                    &content,
                    parse_result,
                    counter,
                    mtime_ns,
                );
                changed.insert(file.relative_path.clone());
            }
        }

        // Edge-delta graph rebuild (exact vs full rebuild; falls back internally
        // on structural/schema changes — ADR-0166), then warm-started PageRank
        // seeded from the current scores (ADR-0165). Conventions/test_map are
        // cheap aggregates and recomputed in full.
        self.rebuild_graph_delta(&changed, &removed);
        self.pagerank = crate::intelligence::pagerank::compute_pagerank_seeded(
            &self.graph,
            0.85,
            100,
            &self.pagerank,
        );
        let all_paths: std::collections::HashSet<String> =
            self.files.iter().map(|f| f.relative_path.clone()).collect();
        let crate_name = crate::index::graph::detect_crate_name(&self.files);
        self.test_map = crate::intelligence::test_map::build_test_map(
            &self.files,
            &all_paths,
            crate_name.as_deref(),
        );
        self.total_files = self.files.len();
    }

    /// Returns `true` if an embedding index was successfully built for this codebase.
    pub fn has_embedding_index(&self) -> bool {
        #[cfg(feature = "embeddings")]
        {
            self.embedding_index.is_some()
        }
        #[cfg(not(feature = "embeddings"))]
        {
            false
        }
    }

    /// Insert or update a single file in the index.
    ///
    /// If a file with the same `relative_path` already exists, it is replaced.
    /// Language stats and totals are recomputed.
    pub fn upsert_file(
        &mut self,
        relative_path: &str,
        language: Option<&str>,
        content: &str,
        parse_result: Option<ParseResult>,
        counter: &TokenCounter,
        mtime_ns: Option<u64>,
    ) {
        // Remove old entry if it exists (adjusts stats)
        self.remove_file(relative_path);

        let token_count = counter.count_or_zero(content);
        let size_bytes = content.len() as u64;

        if let Some(lang) = language {
            let stats = self
                .language_stats
                .entry(lang.to_string())
                .or_insert(LanguageStats {
                    file_count: 0,
                    total_bytes: 0,
                    total_tokens: 0,
                });
            stats.file_count += 1;
            stats.total_bytes += size_bytes;
            stats.total_tokens += token_count;
        }

        self.total_tokens += token_count;
        self.total_bytes += size_bytes;

        self.files.push(Arc::new(IndexedFile {
            relative_path: relative_path.to_string(),
            language: language.map(|s| s.to_string()),
            size_bytes,
            token_count,
            parse_result,
            content: content.to_string(),
            mtime_ns,
        }));

        self.total_files = self.files.len();
        self.term_frequencies
            .insert(relative_path.to_string(), compute_term_frequencies(content));
    }

    /// Remove a file from the index by relative path.
    ///
    /// Adjusts language stats and totals. No-op if the file is not present.
    ///
    /// Uses [`Vec::swap_remove`] — this is O(1) but reorders the vector.
    /// Callers holding saved `usize` indices into `self.files` must re-derive
    /// them after this call.
    pub fn remove_file(&mut self, relative_path: &str) {
        if let Some(pos) = self
            .files
            .iter()
            .position(|f| f.relative_path == relative_path)
        {
            let removed = self.files.swap_remove(pos);
            self.total_tokens = self.total_tokens.saturating_sub(removed.token_count);
            self.total_bytes = self.total_bytes.saturating_sub(removed.size_bytes);

            if let Some(lang) = &removed.language {
                if let Some(stats) = self.language_stats.get_mut(lang) {
                    stats.file_count = stats.file_count.saturating_sub(1);
                    stats.total_bytes = stats.total_bytes.saturating_sub(removed.size_bytes);
                    stats.total_tokens = stats.total_tokens.saturating_sub(removed.token_count);
                    if stats.file_count == 0 {
                        self.language_stats.remove(lang);
                    }
                }
            }

            self.total_files = self.files.len();
            self.term_frequencies.remove(relative_path);
        }
    }

    // `empty` and `is_key_file` are pure constructors/queries over the data
    // model and now live in `core_graph::index` (cxpak 3.0.0 Phase 0 de-cycle).
}

// ---------------------------------------------------------------------------
// Embedding index construction (feature-gated)
// ---------------------------------------------------------------------------

/// Maximum number of dependency / dependent names listed in a contextual header,
/// keeping the prepended prefix short and its token cost bounded.
pub const CONTEXT_HEADER_MAX_NEIGHBORS: usize = 8;

/// Build the deterministic graph-context header prepended to a file's embedded
/// text under contextual retrieval (cxpak 3.0.0, Phase D — ADR-0184, Anthropic
/// "contextual retrieval").
///
/// The header situates the symbol in the codebase before its signature so the
/// embedding captures relational meaning, not just the local token bag:
///
/// ```text
/// // file: src/api/mod.rs | depends on: config.rs, middleware.rs | used by: server.rs
/// ```
///
/// Fully deterministic and LLM-free: dependency/dependent file basenames come
/// straight from the prebuilt `DependencyGraph` (`dependencies` is a `BTreeSet`,
/// `dependents` a set-backed vec), are de-duplicated, sorted, and capped at
/// [`CONTEXT_HEADER_MAX_NEIGHBORS`]. The same index always yields the same
/// header, so the enriched embedding input is reproducible.
pub fn build_context_header(index: &CodebaseIndex, file_path: &str) -> String {
    // Neighbors are listed by basename (not relative path) to keep the header
    // short and its token cost bounded. Tradeoff: two distinct neighbors that
    // share a basename — e.g. `a/config.rs` and `b/config.rs` — collapse to a
    // single `config.rs` entry after `dedup()`, a minor semantic loss under the
    // 8-neighbor cap. This is deterministic (BTreeSet-sourced, sorted) and only
    // shapes the embedded text prefix, so it cannot desync the reproducible
    // header; disambiguating by relative path would inflate the header's token
    // cost, which the cap exists to bound. Accepted per ADR-0184 / ADR-0187.
    let basename = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();

    let mut deps: Vec<String> = index
        .graph
        .dependencies(file_path)
        .map(|set| set.iter().map(|e| basename(&e.target)).collect())
        .unwrap_or_default();
    deps.sort();
    deps.dedup();
    deps.truncate(CONTEXT_HEADER_MAX_NEIGHBORS);

    let mut used_by: Vec<String> = index
        .graph
        .dependents(file_path)
        .iter()
        .map(|e| basename(&e.target))
        .collect();
    used_by.sort();
    used_by.dedup();
    used_by.truncate(CONTEXT_HEADER_MAX_NEIGHBORS);

    let deps_str = if deps.is_empty() {
        "none".to_string()
    } else {
        deps.join(", ")
    };
    let used_by_str = if used_by.is_empty() {
        "none".to_string()
    } else {
        used_by.join(", ")
    };

    format!("// file: {file_path} | depends on: {deps_str} | used by: {used_by_str}\n")
}

/// Attempt to build an embedding index for all public symbols in the codebase.
///
/// Returns `None` on any error (missing API key, no network, etc.) so that
/// the rest of the index build always succeeds.
///
/// When `mode` is [`RelevanceMode::Active`][crate::relevance::RelevanceMode] the
/// embedded text for each symbol is prefixed with the deterministic
/// [`build_context_header`] (contextual retrieval, ADR-0184); when `Inert` the
/// bare signature is embedded, byte-identical to the pre-D1 behavior.
#[cfg(feature = "embeddings")]
pub fn build_embedding_index(
    index: &CodebaseIndex,
    repo_path: &std::path::Path,
    mode: crate::relevance::RelevanceMode,
) -> Option<crate::embeddings::EmbeddingIndex> {
    use crate::embeddings::{create_provider, EmbeddingConfig, EmbeddingIndex};

    let config = EmbeddingConfig::from_repo_root(repo_path);
    let provider = match create_provider(config.clone()) {
        Ok(p) => p,
        Err(_) => return None,
    };

    let contextual = mode.contextual();
    let symbols: Vec<(String, String)> = index
        .files
        .iter()
        .filter_map(|f| {
            f.parse_result
                .as_ref()
                .map(|pr| (f.relative_path.clone(), pr))
        })
        .flat_map(|(path, pr)| {
            // Contextual retrieval prepends the file's graph-context header once
            // per file; each symbol's embedded text becomes `header + signature`.
            let header = if contextual {
                build_context_header(index, &path)
            } else {
                String::new()
            };
            pr.symbols
                .iter()
                .filter(|s| s.visibility == crate::parser::language::Visibility::Public)
                .map(move |s| (path.clone(), format!("{header}{}", s.signature)))
        })
        .collect();

    if symbols.is_empty() {
        return None;
    }

    let mut emb_index = EmbeddingIndex::new(provider.dimensions());

    // Embed in batches.
    let batch_size = config.batch_size;
    for chunk in symbols.chunks(batch_size) {
        let texts: Vec<&str> = chunk.iter().map(|(_, sig)| sig.as_str()).collect();
        let vectors = match provider.embed_batch(&texts) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("cxpak: embedding batch failed (skipping): {e}");
                continue;
            }
        };
        for ((path, _sig), vector) in chunk.iter().zip(vectors) {
            emb_index.add(path.clone(), vector);
        }
    }

    if emb_index.is_empty() {
        None
    } else {
        Some(emb_index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::language::{Import, Symbol, Visibility};

    /// Build an index from `(path, imports)` specs (Rust files under `src/`,
    /// imports as `crate::X` strings), with a full graph.
    fn idx_with_imports(spec: &[(&str, &[&str])]) -> CodebaseIndex {
        use crate::parser::language::ParseResult;
        let mut idx = CodebaseIndex::empty();
        idx.files = spec
            .iter()
            .map(|(path, imports)| {
                Arc::new(IndexedFile {
                    relative_path: path.to_string(),
                    language: Some("rust".to_string()),
                    size_bytes: 0,
                    token_count: 0,
                    parse_result: Some(ParseResult {
                        symbols: vec![],
                        imports: imports
                            .iter()
                            .map(|s| Import {
                                source: (*s).to_string(),
                                names: vec![],
                            })
                            .collect(),
                        exports: vec![],
                    }),
                    content: String::new(),
                    mtime_ns: None,
                })
            })
            .collect();
        idx.total_files = idx.files.len();
        idx.rebuild_graph();
        idx
    }

    #[test]
    fn context_header_contains_deps_and_dependents_deterministically() {
        // a → b, a → c ; so b/c are "used by a", and a "depends on b, c".
        let idx = idx_with_imports(&[
            ("src/a.rs", &["crate::b", "crate::c"]),
            ("src/b.rs", &[]),
            ("src/c.rs", &[]),
        ]);

        let h_a = build_context_header(&idx, "src/a.rs");
        assert!(
            h_a.contains("file: src/a.rs"),
            "header names the file: {h_a}"
        );
        assert!(
            h_a.contains("depends on: b.rs, c.rs"),
            "a depends on b,c: {h_a}"
        );
        assert!(h_a.contains("used by: none"), "a has no dependents: {h_a}");

        let h_b = build_context_header(&idx, "src/b.rs");
        assert!(
            h_b.contains("depends on: none"),
            "b depends on nothing: {h_b}"
        );
        assert!(h_b.contains("used by: a.rs"), "b is used by a: {h_b}");

        // Deterministic: same index ⇒ byte-identical header across calls.
        assert_eq!(h_a, build_context_header(&idx, "src/a.rs"));
        assert_eq!(h_b, build_context_header(&idx, "src/b.rs"));
    }

    #[test]
    fn rebuild_graph_delta_content_modify_equals_full() {
        use crate::parser::language::Import;
        let mut delta = idx_with_imports(&[
            ("src/a.rs", &["crate::b"]),
            ("src/b.rs", &[]),
            ("src/c.rs", &[]),
        ]);
        // Modify a's imports b → c (content change, a is already a node, no schema).
        if let Some(f) = delta
            .files
            .iter_mut()
            .find(|f| f.relative_path == "src/a.rs")
        {
            Arc::make_mut(f).parse_result.as_mut().unwrap().imports = vec![Import {
                source: "crate::c".to_string(),
                names: vec![],
            }];
        }
        let mut changed = std::collections::HashSet::new();
        changed.insert("src/a.rs".to_string());
        delta.rebuild_graph_delta(&changed, &std::collections::HashSet::new());

        let full = idx_with_imports(&[
            ("src/a.rs", &["crate::c"]),
            ("src/b.rs", &[]),
            ("src/c.rs", &[]),
        ]);
        assert_eq!(delta.graph.edges, full.graph.edges);
        assert_eq!(delta.graph.reverse_edges, full.graph.reverse_edges);
    }

    #[test]
    fn rebuild_graph_delta_removal_falls_back_to_full() {
        let mut delta = idx_with_imports(&[("src/a.rs", &["crate::b"]), ("src/b.rs", &[])]);
        delta.files.retain(|f| f.relative_path != "src/b.rs"); // remove b
        let mut removed = std::collections::HashSet::new();
        removed.insert("src/b.rs".to_string());
        delta.rebuild_graph_delta(&std::collections::HashSet::new(), &removed);

        // b is gone → a's `crate::b` no longer resolves → no edge, same as full.
        let full = idx_with_imports(&[("src/a.rs", &["crate::b"])]);
        assert_eq!(delta.graph.edges, full.graph.edges);
        assert_eq!(delta.graph.reverse_edges, full.graph.reverse_edges);
    }

    #[test]
    fn rebuild_graph_delta_with_schema_falls_back_to_full() {
        use crate::schema::SchemaIndex;
        let empty_schema = SchemaIndex {
            tables: HashMap::new(),
            views: HashMap::new(),
            functions: HashMap::new(),
            orm_models: HashMap::new(),
            migrations: Vec::new(),
        };
        let mut delta = idx_with_imports(&[("src/a.rs", &["crate::b"]), ("src/b.rs", &[])]);
        delta.schema = Some(empty_schema.clone());
        delta.rebuild_graph();
        let mut changed = std::collections::HashSet::new();
        changed.insert("src/a.rs".to_string());
        // schema.is_some() → full-rebuild fallback path.
        delta.rebuild_graph_delta(&changed, &std::collections::HashSet::new());

        let mut full = idx_with_imports(&[("src/a.rs", &["crate::b"]), ("src/b.rs", &[])]);
        full.schema = Some(empty_schema);
        full.rebuild_graph();
        assert_eq!(delta.graph.edges, full.graph.edges);
    }

    #[test]
    fn rebuild_graph_delta_reinjects_cross_language_edges() {
        use crate::index::graph::{BridgeType, EdgeType};
        use crate::intelligence::cross_lang::CrossLangEdge;
        let edge = CrossLangEdge {
            source_file: "src/a.rs".to_string(),
            source_symbol: "call".to_string(),
            source_language: "rust".to_string(),
            target_file: "src/b.rs".to_string(),
            target_symbol: "handler".to_string(),
            target_language: "rust".to_string(),
            bridge_type: BridgeType::HttpCall,
        };

        let mut delta = idx_with_imports(&[("src/a.rs", &["crate::b"]), ("src/b.rs", &[])]);
        delta.cross_lang_edges = vec![edge.clone()];
        delta.rebuild_graph(); // inject the cross-lang edge into the baseline graph
        let mut changed = std::collections::HashSet::new();
        changed.insert("src/a.rs".to_string());
        // Delta drops src/a.rs's outgoing edges (import + cross-lang) and must
        // re-inject the cross-language edge for the changed file.
        delta.rebuild_graph_delta(&changed, &std::collections::HashSet::new());

        let mut full = idx_with_imports(&[("src/a.rs", &["crate::b"]), ("src/b.rs", &[])]);
        full.cross_lang_edges = vec![edge];
        full.rebuild_graph();

        assert_eq!(delta.graph.edges, full.graph.edges);
        assert_eq!(delta.graph.reverse_edges, full.graph.reverse_edges);
        assert!(
            delta
                .graph
                .edges
                .get("src/a.rs")
                .unwrap()
                .iter()
                .any(|e| matches!(e.edge_type, EdgeType::CrossLanguage(_))),
            "the cross-language edge must survive the per-file delta"
        );
    }

    #[test]
    fn test_codebase_index_cross_lang_field() {
        // A two-file fixture: TypeScript calling fetch and Python exposing
        // a matching Flask route. The build should populate cross_lang_edges
        // and inject a CrossLanguage(HttpCall) edge into the graph.
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();

        let ts = dir.path().join("frontend/api.ts");
        std::fs::create_dir_all(ts.parent().unwrap()).unwrap();
        std::fs::write(&ts, r#"function load() { return fetch("/api/users"); }"#).unwrap();

        let py = dir.path().join("backend/users.py");
        std::fs::create_dir_all(py.parent().unwrap()).unwrap();
        std::fs::write(
            &py,
            "from fastapi import FastAPI\n@app.get(\"/api/users\")\ndef get_users():\n    return []\n",
        )
        .unwrap();

        let files = vec![
            ScannedFile {
                relative_path: "frontend/api.ts".into(),
                absolute_path: ts,
                language: Some("typescript".into()),
                size_bytes: 50,
            },
            ScannedFile {
                relative_path: "backend/users.py".into(),
                absolute_path: py,
                language: Some("python".into()),
                size_bytes: 50,
            },
        ];
        let index = CodebaseIndex::build(files, HashMap::new(), &counter);
        assert!(
            !index.cross_lang_edges.is_empty(),
            "expected at least one cross-lang edge"
        );
        assert!(index
            .cross_lang_edges
            .iter()
            .any(|e| matches!(e.bridge_type, crate::index::graph::BridgeType::HttpCall)));

        // The edge should also live in the dependency graph.
        let deps = index.graph.dependencies("frontend/api.ts");
        assert!(deps.is_some(), "expected outgoing edges from api.ts");
        let has_cross_lang = deps
            .unwrap()
            .iter()
            .any(|e| matches!(e.edge_type, crate::index::graph::EdgeType::CrossLanguage(_)));
        assert!(
            has_cross_lang,
            "graph should contain the CrossLanguage edge"
        );
    }

    #[test]
    fn test_is_key_file() {
        assert!(CodebaseIndex::is_key_file("README.md"));
        assert!(CodebaseIndex::is_key_file("Cargo.toml"));
        assert!(CodebaseIndex::is_key_file("src/main.rs"));
        assert!(CodebaseIndex::is_key_file("cmd/server/main.go"));
        assert!(CodebaseIndex::is_key_file("Dockerfile"));
        assert!(!CodebaseIndex::is_key_file("src/utils/helper.rs"));
        assert!(!CodebaseIndex::is_key_file("tests/test_foo.py"));
    }

    #[test]
    fn test_find_symbol_case_insensitive() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let file_path = dir.path().join("test.rs");
        std::fs::write(&file_path, "pub fn MyFunc() {}").unwrap();
        let files = vec![ScannedFile {
            relative_path: "test.rs".into(),
            absolute_path: file_path,
            language: Some("rust".into()),
            size_bytes: 18,
        }];
        let mut parse_results = HashMap::new();
        parse_results.insert(
            "test.rs".into(),
            ParseResult {
                symbols: vec![Symbol {
                    name: "MyFunc".into(),
                    kind: crate::parser::language::SymbolKind::Function,
                    visibility: Visibility::Public,
                    signature: "pub fn MyFunc()".into(),
                    body: "{}".into(),
                    start_line: 1,
                    end_line: 1,
                }],
                imports: vec![],
                exports: vec![],
            },
        );
        let index = CodebaseIndex::build(files, parse_results, &counter);

        let matches = index.find_symbol("myfunc");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0].1.name, "MyFunc");

        let no_match = index.find_symbol("nonexistent");
        assert!(no_match.is_empty());
    }

    #[test]
    fn test_find_content_matches() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let file_path = dir.path().join("test.rs");
        std::fs::write(&file_path, "fn hello_world() {}").unwrap();
        let files = vec![ScannedFile {
            relative_path: "test.rs".into(),
            absolute_path: file_path,
            language: Some("rust".into()),
            size_bytes: 20,
        }];
        let index = CodebaseIndex::build(files, HashMap::new(), &counter);

        let matches = index.find_content_matches("hello_world");
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0], "test.rs");

        let no_match = index.find_content_matches("xyz_not_found");
        assert!(no_match.is_empty());
    }

    #[test]
    fn test_all_public_symbols() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let file_path = dir.path().join("test.rs");
        std::fs::write(&file_path, "pub fn foo() {} fn bar() {}").unwrap();
        let files = vec![ScannedFile {
            relative_path: "test.rs".into(),
            absolute_path: file_path,
            language: Some("rust".into()),
            size_bytes: 27,
        }];
        let mut parse_results = HashMap::new();
        parse_results.insert(
            "test.rs".into(),
            ParseResult {
                symbols: vec![
                    Symbol {
                        name: "foo".into(),
                        kind: crate::parser::language::SymbolKind::Function,
                        visibility: Visibility::Public,
                        signature: "pub fn foo()".into(),
                        body: "{}".into(),
                        start_line: 1,
                        end_line: 1,
                    },
                    Symbol {
                        name: "bar".into(),
                        kind: crate::parser::language::SymbolKind::Function,
                        visibility: Visibility::Private,
                        signature: "fn bar()".into(),
                        body: "{}".into(),
                        start_line: 1,
                        end_line: 1,
                    },
                ],
                imports: vec![],
                exports: vec![],
            },
        );
        let index = CodebaseIndex::build(files, parse_results, &counter);
        let public = index.all_public_symbols();
        assert_eq!(public.len(), 1);
        assert_eq!(public[0].1.name, "foo");
    }

    #[test]
    fn test_all_imports() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let file_path = dir.path().join("test.rs");
        std::fs::write(&file_path, "use std::io;").unwrap();
        let files = vec![ScannedFile {
            relative_path: "test.rs".into(),
            absolute_path: file_path,
            language: Some("rust".into()),
            size_bytes: 12,
        }];
        let mut parse_results = HashMap::new();
        parse_results.insert(
            "test.rs".into(),
            ParseResult {
                symbols: vec![],
                imports: vec![Import {
                    source: "std::io".into(),
                    names: vec!["io".into()],
                }],
                exports: vec![],
            },
        );
        let index = CodebaseIndex::build(files, parse_results, &counter);
        let imports = index.all_imports();
        assert_eq!(imports.len(), 1);
        assert_eq!(imports[0].1.source, "std::io");
    }

    #[test]
    fn test_language_stats() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp1 = dir.path().join("a.rs");
        let fp2 = dir.path().join("b.rs");
        let fp3 = dir.path().join("c.py");
        std::fs::write(&fp1, "fn a() {}").unwrap();
        std::fs::write(&fp2, "fn b() {}").unwrap();
        std::fs::write(&fp3, "def c(): pass").unwrap();
        let files = vec![
            ScannedFile {
                relative_path: "a.rs".into(),
                absolute_path: fp1,
                language: Some("rust".into()),
                size_bytes: 9,
            },
            ScannedFile {
                relative_path: "b.rs".into(),
                absolute_path: fp2,
                language: Some("rust".into()),
                size_bytes: 9,
            },
            ScannedFile {
                relative_path: "c.py".into(),
                absolute_path: fp3,
                language: Some("python".into()),
                size_bytes: 13,
            },
        ];
        let index = CodebaseIndex::build(files, HashMap::new(), &counter);
        assert_eq!(index.language_stats["rust"].file_count, 2);
        assert_eq!(index.language_stats["python"].file_count, 1);
        assert_eq!(index.total_files, 3);
    }

    #[test]
    fn test_upsert_file_adds_new() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("a.rs");
        std::fs::write(&fp, "fn a() {}").unwrap();
        let files = vec![ScannedFile {
            relative_path: "a.rs".into(),
            absolute_path: fp,
            language: Some("rust".into()),
            size_bytes: 9,
        }];
        let mut index = CodebaseIndex::build(files, HashMap::new(), &counter);
        assert_eq!(index.files.len(), 1);

        index.upsert_file("b.rs", Some("rust"), "fn b() {}", None, &counter, None);
        assert_eq!(index.files.len(), 2);
        assert_eq!(index.total_files, 2);
        let b = index
            .files
            .iter()
            .find(|f| f.relative_path == "b.rs")
            .unwrap();
        assert!(b.content.contains("fn b()"));
    }

    #[test]
    fn test_upsert_file_updates_existing() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("a.rs");
        std::fs::write(&fp, "fn a() {}").unwrap();
        let files = vec![ScannedFile {
            relative_path: "a.rs".into(),
            absolute_path: fp,
            language: Some("rust".into()),
            size_bytes: 9,
        }];
        let mut index = CodebaseIndex::build(files, HashMap::new(), &counter);

        index.upsert_file(
            "a.rs",
            Some("rust"),
            "fn a_v2() { /* updated */ }",
            None,
            &counter,
            None,
        );
        assert_eq!(index.files.len(), 1);
        assert!(index.files[0].content.contains("a_v2"));
    }

    #[test]
    fn test_remove_file() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp1 = dir.path().join("a.rs");
        let fp2 = dir.path().join("b.rs");
        std::fs::write(&fp1, "fn a() {}").unwrap();
        std::fs::write(&fp2, "fn b() {}").unwrap();
        let files = vec![
            ScannedFile {
                relative_path: "a.rs".into(),
                absolute_path: fp1,
                language: Some("rust".into()),
                size_bytes: 9,
            },
            ScannedFile {
                relative_path: "b.rs".into(),
                absolute_path: fp2,
                language: Some("rust".into()),
                size_bytes: 9,
            },
        ];
        let mut index = CodebaseIndex::build(files, HashMap::new(), &counter);
        assert_eq!(index.files.len(), 2);

        index.remove_file("a.rs");
        assert_eq!(index.files.len(), 1);
        assert_eq!(index.total_files, 1);
        assert_eq!(index.files[0].relative_path, "b.rs");
    }

    #[test]
    fn test_remove_file_adjusts_language_stats() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp1 = dir.path().join("a.rs");
        let fp2 = dir.path().join("b.py");
        std::fs::write(&fp1, "fn a() {}").unwrap();
        std::fs::write(&fp2, "def b(): pass").unwrap();
        let files = vec![
            ScannedFile {
                relative_path: "a.rs".into(),
                absolute_path: fp1,
                language: Some("rust".into()),
                size_bytes: 9,
            },
            ScannedFile {
                relative_path: "b.py".into(),
                absolute_path: fp2,
                language: Some("python".into()),
                size_bytes: 13,
            },
        ];
        let mut index = CodebaseIndex::build(files, HashMap::new(), &counter);
        assert!(index.language_stats.contains_key("rust"));
        assert!(index.language_stats.contains_key("python"));

        index.remove_file("a.rs");
        // rust stats should be removed entirely (0 files)
        assert!(!index.language_stats.contains_key("rust"));
        assert!(index.language_stats.contains_key("python"));
    }

    #[test]
    fn test_remove_nonexistent_is_noop() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("a.rs");
        std::fs::write(&fp, "fn a() {}").unwrap();
        let files = vec![ScannedFile {
            relative_path: "a.rs".into(),
            absolute_path: fp,
            language: Some("rust".into()),
            size_bytes: 9,
        }];
        let mut index = CodebaseIndex::build(files, HashMap::new(), &counter);
        let orig_tokens = index.total_tokens;
        let orig_bytes = index.total_bytes;

        index.remove_file("nonexistent.rs");
        assert_eq!(index.files.len(), 1);
        assert_eq!(index.total_tokens, orig_tokens);
        assert_eq!(index.total_bytes, orig_bytes);
    }

    #[test]
    fn test_term_frequencies_built_during_index() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("api.rs");
        std::fs::write(&fp, "fn handle_request() { let rate = get_rate_limit(); }").unwrap();
        let files = vec![ScannedFile {
            relative_path: "api.rs".into(),
            absolute_path: fp,
            language: Some("rust".into()),
            size_bytes: 55,
        }];
        let index = CodebaseIndex::build(files, HashMap::new(), &counter);
        let tf = index
            .term_frequencies
            .get("api.rs")
            .expect("should have tf for api.rs");
        assert!(tf.get("handle").unwrap_or(&0) > &0);
        assert!(tf.get("request").unwrap_or(&0) > &0);
        assert!(tf.get("rate").unwrap_or(&0) > &0);
    }

    #[test]
    fn test_term_frequencies_empty_file() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("empty.rs");
        std::fs::write(&fp, "").unwrap();
        let files = vec![ScannedFile {
            relative_path: "empty.rs".into(),
            absolute_path: fp,
            language: Some("rust".into()),
            size_bytes: 0,
        }];
        let index = CodebaseIndex::build(files, HashMap::new(), &counter);
        let tf = index
            .term_frequencies
            .get("empty.rs")
            .expect("should have tf entry");
        assert!(tf.is_empty());
    }

    #[test]
    fn test_term_frequencies_with_build_with_content() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("test.rs");
        std::fs::write(&fp, "").unwrap();
        let files = vec![ScannedFile {
            relative_path: "test.rs".into(),
            absolute_path: fp,
            language: Some("rust".into()),
            size_bytes: 30,
        }];
        let mut content_map = HashMap::new();
        content_map.insert(
            "test.rs".to_string(),
            "fn hello_world() { hello(); world(); }".to_string(),
        );
        let index = CodebaseIndex::build_with_content(files, HashMap::new(), &counter, content_map);
        let tf = index.term_frequencies.get("test.rs").unwrap();
        assert_eq!(*tf.get("hello").unwrap_or(&0), 2);
        assert_eq!(*tf.get("world").unwrap_or(&0), 2);
    }

    #[test]
    fn test_term_frequencies_updated_on_upsert() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("a.rs");
        std::fs::write(&fp, "fn old() {}").unwrap();
        let files = vec![ScannedFile {
            relative_path: "a.rs".into(),
            absolute_path: fp,
            language: Some("rust".into()),
            size_bytes: 11,
        }];
        let mut index = CodebaseIndex::build(files, HashMap::new(), &counter);
        assert!(index.term_frequencies["a.rs"].contains_key("old"));
        index.upsert_file(
            "a.rs",
            Some("rust"),
            "fn new_func() {}",
            None,
            &counter,
            None,
        );
        assert!(!index.term_frequencies["a.rs"].contains_key("old"));
        assert!(index.term_frequencies["a.rs"].contains_key("new"));
    }

    #[test]
    fn test_term_frequencies_cleaned_on_remove() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("a.rs");
        std::fs::write(&fp, "fn test() {}").unwrap();
        let files = vec![ScannedFile {
            relative_path: "a.rs".into(),
            absolute_path: fp,
            language: Some("rust".into()),
            size_bytes: 12,
        }];
        let mut index = CodebaseIndex::build(files, HashMap::new(), &counter);
        assert!(index.term_frequencies.contains_key("a.rs"));
        index.remove_file("a.rs");
        assert!(!index.term_frequencies.contains_key("a.rs"));
    }

    #[test]
    fn test_term_frequencies_camel_case_splitting() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("api.rs");
        std::fs::write(&fp, "fn handleRequest() { getResponse(); }").unwrap();
        let files = vec![ScannedFile {
            relative_path: "api.rs".into(),
            absolute_path: fp,
            language: Some("rust".into()),
            size_bytes: 40,
        }];
        let index = CodebaseIndex::build(files, HashMap::new(), &counter);
        let tf = index.term_frequencies.get("api.rs").unwrap();
        assert!(
            tf.get("handle").unwrap_or(&0) > &0,
            "should split handleRequest into handle"
        );
        assert!(
            tf.get("request").unwrap_or(&0) > &0,
            "should split handleRequest into request"
        );
        assert!(
            tf.get("get").unwrap_or(&0) > &0,
            "should split getResponse into get"
        );
        assert!(
            tf.get("response").unwrap_or(&0) > &0,
            "should split getResponse into response"
        );
    }

    // --- split_identifier edge cases ---

    #[test]
    fn test_split_identifier_snake_case() {
        let parts = split_identifier("rate_limit_check");
        assert_eq!(parts, vec!["rate", "limit", "check"]);
    }

    #[test]
    fn test_split_identifier_single_char_segments() {
        // Single-char segments are kept by split_identifier itself;
        // callers (compute_term_frequencies, tokenize) filter len < 2.
        let parts = split_identifier("a_b_cd");
        assert_eq!(parts, vec!["a", "b", "cd"]);
    }

    #[test]
    fn test_split_identifier_all_caps() {
        let parts = split_identifier("API");
        // Each uppercase letter is a camelCase boundary, so A|P|I → ["a","p","i"]
        assert_eq!(parts, vec!["a", "p", "i"]);
    }

    #[test]
    fn test_split_identifier_mixed_caps_and_numbers() {
        let parts = split_identifier("handle2Request");
        // "handle2" stays together (no uppercase boundary), then "Request" splits
        assert_eq!(parts, vec!["handle2", "request"]);
    }

    #[test]
    fn test_split_identifier_empty_string() {
        let parts = split_identifier("");
        assert!(parts.is_empty());
    }

    #[test]
    fn test_split_identifier_leading_underscores() {
        let parts = split_identifier("__private_field");
        assert_eq!(parts, vec!["private", "field"]);
    }

    #[test]
    fn test_compute_term_frequencies_filters_short_parts() {
        // "a_b" splits into ["a", "b"], both len=1, so neither should appear
        let freqs = compute_term_frequencies("a_b x_y");
        assert!(
            freqs.is_empty(),
            "single-char parts should be filtered: {:?}",
            freqs
        );
    }

    /// This test is intentionally FAILING until Task 4 implements `build_with_content`
    /// properly.  The stub ignores the content map and falls back to `build()`, which
    /// reads the file from disk.  Once the real implementation is in place the content
    /// map is used directly and no disk read occurs, causing the test to pass.
    #[test]
    fn test_build_with_content_uses_provided_content() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let file_path = dir.path().join("test.rs");
        // Write one string to disk — the implementation must NOT return this.
        std::fs::write(&file_path, "fn disk_version() {}").unwrap();

        let files = vec![ScannedFile {
            relative_path: "test.rs".into(),
            absolute_path: file_path,
            language: Some("rust".into()),
            size_bytes: 20,
        }];

        // Provide DIFFERENT content via the content map.  A correct implementation
        // must use this string rather than reading from disk.
        let mut content_map = HashMap::new();
        content_map.insert(
            "test.rs".to_string(),
            "fn memory_version() { /* extra content here */ }".to_string(),
        );

        let index = CodebaseIndex::build_with_content(files, HashMap::new(), &counter, content_map);

        assert_eq!(index.files.len(), 1);
        assert!(
            index.files[0].content.contains("memory_version"),
            "build_with_content should use provided content, not read from disk. Got: {}",
            index.files[0].content
        );
        assert!(
            !index.files[0].content.contains("disk_version"),
            "build_with_content should NOT read from disk when content is provided. Got: {}",
            index.files[0].content
        );
    }

    #[test]
    fn test_index_co_changes_empty_by_default() {
        let counter = TokenCounter::new();
        let index = CodebaseIndex::build(vec![], HashMap::new(), &counter);
        assert!(index.co_changes.is_empty());
    }

    #[test]
    fn test_indexed_file_has_mtime_from_disk() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("a.rs");
        std::fs::write(&fp, "fn a() {}").unwrap();
        let files = vec![ScannedFile {
            relative_path: "a.rs".into(),
            absolute_path: fp,
            language: Some("rust".into()),
            size_bytes: 9,
        }];
        let index = CodebaseIndex::build(files, HashMap::new(), &counter);
        assert!(
            index.files[0].mtime_ns.is_some(),
            "mtime_ns should be populated from disk"
        );
    }

    #[test]
    fn test_stat_fingerprint_detects_mtime_and_size_changes() {
        // Deterministic test for the settle-check's building block (cxpak#36
        // TOCTOU follow-up): two stats of the same, unmodified file must
        // compare equal, and a stat taken after either the mtime or the size
        // changes must compare unequal to one taken before.
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("a.rs");
        std::fs::write(&fp, "fn a() {}").unwrap();

        let before = stat_fingerprint(&fp);
        assert!(before.is_some(), "a freshly-written file must be stat'able");
        let before_again = stat_fingerprint(&fp);
        assert_eq!(
            before, before_again,
            "two stats of an unmodified file must agree"
        );

        // Re-write with the same byte size so only the mtime, not the size,
        // changes -- the exact dimension #36 itself is about. Sleep past a
        // whole second so the bump is visible even on filesystems with only
        // whole-second mtime resolution (this test must not depend on the
        // nanosecond precision it is itself validating).
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(&fp, "fn b() {}").unwrap();
        let after_same_size_edit = stat_fingerprint(&fp);
        assert_ne!(
            before, after_same_size_edit,
            "a changed mtime with unchanged size must not compare equal"
        );

        std::fs::write(&fp, "fn a() { 1 }").unwrap();
        let after_size_change = stat_fingerprint(&fp);
        assert_ne!(
            after_same_size_edit, after_size_change,
            "a changed size must not compare equal"
        );

        let missing = dir.path().join("does-not-exist.rs");
        assert_eq!(
            stat_fingerprint(&missing),
            None,
            "a nonexistent path must stat to None"
        );
    }

    #[test]
    fn test_read_indexable_settled_returns_content_and_mtime_when_unchanged() {
        // Happy-path regression for the settled read/stat pair introduced to
        // close the cxpak#36 TOCTOU: when nothing changes around the read,
        // behavior must be identical to the unguarded read it replaced.
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("a.rs");
        std::fs::write(&fp, "fn a() {}").unwrap();

        let result = read_indexable_settled(&fp, 9, max_file_bytes());
        let (content, mtime_ns) = result.expect("settled read must succeed when nothing races it");
        assert_eq!(content, "fn a() {}");
        assert!(mtime_ns.is_some());
    }

    #[test]
    fn test_read_indexable_settled_returns_none_on_mid_read_edit() {
        // Deterministic race test (review follow-up on cxpak#36): rather than
        // hope a background thread wins a timing race, the read step is
        // injected as a closure that mutates the file -- same byte size,
        // different content -- WHILE it runs. The pre-stat was taken before
        // this closure; the post-stat happens after it returns, so the
        // mutation deterministically lands inside the settle-check window on
        // every run, not just the lucky ones.
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("a.rs");
        std::fs::write(&fp, "fn a() {}").unwrap();

        let result = read_indexable_settled_with(&fp, 9, max_file_bytes(), |path, size, cap| {
            let content = read_indexable(path, size, cap);
            std::thread::sleep(std::time::Duration::from_millis(1100));
            std::fs::write(path, "fn b() {}").unwrap();
            content
        });

        assert_eq!(
            result, None,
            "a file that changes between the pre- and post-read stat must not be cached"
        );
    }

    const W: u64 = 50_000_000;
    const NOW: u64 = 1_000_000_000_000;

    #[test]
    fn test_mtime_tick_wait_skips_far_future() {
        assert_eq!(mtime_tick_wait(NOW + W + 1, NOW, W), 0);
        assert_eq!(mtime_tick_wait(NOW + 3_600_000_000_000, NOW, W), 0);
        assert_eq!(mtime_tick_wait(u64::MAX, NOW, W), 0);
    }

    #[test]
    fn test_mtime_tick_wait_waits_on_small_future_skew() {
        let wait = mtime_tick_wait(NOW + 1_000_000, NOW, W);
        assert!(wait > 0 && wait <= 2 * W, "wait={wait}");
        assert_eq!(wait, 1_000_000 + W);
        assert_eq!(mtime_tick_wait(NOW + W, NOW, W), 2 * W);
    }

    #[test]
    fn test_mtime_tick_wait_fresh_file_waits_full_window() {
        assert_eq!(mtime_tick_wait(NOW, NOW, W), W);
    }

    #[test]
    fn test_mtime_tick_wait_mid_window() {
        assert_eq!(mtime_tick_wait(NOW - 20_000_000, NOW, W), 30_000_000);
    }

    #[test]
    fn test_mtime_tick_wait_skips_files_older_than_window() {
        assert_eq!(mtime_tick_wait(NOW - W - 1, NOW, W), 0);
        assert_eq!(mtime_tick_wait(NOW - W, NOW, W), 0);
        assert!(!wait_out_mtime_tick(0));
    }

    #[test]
    fn test_read_indexable_settled_catches_same_tick_same_size_edit() {
        // The mid-read edit lands immediately after the previous write -- no
        // sleep -- so on a coarse-mtime filesystem it usually gets the SAME
        // mtime as the pre-stat, and with the same byte size the pre/post
        // comparison alone cannot see it. Before the tick wait this failed on
        // roughly half the iterations on ext4; repeat so a regression shows.
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("a.rs");
        for _ in 0..20 {
            std::fs::write(&fp, "fn b() {}").unwrap();
            let result =
                read_indexable_settled_with(&fp, 9, max_file_bytes(), |path, size, cap| {
                    let content = read_indexable(path, size, cap);
                    std::fs::write(path, "fn c() {}").unwrap();
                    content
                });
            assert_eq!(
                result, None,
                "a same-tick, same-size edit during the read must not be cached"
            );
        }
    }

    #[test]
    fn test_incremental_rebuild_drops_file_that_grows_past_cap() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("a.rs");
        std::fs::write(&fp, "fn a() {}").unwrap();
        let mut file = ScannedFile {
            relative_path: "a.rs".into(),
            absolute_path: fp.clone(),
            language: Some("rust".into()),
            size_bytes: 9,
        };
        let mut index = CodebaseIndex::build(vec![file.clone()], HashMap::new(), &counter);
        assert_eq!(index.total_files, 1);

        file.size_bytes = max_file_bytes() + 1;
        std::fs::write(&fp, "// ok\n".repeat(file.size_bytes as usize / 6 + 1)).unwrap();
        index.incremental_rebuild(&[file], &HashMap::new(), &counter);
        assert_eq!(index.total_files, 0);
    }

    #[test]
    fn test_incremental_rebuild_never_indexed_oversized_file_is_no_removal() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let file = ScannedFile {
            relative_path: "big.rs".into(),
            absolute_path: dir.path().join("big.rs"),
            language: Some("rust".into()),
            size_bytes: max_file_bytes() + 1,
        };
        let mut index = CodebaseIndex::build(vec![], HashMap::new(), &counter);
        // Only a full graph rebuild drops this edge.
        index
            .graph
            .add_edge("x.rs", "y.rs", graph::EdgeType::Import);

        index.incremental_rebuild(&[file], &HashMap::new(), &counter);
        assert!(index.graph.contains_node("x.rs"));
    }

    #[test]
    fn test_incremental_rebuild_skips_file_that_changes_mid_read() {
        // Deterministic race test for `incremental_rebuild` itself (review
        // follow-up on cxpak#36): injects the same kind of mid-read mutation
        // via `incremental_rebuild_with_reader`'s test-only seam, and asserts
        // the public behavior a caller actually observes -- the file's
        // cached content and mtime are left exactly as they were before this
        // pass, so a later pass (seeing a fresh mismatch) tries again, rather
        // than silently adopting content that raced the read.
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("a.rs");
        std::fs::write(&fp, "fn a() {}").unwrap();
        let file = ScannedFile {
            relative_path: "a.rs".into(),
            absolute_path: fp.clone(),
            language: Some("rust".into()),
            size_bytes: 9,
        };

        let mut index = CodebaseIndex::build(vec![file.clone()], HashMap::new(), &counter);
        let original_content = index.files[0].content.clone();
        let original_mtime_ns = index.files[0].mtime_ns;

        // Bump the mtime forward (same byte size) so `needs_update` is true
        // and `incremental_rebuild` actually attempts a read this pass.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(&fp, "fn b() {}").unwrap();

        index.incremental_rebuild_with_reader(
            &[file],
            &HashMap::new(),
            &counter,
            |path, size, cap| {
                let content = read_indexable(path, size, cap);
                // Mutate again (same size) while "reading" -- lands between
                // the pre-stat `incremental_rebuild` already took and the
                // post-stat the settle check takes after this closure
                // returns.
                std::fs::write(path, "fn c() {}").unwrap();
                content
            },
        );

        assert_eq!(
            index.files[0].content, original_content,
            "a mid-read edit must not be cached as this pass's content"
        );
        assert_eq!(
            index.files[0].mtime_ns, original_mtime_ns,
            "nor must its mtime advance, so a later pass still sees a mismatch and retries"
        );
    }

    #[test]
    fn test_incremental_rebuild_removes_deleted_file() {
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp_a = dir.path().join("a.rs");
        let fp_b = dir.path().join("b.rs");
        std::fs::write(&fp_a, "fn a() {}").unwrap();
        std::fs::write(&fp_b, "fn b() {}").unwrap();
        let files = vec![
            ScannedFile {
                relative_path: "a.rs".into(),
                absolute_path: fp_a.clone(),
                language: Some("rust".into()),
                size_bytes: 9,
            },
            ScannedFile {
                relative_path: "b.rs".into(),
                absolute_path: fp_b,
                language: Some("rust".into()),
                size_bytes: 9,
            },
        ];
        let mut index = CodebaseIndex::build(files, HashMap::new(), &counter);
        assert_eq!(index.files.len(), 2);

        // Simulate b.rs deleted: only pass a.rs in current_files
        let current = vec![ScannedFile {
            relative_path: "a.rs".into(),
            absolute_path: fp_a,
            language: Some("rust".into()),
            size_bytes: 9,
        }];
        index.incremental_rebuild(&current, &HashMap::new(), &counter);
        assert_eq!(index.files.len(), 1);
        assert_eq!(index.files[0].relative_path, "a.rs");
    }

    #[test]
    fn test_incremental_rebuild_reparses_when_existing_mtime_missing() {
        // When the stored IndexedFile has no mtime (e.g. loaded from a cache
        // that didn't record one), the `needs_update` match falls into its
        // wildcard arm and must always force a re-parse, regardless of what
        // the freshly-scanned file's mtime turns out to be.
        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("a.rs");
        std::fs::write(&fp, "fn old() {}").unwrap();
        let files = vec![ScannedFile {
            relative_path: "a.rs".into(),
            absolute_path: fp.clone(),
            language: Some("rust".into()),
            size_bytes: 11,
        }];
        let mut index = CodebaseIndex::build(files, HashMap::new(), &counter);
        assert!(
            index.files[0].mtime_ns.is_some(),
            "precondition: disk build populates mtime"
        );
        Arc::make_mut(&mut index.files[0]).mtime_ns = None;

        let current = vec![ScannedFile {
            relative_path: "a.rs".into(),
            absolute_path: fp,
            language: Some("rust".into()),
            size_bytes: 11,
        }];
        index.incremental_rebuild(&current, &HashMap::new(), &counter);
        assert!(
            index.files[0].mtime_ns.is_some(),
            "the wildcard re-parse arm must have run upsert_file, repopulating mtime_ns from disk"
        );
    }

    #[cfg(feature = "embeddings")]
    #[test]
    fn test_build_embedding_index_no_public_symbols_returns_none() {
        // create_provider succeeds (api_key_env is left empty so no environment
        // variable is required), but the index has no files/symbols at all —
        // must short-circuit to None before ever attempting to embed anything.
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join(".cxpak.json"),
            r#"{"embeddings": {"provider": "openai", "api_key_env": "", "base_url": "http://127.0.0.1:1", "dimensions": 4}}"#,
        )
        .unwrap();
        let index = CodebaseIndex::empty();
        let result =
            build_embedding_index(&index, dir.path(), crate::relevance::RelevanceMode::Inert);
        assert!(
            result.is_none(),
            "an index with no symbols must yield no embedding index"
        );
    }

    #[cfg(feature = "embeddings")]
    #[test]
    fn test_build_embedding_index_success_bare_and_contextual() {
        // Spin up a loopback-only fake OpenAI-compatible embeddings endpoint so
        // the full success path (provider construction, symbol collection,
        // batch embedding, and index population) runs without any real network
        // access or model download. Exercised under both RelevanceMode::Inert
        // (bare signature embedded) and RelevanceMode::Active (contextual
        // header prepended), since both branches live in the same function.
        use tiny_http::{Response, Server};

        let server = Server::http("127.0.0.1:0").expect("failed to bind local HTTP server");
        let port = server
            .server_addr()
            .to_ip()
            .expect("server_addr is not an IP")
            .port();
        let _handle = std::thread::spawn(move || {
            for request in server.incoming_requests() {
                let body = serde_json::json!({
                    "data": [{"embedding": [0.1_f32, 0.2, 0.3, 0.4]}]
                });
                let response = Response::from_string(body.to_string()).with_header(
                    tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                        .expect("valid header"),
                );
                let _ = request.respond(response);
            }
        });

        let counter = TokenCounter::new();
        let dir = tempfile::TempDir::new().unwrap();
        let fp = dir.path().join("api.rs");
        std::fs::write(&fp, "pub fn handle_request() {}").unwrap();
        let files = vec![ScannedFile {
            relative_path: "api.rs".into(),
            absolute_path: fp,
            language: Some("rust".into()),
            size_bytes: 27,
        }];
        let mut parse_results = HashMap::new();
        parse_results.insert(
            "api.rs".to_string(),
            ParseResult {
                symbols: vec![Symbol {
                    name: "handle_request".into(),
                    kind: crate::parser::language::SymbolKind::Function,
                    visibility: Visibility::Public,
                    signature: "pub fn handle_request()".into(),
                    body: "{}".into(),
                    start_line: 1,
                    end_line: 1,
                }],
                imports: vec![],
                exports: vec![],
            },
        );
        let index = CodebaseIndex::build(files, parse_results, &counter);

        std::fs::write(
            dir.path().join(".cxpak.json"),
            format!(
                r#"{{"embeddings": {{"provider": "openai", "api_key_env": "", "base_url": "http://127.0.0.1:{port}", "dimensions": 4, "batch_size": 64}}}}"#
            ),
        )
        .unwrap();

        let bare =
            build_embedding_index(&index, dir.path(), crate::relevance::RelevanceMode::Inert)
                .expect(
                "bare-mode embedding index should build successfully against the local fake server",
            );
        assert!(
            !bare.is_empty(),
            "successful embed_batch must populate the index"
        );
        assert_eq!(bare.len(), 1);

        let contextual =
            build_embedding_index(&index, dir.path(), crate::relevance::RelevanceMode::Active)
                .expect("contextual-mode embedding index should build successfully");
        assert!(!contextual.is_empty());
        assert_eq!(contextual.len(), 1);
    }

    // ── #40: an unread file is not an empty one ───────────────────────────
    //
    // `read_to_string(..).unwrap_or_default()` collapsed four states into one
    // empty string: a permission error, a non-UTF-8 encoding, a file over any
    // sane size, and a file that is genuinely empty. The first three then
    // entered the index carrying real `size_bytes` and zero tokens, and `serve`
    // hashed that emptiness into the stat-index under the file's real
    // (mtime, size) key — so the emptiness stuck across later good reads.
    //
    // `an_empty_file_is_still_indexed` is the control that keeps the fix from
    // being "skip more things": the whole point is telling the fourth state
    // apart from the first three, not lumping it in with them.

    fn scanned(dir: &std::path::Path, rel: &str, bytes: &[u8]) -> ScannedFile {
        let abs = dir.join(rel);
        if let Some(parent) = abs.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&abs, bytes).unwrap();
        ScannedFile {
            relative_path: rel.to_string(),
            absolute_path: abs,
            language: Some("rust".to_string()),
            size_bytes: bytes.len() as u64,
        }
    }

    fn built(files: Vec<ScannedFile>) -> CodebaseIndex {
        CodebaseIndex::build(files, HashMap::new(), &TokenCounter::new())
    }

    #[test]
    fn a_non_utf8_file_is_skipped_not_indexed_as_empty() {
        let tmp = tempfile::tempdir().unwrap();
        // 0xFF is not valid UTF-8 anywhere, so `read_to_string` fails with
        // InvalidData on every platform — no permission bits, no root caveat.
        let bad = scanned(tmp.path(), "src/latin1.rs", b"let s = \"caf\xFF\";\n");
        let good = scanned(tmp.path(), "src/ok.rs", b"fn main() {}\n");
        let idx = built(vec![bad, good]);

        let paths: Vec<&str> = idx.files.iter().map(|f| f.relative_path.as_str()).collect();
        assert!(
            !paths.contains(&"src/latin1.rs"),
            "a file cxpak could not read must not enter the index at all — got {paths:?}"
        );
        assert!(
            paths.contains(&"src/ok.rs"),
            "the control must not pass by indexing nothing — got {paths:?}"
        );
    }

    #[test]
    fn an_unreadable_file_does_not_contribute_to_the_totals() {
        let tmp = tempfile::tempdir().unwrap();
        let bad = scanned(tmp.path(), "src/latin1.rs", b"\xFF\xFE\xFD\xFC\xFB\n");
        let good = scanned(tmp.path(), "src/ok.rs", b"fn main() {}\n");
        let good_bytes = good.size_bytes;
        let idx = built(vec![bad, good]);

        assert_eq!(idx.total_files, 1, "the skipped file must not be counted");
        assert_eq!(
            idx.total_bytes, good_bytes,
            "counting bytes for content cxpak never read is the inconsistency this fixes: \
             real size_bytes beside zero tokens"
        );
        assert_eq!(
            idx.language_stats.get("rust").map(|s| s.file_count),
            Some(1),
            "per-language stats must not count it either"
        );
    }

    #[test]
    fn an_empty_file_is_still_indexed() {
        let tmp = tempfile::tempdir().unwrap();
        let empty = scanned(tmp.path(), "src/empty.rs", b"");
        let idx = built(vec![empty]);

        let paths: Vec<&str> = idx.files.iter().map(|f| f.relative_path.as_str()).collect();
        assert!(
            paths.contains(&"src/empty.rs"),
            "an empty file was read successfully and IS empty; skipping it would re-merge the \
             two states this change exists to separate — got {paths:?}"
        );
        assert_eq!(idx.total_files, 1);
    }

    #[test]
    fn the_cap_is_applied_to_the_declared_size_before_the_file_is_read() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("small.rs");
        std::fs::write(&path, b"fn main() {}\n").unwrap();

        // The file is tiny; the DECLARED size is over the cap. If the cap were
        // applied to what was read rather than to the stat, this would return
        // Some — and a multi-GB file would already be in memory by then.
        assert!(
            read_indexable(&path, 10_000_000, 1_000).is_none(),
            "the cap must be decided from size_bytes, before the read"
        );
        assert_eq!(
            read_indexable(&path, 13, 1_000).as_deref(),
            Some("fn main() {}\n"),
            "a file under the cap must still be read"
        );
    }

    #[test]
    fn the_cap_takes_the_default_for_absent_zero_and_unparseable_values() {
        const DEFAULT: u64 = 5 * 1024 * 1024;
        assert_eq!(parse_cap(None), DEFAULT, "absent");
        assert_eq!(parse_cap(Some("")), DEFAULT, "empty");
        assert_eq!(parse_cap(Some("  ")), DEFAULT, "whitespace");
        assert_eq!(parse_cap(Some("banana")), DEFAULT, "unparseable");
        assert_eq!(parse_cap(Some("-1")), DEFAULT, "negative");
        assert_eq!(
            parse_cap(Some("0")),
            DEFAULT,
            "zero must not disable the cap — a limit that silently becomes infinite is the \
             failure being guarded against, not a way to opt out of it"
        );
        assert_eq!(parse_cap(Some("4096")), 4096, "a usable value is honoured");
        assert_eq!(parse_cap(Some(" 4096 ")), 4096, "and is trimmed");
    }

    #[test]
    fn a_content_map_hit_is_not_re_read_from_disk() {
        // build_with_content's fallback is the second read the issue thread
        // found: skipping at the caller landed on the same default one frame
        // down. A file whose content the caller already supplied must be
        // indexed from that content even when the path on disk is unreadable.
        let tmp = tempfile::tempdir().unwrap();
        let f = scanned(tmp.path(), "src/latin1.rs", b"\xFF\xFE\n");
        let mut content = HashMap::new();
        content.insert("src/latin1.rs".to_string(), "fn decoded() {}\n".to_string());
        let idx = CodebaseIndex::build_with_content(
            vec![f],
            HashMap::new(),
            &TokenCounter::new(),
            content,
        );

        let paths: Vec<&str> = idx.files.iter().map(|f| f.relative_path.as_str()).collect();
        assert!(
            paths.contains(&"src/latin1.rs"),
            "the caller's successful read is the content; only a MISS may fall through to disk \
             — got {paths:?}"
        );
    }

    #[test]
    fn a_content_map_miss_falls_through_and_still_skips_an_unreadable_file() {
        // The other half of the fallback: a miss DOES go to disk, and that read
        // is the one the issue thread found landing on the same empty default
        // one frame below the caller.
        let tmp = tempfile::tempdir().unwrap();
        let bad = scanned(tmp.path(), "src/latin1.rs", b"\xFF\xFE\n");
        let good = scanned(tmp.path(), "src/ok.rs", b"fn main() {}\n");
        let idx = CodebaseIndex::build_with_content(
            vec![bad, good],
            HashMap::new(),
            &TokenCounter::new(),
            HashMap::new(),
        );

        let paths: Vec<&str> = idx.files.iter().map(|f| f.relative_path.as_str()).collect();
        assert!(
            !paths.contains(&"src/latin1.rs"),
            "an unreadable file must not survive the content-map miss — got {paths:?}"
        );
        assert!(paths.contains(&"src/ok.rs"), "control — got {paths:?}");
    }

    #[test]
    fn an_incremental_rebuild_does_not_upsert_an_unreadable_file_as_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let good = scanned(tmp.path(), "src/ok.rs", b"fn main() {}\n");
        let mut idx = built(vec![good.clone()]);
        assert_eq!(
            idx.total_files, 1,
            "premise: the index starts with one file"
        );

        let bad = scanned(tmp.path(), "src/latin1.rs", b"\xFF\xFE\xFD\n");
        idx.incremental_rebuild(&[good, bad], &HashMap::new(), &TokenCounter::new());

        let paths: Vec<&str> = idx.files.iter().map(|f| f.relative_path.as_str()).collect();
        assert!(
            !paths.contains(&"src/latin1.rs"),
            "the incremental path reads too, and had the same default — got {paths:?}"
        );
        assert!(paths.contains(&"src/ok.rs"), "control — got {paths:?}");
    }

    /// ADR-0210: `compute_file_artifacts` is the single source of per-file
    /// work — it must produce exactly what an index build stores for the file.
    #[test]
    fn compute_file_artifacts_matches_index_build() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        let source = "use std::fmt;\n\n/// Adds.\npub fn add_numbers(a: i32, b: i32) -> i32 {\n    a + b\n}\n\npub struct Point { pub x: i32 }\n";
        std::fs::write(root.join("src/lib.rs"), source).unwrap();
        git2::Repository::init(root).unwrap();

        let index = crate::commands::serve::build_index(root).unwrap();
        let built = index
            .files
            .iter()
            .find(|f| f.relative_path == "src/lib.rs")
            .expect("src/lib.rs indexed");

        let registry = crate::parser::LanguageRegistry::new();
        let counter = TokenCounter::new();
        let art = compute_file_artifacts(source, Some("rust"), &registry, &counter);

        assert_eq!(art.token_count, built.token_count);
        assert_eq!(
            serde_json::to_value(&art.parse_result).unwrap(),
            serde_json::to_value(&built.parse_result).unwrap()
        );
        assert!(art.parse_result.is_some(), "rust must parse");
        assert_eq!(&art.term_frequencies, &index.term_frequencies["src/lib.rs"]);
    }

    #[test]
    fn compute_file_artifacts_unknown_language_has_no_parse() {
        let registry = crate::parser::LanguageRegistry::new();
        let counter = TokenCounter::new();
        let art = compute_file_artifacts("plain words here", None, &registry, &counter);
        assert!(art.parse_result.is_none());
        assert_eq!(art.token_count, counter.count_or_zero("plain words here"));
        assert_eq!(
            art.term_frequencies,
            compute_term_frequencies("plain words here")
        );
    }
}
