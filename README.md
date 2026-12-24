# cxpak

![Rust](https://img.shields.io/badge/Rust-1.96+-orange.svg)
![CI](https://github.com/Barnett-Studios/cxpak/actions/workflows/ci.yml/badge.svg)
![Crates.io](https://img.shields.io/crates/v/cxpak)
![Downloads](https://img.shields.io/crates/d/cxpak)
![License](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)

**Context plane · Active** — under development; the surface still moves.
See the [component map](https://github.com/Barnett-Studios) for how this fits the rest.

**Spends CPU cycles so you don't spend tokens.**

cxpak indexes your codebase using tree-sitter across 44 languages, builds a typed dependency graph, and produces token-budgeted context bundles that give LLMs a briefing packet instead of a flashlight in a dark room. It understands your code's architecture, conventions, risk profile, and data layer -- then packs exactly what the LLM needs, nothing more.

## What it looks like

`cxpak visual` renders a self-contained single-page dashboard -- three modes, inlined D3, **zero external assets, works offline**. Nineteen built-in colour palettes and a Cmd+K command palette over every file, symbol, and view. Every number on the page traces to a real computation; click any risk to see its exact derivation.

<p align="center">
<img src="docs/images/overview.png" alt="Overview" width="100%">
</p>

<p align="center"><em>Overview -- a needle health dial and genome bars, ranked top risks, a proven Signals feed, and the Repo-DNA fingerprint barcode.</em></p>

<details>
<summary>Explore -- one spatial canvas, Dependencies and Risk lenses</summary>
<img src="docs/images/explore.png" alt="Explore -- risk treemap coloured by within-repo percentile" width="100%">
</details>

<details>
<summary>History -- the architecture timeline, scrubbed commit by commit</summary>
<img src="docs/images/history.png" alt="History -- architecture timeline" width="100%">
</details>

## Install

```bash
brew install Barnett-Studios/tap/cxpak   # macOS/Linux
cargo install cxpak                      # any platform, incl. Windows
```

On Windows, `cargo install cxpak` works, or download the prebuilt
`cxpak-x86_64-pc-windows-msvc.zip` from the [latest release](https://github.com/Barnett-Studios/cxpak/releases/latest).

Linux release binaries (`x86_64`/`aarch64-unknown-linux-gnu`) target **glibc 2.28+** — Debian 10+,
Ubuntu 18.04+, RHEL 8+, Amazon Linux 2023, built with [`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild)
so the floor is pinned rather than inherited from whatever the CI runner's own glibc happens to be
(.github#20).

## Docker

Docker is a first-class deployment option — useful anywhere you want a reproducible, isolated install without managing a Rust toolchain: CI pipelines, sandboxed servers, Windows machines, or air-gapped environments.

### Official image (recommended)

Multi-arch (`amd64` / `arm64`) images are published to GitHub Container Registry on every release — no build, no Rust toolchain, no source checkout:

```bash
docker run --rm -v "$(pwd):/repo" ghcr.io/barnett-studios/cxpak overview .
```

Pin a tag or an immutable digest for reproducible deploys:

```bash
docker run --rm -v "$(pwd):/repo" ghcr.io/barnett-studios/cxpak:3.1.0 overview .
docker run --rm -v "$(pwd):/repo" ghcr.io/barnett-studios/cxpak@sha256:<digest> overview .
```

Images are signed with [cosign](https://github.com/sigstore/cosign) (keyless) and carry SBOM + build-provenance attestations. Verify before deploying:

```bash
cosign verify ghcr.io/barnett-studios/cxpak:3.1.0 \
  --certificate-identity-regexp '^https://github.com/Barnett-Studios/cxpak/' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

### From source

```bash
docker build -t cxpak .
```

Builds the full default feature set from your local checkout. First build is slow (candle ML deps); subsequent builds reuse a cached dependency layer.

### Self-hosted / air-gapped

[`Dockerfile.standalone`](Dockerfile.standalone) fetches the pre-built release binary, verifies its SHA-256 checksum, and packages it into an `ubuntu:24.04` runtime — no source checkout or Rust toolchain required. All base images and the downloaded binary are digest-pinned for reproducible builds.

All three build-args are **required** — the build fails immediately if any is omitted, so you can never accidentally produce a stale or mismatched image. Checksums are available on the [releases page](https://github.com/Barnett-Studios/cxpak/releases).

```bash
# SHA-256 values are per-release — copy the two for VERSION from the releases page.
docker build -f Dockerfile.standalone \
  --build-arg VERSION=3.1.0 \
  --build-arg SHA256_AMD64=<cxpak-x86_64-unknown-linux-gnu checksum> \
  --build-arg SHA256_ARM64=<cxpak-aarch64-unknown-linux-gnu checksum> \
  -t cxpak:3.1.0 .
```

### Usage

The container runs as a non-root user; the embedding model weights (~30 MB, downloaded on first use) live under `/home/cxpak/.cxpak` — mount a named volume there to persist them across runs.

**macOS / Linux:**
```bash
# One-shot command
docker run --rm -v "$(pwd):/repo" ghcr.io/barnett-studios/cxpak overview .

# HTTP server (--bind 0.0.0.0 required to reach the container from the host;
# --token is mandatory when binding to a non-loopback address)
docker run -d -p 3000:3000 \
  -v "$(pwd):/repo" \
  -v cxpak-models:/home/cxpak/.cxpak \
  ghcr.io/barnett-studios/cxpak serve --bind 0.0.0.0 --token mysecret .

# MCP — stdio only, one repo per instance (see note below)
docker run --rm -i -v "$(pwd):/repo" ghcr.io/barnett-studios/cxpak serve --mcp .
```

**Windows (PowerShell):**
```powershell
# One-shot command
docker run --rm -v ${PWD}:/repo ghcr.io/barnett-studios/cxpak overview .

# HTTP server
docker run -d -p 3000:3000 `
  -v ${PWD}:/repo `
  -v cxpak-models:/home/cxpak/.cxpak `
  ghcr.io/barnett-studios/cxpak serve --bind 0.0.0.0 --token mysecret .

# Verify (use curl.exe — PowerShell's curl alias does not work here)
curl.exe http://localhost:3000/health

# MCP — stdio only, one repo per instance (see note below)
docker run --rm -i -v ${PWD}:/repo ghcr.io/barnett-studios/cxpak serve --mcp .
```

Replace `mysecret` with any non-empty secret of your choice. `/health` is open (GET) as a liveness probe; every other endpoint requires the bearer token when one is set (with no `--token`, on a loopback bind, all routes are open):
```bash
curl http://localhost:3000/health                                        # no auth required
curl -X POST -H "Authorization: Bearer mysecret" http://localhost:3000/v1/conventions
```

> **HTTP vs MCP:** These are two separate transports — you cannot use the HTTP server as an MCP endpoint.
>
> **MCP scope:** Each MCP instance indexes exactly one repository — the path passed at startup (`.` in the examples above, which maps to the mounted `/repo`). To serve multiple repos simultaneously, run one container per repo and register each in your MCP client config. The HTTP server has the same single-repo scope.

## Quick start

```bash
# See your codebase the way an LLM should
cxpak overview .

# Trace a symbol through the dependency graph
cxpak trace "handle_request" .

# Generate an interactive dashboard
cxpak visual --visual-type dashboard .

# Get a guided reading order for onboarding
cxpak onboard .
```

## Use with AI tools

### Claude Code / Cursor (MCP)

Add to `.mcp.json` in your project root:

```json
{
  "mcpServers": {
    "cxpak": {
      "command": "cxpak",
      "args": ["serve", "--mcp", "."]
    }
  }
}
```

Your AI tool gets five intent-parameterized tools; each selects a capability via a required `op` argument. `cxpak_context` (`op: "context"`) is the main entry point -- one call, optimal context:

| Intent tool | Capabilities (via `op`) |
|----------|-------|
| **`cxpak_context`** | `context`, `retrieval`, `search`, `overview`, `stats`, `briefing`, `pack_context`, `context_for_task` |
| **`cxpak_graph`** | `graph` (`nodes`/`node`/`neighbors`/`path`/`subgraph`), `trace`, `blast_radius`, `call_graph`, `dead_code`, `api_surface`, `data_flow`, `cross_lang`, `predict` |
| **`cxpak_data`** | `data` (indexed / live schema) |
| **`cxpak_review`** | `review`, `diff`, `verify` |
| **`cxpak_insight`** | `health`, `risks`, `architecture`, `conventions`, `security_surface`, `drift`, `visual`, `onboard` |

<!-- advertised-tool-names: exempt — this paragraph's subject IS the pre-3.0 names, so naming
     them is its job. The exemption is declared here rather than hardcoded in the test, so moving
     or deleting this paragraph removes the exemption with it. -->
The v2.x per-tool names (`cxpak_auto_context`, `cxpak_health`, ...) remain callable as deprecated aliases; **`tools/list` does not advertise them**, so a client that builds its callable set from the advertised surface will not find them. No removal release is set. See [`docs/MIGRATION-3.0.md`](docs/MIGRATION-3.0.md).

On large repositories, `cxpak serve --mcp` answers the MCP `initialize` handshake immediately and builds the index in the background -- fixing the startup timeout. Tool calls that arrive before the index is ready get a graceful retry status, then byte-identical results once it is built.

**Shared index server (macOS/Linux, ADR-0214).** Concurrent `cxpak serve --mcp` sessions on the same repo share one resident index instead of each holding their own. The first session that needs the index starts a detached server (the same binary, re-exec'd) on a per-user private Unix socket; later sessions attach to it and tool results are byte-identical to the in-process ones. The server exits after 10 minutes with no clients. Any problem at the start of a session (no socket, version or build mismatch, a different `CXPAK_MAX_FILE_BYTES`/`CXPAK_PG_DSN`/`CXPAK_MYSQL_DSN`/`HOME`, a different value of the embeddings `api_key_env` variable, a different `.cxpak.json`) makes the session index in-process exactly as before. Once a session is attached it never builds an index of its own: a slow request is awaited while the server answers a status check, and a server that stops answering or closes the connection, a reply above 64 MiB, or the request limit gives the call a tool error; the next call reconnects, starting a new server if needed. Over MCP and HTTP, `call_graph` keeps 128 KiB of each list and reports how many entries it left out. Environment: `CXPAK_INDEX_SERVER=off` disables it; `CXPAK_INDEX_SERVER_IDLE_SECS` (default 600) sets the idle exit; `CXPAK_INDEX_SERVER_REQ_TIMEOUT_SECS` (default 1800) is the overall limit for one forwarded request; `CXPAK_INDEX_SERVER_SPAWN_WAIT_SECS` (default 10) bounds the wait for a freshly spawned server; `CXPAK_INDEX_SERVER_LOCK_WAIT_SECS` (default 3) bounds the wait for the spawn lock. Each of these last three takes a whole number of seconds from 1 to 604800 (a larger number is cut to 604800 and any other value means the default, both reported on stderr). While a call runs, `ping` is answered and further lines wait behind it: at most 4096 lines and at most 16 MiB of text, whichever is reached first. A request beyond that gets the JSON-RPC error -32000 at once; wait for answers before sending more. The server's log is `cxpak-<id>.log` in the private run directory (`$XDG_RUNTIME_DIR/cxpak-<uid>`, else the per-user temp dir on macOS or `~/.cache/cxpak/cxpak-<uid>`). Windows always indexes in-process.

### Claude Code Plugin

```
/plugin install cxpak
```

Auto-triggers on architecture questions and change reviews. Slash commands: `/cxpak:overview`, `/cxpak:trace`, `/cxpak:diff`, `/cxpak:clean`.

### HTTP Server

```bash
cxpak serve .                          # port 3000
cxpak serve --token my-secret .        # with Bearer auth on /v1/ endpoints
cxpak watch .                          # file watcher with hot index
```

### LSP

```bash
cxpak lsp .                            # stdio, works with any LSP client
```

Request parameters of the `cxpak/*` methods (all optional unless the method needs one). A listed parameter with a value of the wrong type is an error; a parameter a method does not list is ignored. `focus` is a path prefix (`src/a` also matches `src/ab`); a trailing slash (`src/a/`) limits it to a folder.

| Method | Parameters |
|---|---|
| `cxpak/health` | none |
| `cxpak/conventions` | `category`, `strength`, `tokens` |
| `cxpak/blastRadius` | `files` or `file` (required), `depth` (default 3), `focus` |
| `cxpak/overview` | `focus` |
| `cxpak/trace` | `target` (required), `focus` |
| `cxpak/search` | `pattern` (required, matched against paths), `limit` (default 20), `focus` |
| `cxpak/diff` | `git_ref` (or `ref`), `focus`, `tokens` (budget for diff text), `review`, `max_files`, `max_bytes_per_file` |
| `cxpak/apiSurface` | `focus`, `include` (`all`, `symbols`, `routes`), `tokens` |
| `cxpak/deadCode` | `focus`, `workspace`, `limit` |
| `cxpak/callGraph` | `target` (file or symbol substring; unknown is an error), `depth` (hops, default 1, needs `target`), `focus`, `workspace` (both ends inside it) |
| `cxpak/graph` | `op` (required), `id`, `from`, `to`, `direction`, `seeds`, `depth` |
| `cxpak/retrieval` | `op` (required), `query`, `symbol`, `seeds`, `depth`, `limit` |
| `cxpak/predict` | `files` (required), `depth` (default 3), `focus` |
| `cxpak/drift` | `save_baseline`, `focus` |
| `cxpak/securitySurface` | `focus` |
| `cxpak/dataFlow` | `symbol` (required), `sink`, `depth`, `focus` |

`params` may be left out, `null` or `{}`. `limit` is a whole number from 0 to 2^64-1: 0 returns no entries and a number above the total returns all of them; a negative or fractional number, or a larger one such as `1e30`, is an error.

`cxpak/callGraph` and `cxpak/deadCode` return at most 128 KiB of entries. A cut response adds `truncated`, `omitted` and `hint`.

On MCP, a declared parameter of the wrong type is an error, except `tokens`: an unparseable value selects the default budget. MCP `call_graph` with an unknown `target` is an error.

CodeLens, hover, diagnostics, workspace symbols, plus 16 custom `cxpak/*` methods. Supports `didOpen`/`didChange`/`didClose` for in-editor reactivity.

## Core capabilities

### Auto Context

`cxpak_context` (`op: "context"`) is the primary entry point. Give it a task and token budget; it returns exactly what the LLM needs.

The pipeline: query expansion with domain-specific synonyms, relevance scoring over **6 deterministic signals** (keyword, symbol, path, domain, import proximity, PageRank) fused with **Reciprocal Rank Fusion (RRF)** -- the default ranking as of 3.0.0, measured +164% recall over the prior weighted-sum on a 31-PR benchmark and deterministic across processes -- then seed selection, noise filtering, test/schema/blast-radius enrichment, progressive degradation (Full > Trimmed > Documented > Signature > Stub), and per-file annotations explaining why each file was included. Embeddings are an optional 7th signal (see [Embeddings](#embeddings)).

Every response starts with a Repository DNA section -- a ~1000 token convention summary so the LLM knows how your team writes code before it sees any.

### Intelligence

| Feature | What it does |
|---------|-------------|
| **Health Score** | Composite metric across conventions, test coverage, churn stability, coupling, cycles, dead code |
| **Risk Ranking** | Files ranked by churn x blast radius x test gap -- the ones most likely to cause problems |
| **Architecture** | Per-module coupling, cohesion, circular dependencies, boundary violations, god files |
| **Blast Radius** | Change impact: direct dependents, transitive dependents, test files, schema dependents, each with risk scores |
| **Change Prediction** | Structural + historical (180-day co-change) + call-graph signals, confidence 0.3--0.9 |
| **Architecture Drift** | Compare against stored baselines; auto-saves snapshots for trend tracking |
| **Dead Code** | Symbols with zero callers, ranked by importance (PageRank x visibility) |
| **Call Graph** | Cross-file call edges with Exact/Approximate confidence levels |
| **Security Surface** | Unprotected endpoints, secrets, SQL injection, validation gaps, exposure scores across 12 frameworks |
| **Data Flow** | Trace values source-to-sink through the call graph; reports module/language/security boundary crossings |
| **Cross-Language** | HTTP, FFI, gRPC, GraphQL, shared schema, and exec bridges between languages |

### Visual Intelligence

Six interactive views, self-contained HTML with D3.js. No build step, no CDN.

```bash
cxpak visual --visual-type dashboard .
cxpak visual --visual-type architecture .
cxpak visual --visual-type risk .
cxpak visual --visual-type flow --symbol handle_request .
cxpak visual --visual-type timeline .
cxpak visual --visual-type diff --files "src/api.rs,src/db.rs" .
```

Export formats: HTML, Mermaid, SVG, PNG, C4 DSL, JSON.

Layout engine: Sugiyama method with SCC condensation, barycenter crossing minimization, Brandes-Kopf coordinate assignment, and 7+/-2 cognitive clustering.

### Conventions

Extracts a quantified convention profile from what your team actually does: naming, imports, error handling, dependencies, testing, visibility, function length, git health. Each pattern has counts, percentages, and strength labels (Convention >= 90%, Trend >= 70%, Mixed).

`cxpak_review` (`op: "verify"`) checks code changes against observed conventions -- only flags violations in changed lines. `cxpak conventions export/diff` enables CI drift detection with SHA256 checksums.

### Onboarding

```bash
cxpak onboard .
```

Generates a dependency-ordered reading guide: files topologically sorted, grouped into phases by module, ordered by PageRank. Each file lists key symbols to focus on and an estimated reading time.

## Language support (44)

**Full extraction** (functions, classes, methods, imports, exports):
Rust, TypeScript, JavaScript, Python, Java, Go, C, C++, Ruby, C#, Swift, Kotlin, Bash, PHP, Dart, Scala, Lua, Luau, Elixir, Zig, Haskell, Groovy, Objective-C, R, Julia, OCaml, MATLAB, Clojure

**Structural extraction** (selectors, keys, blocks):
CSS, SCSS, Markdown, JSON, YAML, TOML, Dockerfile, HCL/Terraform, Protobuf, Svelte, Makefile, HTML, GraphQL, XML

**Database DSLs:** SQL, Prisma

## Data layer awareness

cxpak understands your data layer and uses it to build a richer dependency graph:

- **Schema detection** -- SQL DDL, Prisma, Django, SQLAlchemy, TypeORM, ActiveRecord
- **Migration sequences** -- Rails, Alembic, Flyway, Django, Knex, Prisma, Drizzle
- **Embedded SQL linking** -- inline SQL in application code creates edges to table definitions
- **Column-level lineage** -- impact traced at column granularity: "alter `users.email`" resolves to the specific queries, ORM models, endpoints, and tests that reference that column, and a different column's blast excludes the email-only files
- **Live database introspection** -- connect to a running Postgres or MySQL and index the live schema, then compute drift against the schema the code declares. Pure-Rust rustls drivers (no OpenSSL), **read-only**, and the DSN is **never logged or persisted**. Off by default; enabled with the `data-introspect` build feature
- **Typed edge types** -- Import, ForeignKey, ViewReference, EmbeddedSql, OrmModel, MigrationSequence, ColumnReference, CrossLanguage, and more. Each edge carries a confidence marker; heuristic (inferred) edges are labeled so a regex guess is never mistaken for a structurally proven dependency

## Graph query and export

Query the typed dependency graph directly -- five primitives (`nodes`, `node`, `neighbors`, `path`, `subgraph`), identical across MCP, HTTP, LSP, and CLI. Edges carry a typed `edge_type` and a confidence marker; inferred (heuristic) edges are surfaced as such. `nodes` enumerates every valid id with no arguments -- the way to discover ids (they're repo-relative file paths) before calling the others; `subgraph` reports any seed that isn't a real node in `unknown_seeds` rather than echoing it back as one.

```bash
cxpak graph nodes .
cxpak graph neighbors --id src/index/graph.rs .
cxpak graph path --from src/main.rs --to src/output/mod.rs .
cxpak graph subgraph --seeds src/scanner/mod.rs,src/parser/mod.rs --depth 2 .
```

Export the graph to **Cypher** (Neo4j) or **GraphML** (Gephi, yEd, NetworkX) with the same honest typed edges and per-edge confidence:

```bash
cxpak visual --format cypher .
cxpak visual --format graphml .
```

## Embeddings

Semantic similarity is an **optional** 7th scoring signal, **opt-in** via `.cxpak.json`. Without that config the default 6 deterministic signals are used and **no model is downloaded**. When configured, cxpak uses either local inference with all-MiniLM-L6-v2 (~30 MB, downloaded on first use) or a remote provider -- OpenAI, Voyage AI, or Cohere with your own key. On `cxpak serve --mcp` the embedding index is built in the background, off the startup path, so it never delays the MCP handshake; if it fails, cxpak falls back to the 6 deterministic signals.

Minimal local config:

```json
{ "embeddings": { "provider": "local" } }
```

## WASM plugin loader — a skeleton, not a working SDK

**You cannot extend cxpak with a WASM plugin today.** `PluginLoader::load()` verifies the module's
checksum, compiles it, instantiates it, and then returns `guest function binding not yet
implemented`. The WIT bridge that would make a guest function callable does not exist, so no plugin
code has ever run.

The `plugins` feature is therefore excluded from `default` — a stock `cargo install cxpak` does not
build it, and the plugin management commands are behind the same gate. What is built out is the
loading path: a manifest with SHA-256 verification before compilation, a 10 MiB module cap, a 64 MiB
memory limiter, and a 10 s epoch deadline. Treat none of it as a security boundary until the bridge
lands and the gaps in [`SECURITY.md`](SECURITY.md#the-wasm-plugin-loader-does-not-run-plugins) are
closed — [#42](https://github.com/Barnett-Studios/cxpak/issues/42).

## Workspace support

For monorepos: `--workspace packages/api` scopes scanning to a subdirectory while keeping the full repo as the git root.

## Excluding files

Scanning honours `.gitignore` and, on top of it, an optional `.cxpakignore` at the
repository root. It takes the same syntax as `.gitignore`:

```gitignore
# Generated code
generated/
*.generated.ts

# Large test fixtures
tests/fixtures/large/
```

Use it for files that belong in the repository but not in the context pack —
generated output, vendored trees, fixtures — or to skip a single file that a
grammar parses badly. `.cxpakignore.example` in this repo is a starting point.

Files whose name marks them as credentials (`.env`, `id_rsa`, `deploy_key` and
others) are never read. The security surface (HTTP, MCP, LSP) names the committed
ones in `skipped_credential_files`, sorted by path and without a limit:

```json
"skipped_credential_files": [
  { "path": "deploy/deploy_key", "reason": "credential_name" }
]
```

Only files tracked by git are listed, including tracked files that an ignore rule
covers and those of checked-out submodules. If the repository cannot be read by
git, every skipped file is listed. `.cxpakignore`, `--workspace` and `focus` apply.
A tracked file in a folder that is never scanned, such as `vendor/` or `build/`, is
listed with git but not without it.

## Caching

Per-file artifacts (parse result, token count, term frequencies) are cached in `.cxpak/cache/artifacts.json`, each keyed on the SHA-256 of the bytes it was computed from, so a restart re-does work only for files whose content changed (ADR-0210). The derived graph/PageRank/call graph cache is keyed on a fingerprint of the same fresh hashes plus `HEAD`. Each entry also holds the per-function call sites the call graph needs, so a post-commit start does not re-parse unchanged files. On a post-commit `cxpak serve --mcp` start the index becomes ready with the previous snapshot's conventions and co-changes (`conventions_status: StalePending`), mines the current commit's in the background and republishes them as `Fresh` with no action needed (ADR-0212). Both invalidate automatically when tree-sitter grammar versions change, use atomic writes with advisory locking for concurrent processes, and are safe to delete. `cxpak clean .` to reset.

## Rust client (non-default `client` feature)

Rust callers can talk to a cxpak MCP server through the official client rather than
hand-rolling an rmcp session. It is **off by default**, so `cargo install cxpak` still builds
an indexer and pulls no rmcp:

```toml
[dependencies]
cxpak = { version = "3.1", features = ["client"] }
```

If you want the client without the 44 bundled grammars, `default-features = false, features =
["client", "daemon"]` builds the library — `daemon` is currently the floor, not `client` alone.

`CxpakClient` is one method, and its return type is the contract:

```rust
use cxpak::client::{CxpakClient, RmcpCxpakClient};
use serde_json::json;

let client = RmcpCxpakClient::new(std::env::current_dir()?);
match client.call("cxpak_context", json!({"op": "overview"})).await {
    Some(bundle) => use_it(bundle),
    // NOT "the server looked and found nothing" — the tool was unavailable, errored,
    // or degraded. Map it to a skipped observation, never to a verdict.
    None => skip(),
}
```

`RmcpCxpakClient` is lazy: no child process is spawned until the first call, spawns are
backed off after repeated failures, and the child's stderr is nulled so a server banner can
never contaminate a caller that must not write to stderr (a hook, for instance).

For your own tests, `RecordedCxpakClient` replays a `name → response` map with no I/O, and
`from_dir` loads a directory of committed `<tool>.json` recordings. A missing directory is an
**error**, not an empty client — a mis-pathed fixture set reporting a clean run over nothing
is the failure this constructor refuses to have.

```rust
use cxpak::client::RecordedCxpakClient;
let client = RecordedCxpakClient::from_dir(std::path::Path::new("recordings/cxpak"))?;
```

The feature adds `rmcp`, and only `rmcp`, to what gets built (`async-trait` is already in the
default tree transitively). CI asserts both directions — that the client compiles and its
tests run, and that `rmcp` stays out of the default dependency tree.

## Stable API

v2.0.0 establishes semver for the MCP API. Tool names, parameters, and response structures are stable across 2.x.

3.0.0 **consolidates the 26 MCP tools into 5 intent-parameterized tools** (`cxpak_context`, `cxpak_graph`, `cxpak_data`, `cxpak_review`, `cxpak_insight`), each selecting a capability via a required `op` argument. This is the one breaking change in 3.0.0 and affects **MCP clients only** -- the CLI, the HTTP `/v1/*` API, and the LSP `cxpak/*` methods are unchanged. The 26 old tool names remain callable as deprecated, undiscoverable aliases for one release. See [`docs/MIGRATION-3.0.md`](docs/MIGRATION-3.0.md).

## Architecture decisions

Every architecturally significant decision is recorded as an ADR in [`docs/adrs/`](docs/adrs/) -- what was chosen, the options considered, and the conditions under which to revisit it. The records span parsing, the typed dependency graph, relevance scoring, token budgeting, the MCP/HTTP/LSP surfaces, and distribution. Records 0001-0162 were reconstructed across v0.1.0 -> v2.2.1; 0163 onward are written at decision time, now through 0199 (v3.1.0). Start with [the index](docs/adrs/INDEX.md).

## Verify a download

Releases after v3.8.1 carry, for each archive, a keyless [cosign](https://github.com/sigstore/cosign)
signature bundle (`<archive>.sigstore.json`), and one `SHA256SUMS` over all archives. v3.8.1 and
earlier have neither.

With cosign 3, download an archive and its bundle from the release page, then:

```sh
cosign verify-blob cxpak-x86_64-unknown-linux-gnu.tar.gz \
  --bundle cxpak-x86_64-unknown-linux-gnu.tar.gz.sigstore.json \
  --certificate-identity-regexp '^https://github\.com/Barnett-Studios/cxpak/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

`Verified OK` means this repository's release workflow signed exactly that file on a `v*` tag. The
bundle carries the transparency-log proof, but cosign still fetches Sigstore's trust root. To verify
without a network, run `cosign initialize` once while online, then add
`--trusted-root ~/.sigstore/root/tuf-repo-cdn.sigstore.dev/targets/trusted_root.json`.

`SHA256SUMS` on its own detects a corrupted download, not a replaced one.

## License

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) at your option.
Unless you explicitly state otherwise, any contribution you intentionally submit for
inclusion in the work shall be dual-licensed as above, without any additional terms.

---

Built by [Barnett Studios](https://barnett-studios.com/) -- building products, teams, and systems that last.
