use regex::{Captures, Regex};
use serde::Serialize;
use std::sync::LazyLock;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct SecretPattern {
    pub file: String,
    pub line: usize,
    pub pattern_name: String,
    pub snippet: String,
}

#[derive(Debug, Serialize)]
pub struct SqlInjectionRisk {
    pub file: String,
    pub line: usize,
    pub language: String,
    pub snippet: String,
    pub interpolation_type: String,
}

#[derive(Debug, Serialize)]
pub struct ValidationGap {
    pub file: String,
    pub function_name: String,
    pub parameter: String,
    pub line: usize,
}

#[derive(Debug, Serialize)]
pub struct UnprotectedEndpoint {
    pub file: String,
    pub method: String,
    pub path: String,
    pub handler: String,
    pub line: usize,
}

#[derive(Debug, Serialize)]
pub struct ExposureEntry {
    pub path: String,
    pub pub_symbol_count: usize,
    pub inbound_edges: usize,
    pub test_coverage: f64,
    pub exposure_score: f64,
}

/// A file of the repository that was not read because of its name.
#[derive(Debug, Serialize)]
pub struct SkippedCredentialFile {
    pub path: String,
    /// Always `credential_name`.
    pub reason: &'static str,
}

#[derive(Debug, Serialize)]
pub struct SecuritySurface {
    pub unprotected_endpoints: Vec<UnprotectedEndpoint>,
    pub input_validation_gaps: Vec<ValidationGap>,
    pub secret_patterns: Vec<SecretPattern>,
    pub sql_injection_surface: Vec<SqlInjectionRisk>,
    pub exposure_scores: Vec<ExposureEntry>,
    /// Sorted by path and never cut short.
    pub skipped_credential_files: Vec<SkippedCredentialFile>,
}

// ---------------------------------------------------------------------------
// Skipped credential files
// ---------------------------------------------------------------------------

/// Read at query time, so that files added or removed since indexing are reflected.
fn skipped_credential_files(
    index: &crate::core_graph::CodebaseIndex,
    focus: Option<&str>,
) -> Vec<SkippedCredentialFile> {
    let Some(scope) = &index.scan_scope else {
        return Vec::new();
    };
    let paths = crate::scanner::credential_files(&scope.root).unwrap_or_else(|e| {
        eprintln!("cxpak: cannot list skipped credential files: {e}");
        Vec::new()
    });
    paths
        .into_iter()
        .filter(|path| {
            scope
                .workspace
                .as_deref()
                .is_none_or(|ws| crate::scanner::path_starts_with_workspace(path, ws))
                && focus.is_none_or(|prefix| path.starts_with(prefix))
        })
        .map(|path| SkippedCredentialFile {
            path,
            reason: "credential_name",
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Exclusion helpers
// ---------------------------------------------------------------------------

fn should_exclude_from_secret_scan(path: &str) -> bool {
    let lower = path.to_lowercase();
    if lower.contains("test") || lower.contains("spec") || lower.contains("__tests__") {
        return true;
    }
    let lock_files = [
        "cargo.lock",
        "package-lock.json",
        "yarn.lock",
        "gemfile.lock",
        "poetry.lock",
        "composer.lock",
        "pipfile.lock",
    ];
    for lf in &lock_files {
        if lower.ends_with(lf) {
            return true;
        }
    }
    if lower.contains(".env.example") || lower.contains(".env.sample") {
        return true;
    }
    if lower.ends_with(".md") || lower.ends_with(".txt") || lower.ends_with(".rst") {
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// Secret pattern scanning
// ---------------------------------------------------------------------------

struct SecretSpec {
    name: &'static str,
    pattern: &'static str,
    /// Whether a match of `pattern` in the scanned content is a finding.
    accepts: fn(&str, &Captures) -> bool,
}

const SECRET_PATTERNS: &[SecretSpec] = &[
    SecretSpec {
        name: "aws_access_key",
        pattern: r"AKIA[0-9A-Z]{16}",
        accepts: |_, _| true,
    },
    SecretSpec {
        name: "github_pat",
        pattern: r"ghp_[a-zA-Z0-9]{36}",
        accepts: |_, _| true,
    },
    // An identifier that ends in the keyword: `db_password = "…"`.
    SecretSpec {
        name: "password_assignment",
        pattern: r#"(?i)(?:password|secret|api_key|token)\s*[:=]\s*["'][^"']{8,}["']"#,
        accepts: |_, _| true,
    },
    // Every other shape: `secret_access_key = "…"`, `apiKey = "…"`, `"password": "…"`.
    // Here a value holds no whitespace.
    SecretSpec {
        name: "password_assignment",
        pattern: r#"(?i)(?:password|secret|api[_-]?key|token)(?P<tail>[a-z0-9_-]*)(?P<quote>["']?)\s*[:=]\s*["'](?P<value>[^"'\s]{8,})["']"#,
        accepts: assigns_under_other_shape,
    },
    SecretSpec {
        name: "connection_string",
        pattern: r"://[^:]+:[^@]+@",
        accepts: |_, _| true,
    },
    SecretSpec {
        name: "slack_token",
        pattern: r"xox[baprs]-[0-9a-zA-Z-]{10,}",
        accepts: |_, _| true,
    },
    // A PEM private key: the header followed by key material, on following lines,
    // behind `\n` escapes or across concatenated string literals.
    SecretSpec {
        name: "private_key",
        pattern: r#"-----BEGIN [A-Z ]*PRIVATE KEY-----(?:\s|\\+[rn]?|["'`]\s*[+,.]?\s*["'`]|(?:Proc-Type|DEK-Info|Comment):[^\\\r\n"']*)*[A-Za-z0-9+/=]{12,}"#,
        accepts: |_, _| true,
    },
];

/// Identifier endings the trailing-keyword pattern reports.
const TRAILING_KEYWORDS: [&str; 4] = ["password", "secret", "api_key", "token"];

const KEYWORDS: [&str; 6] = [
    "password", "secret", "api_key", "api-key", "apikey", "token",
];

/// Last words that make an identifier describe a secret rather than hold one.
#[rustfmt::skip]
const DESCRIPTOR_WORDS: &[&str] = &[
    "address", "age", "algorithm", "arn", "at", "attribute", "audience", "bucket", "class",
    "color", "column", "contract", "count", "date", "description", "dir", "directory", "duration",
    "element", "encoder", "encoding", "endpoint", "env", "error", "event", "expiration", "expires",
    "expiry", "field", "file", "flow", "format", "generator", "hasher", "header", "help", "hint",
    "host", "id", "input", "issuer", "kind", "label", "len", "length", "lifetime", "limit", "link",
    "location", "manager", "max", "message", "method", "min", "mode", "model", "msg", "name",
    "namespace", "page", "param", "parameter", "path", "pattern", "placeholder", "policy",
    "prefix", "prompt", "provider", "question", "ref", "regex", "region", "route", "rule",
    "scope", "seconds", "selector", "size", "status", "storage", "store", "strategy", "style",
    "suffix", "template", "text", "time", "timeout", "title", "ttl", "type", "uri", "url",
    "validator", "var", "variable", "version",
];

static RE_PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:\$\{[A-Za-z_][A-Za-z0-9_.]*\}|<[a-z]+(?:[ _-][a-z]+)*>)$")
        .expect("RE_PLACEHOLDER")
});

/// Whole values that stand in for a secret.
const PLACEHOLDER_VALUES: [&str; 3] = ["changeme", "your_api_key_here", "your_password_here"];

static RE_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:[A-Za-z]+(?:[_.:][A-Za-z]+)+|[a-z]+(?:[A-Z][a-z]+)+|[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)+|(?:/[a-z_-]+)+/?|[A-Za-z]+\(\d+(?:,\d+)?\))$",
    )
    .expect("RE_NAME")
});

/// A value that is clearly not a secret, taken as a whole: `${NAME}`, `<lowercase words>`,
/// one of `PLACEHOLDER_VALUES`, or one character repeated.
fn is_placeholder(value: &str) -> bool {
    let mut chars = value.chars();
    let is_mask = chars.next().is_some_and(|first| chars.all(|c| c == first));
    is_mask || PLACEHOLDER_VALUES.contains(&value) || RE_PLACEHOLDER.is_match(value)
}

/// Whether a word of `identifier` ends in a secret keyword and its last word does
/// not turn it into a description of one.
fn names_a_secret(identifier: &str) -> bool {
    let lower = identifier.to_ascii_lowercase();
    let bytes = identifier.as_bytes();
    // `tokenizer` and `TOKENIZER` do not contain the word `token`.
    let ends_a_word = |end: usize| match bytes.get(end) {
        None => true,
        Some(next) if next.is_ascii_uppercase() => bytes[end - 1].is_ascii_lowercase(),
        Some(next) => !next.is_ascii_lowercase(),
    };
    let has_keyword = KEYWORDS.iter().any(|keyword| {
        lower
            .match_indices(keyword)
            .any(|(at, _)| ends_a_word(at + keyword.len()))
    });
    let last = last_word(identifier);
    let describes = |word: &str| DESCRIPTOR_WORDS.contains(&word);
    has_keyword && !describes(&last) && !last.strip_suffix('s').is_some_and(describes)
}

/// The last word of a snake, kebab or camel case identifier, lowercased.
fn last_word(identifier: &str) -> String {
    let run = identifier
        .rsplit(|c: char| !c.is_ascii_alphabetic())
        .find(|run| !run.is_empty())
        .unwrap_or_default();
    let bytes = run.as_bytes();
    let start = (1..bytes.len())
        .rev()
        .find(|&i| {
            bytes[i].is_ascii_uppercase()
                && (bytes[i - 1].is_ascii_lowercase()
                    || bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase))
        })
        .unwrap_or(0);
    run[start..].to_ascii_lowercase()
}

/// Whether the keyword at `at` sits in a mapping key that `quote` closes.
fn is_quoted_key(content: &str, at: usize, quote: &str) -> bool {
    content[..at]
        .trim_end_matches(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .strip_suffix(quote)
        .map(|before| before.trim_end_matches([' ', '\t']))
        .is_some_and(|before| before.is_empty() || before.ends_with(['\n', '{', ',', '-']))
}

/// Acceptance for the shapes outside the trailing-keyword pattern. These are held
/// to a stricter standard: the value does not read as a name, and a quoted key's
/// value does not repeat the key.
fn assigns_under_other_shape(content: &str, cap: &Captures) -> bool {
    let (Some(whole), Some(tail)) = (cap.get(0), cap.name("tail")) else {
        return false;
    };
    let identifier = &content[whole.start()..tail.end()];
    let quote = &cap["quote"];
    let value = &cap["value"];
    if quote.is_empty() {
        let lower = identifier.to_ascii_lowercase();
        if TRAILING_KEYWORDS.iter().any(|k| lower.ends_with(k)) {
            return false;
        }
    } else if !is_quoted_key(content, whole.start(), quote)
        || value.eq_ignore_ascii_case(identifier)
    {
        return false;
    }
    names_a_secret(identifier) && !RE_NAME.is_match(value) && !is_placeholder(value)
}

#[cfg(test)]
thread_local!(static LINE_BYTES_READ: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });

fn count_newlines(text: &str) -> usize {
    #[cfg(test)]
    LINE_BYTES_READ.set(LINE_BYTES_READ.get() + text.len());
    text.matches('\n').count()
}

pub fn scan_secret_patterns(content: &str, file_path: &str) -> Vec<SecretPattern> {
    if should_exclude_from_secret_scan(file_path) {
        return vec![];
    }

    let mut results = Vec::new();

    for spec in SECRET_PATTERNS {
        let re = match Regex::new(spec.pattern) {
            Ok(r) => r,
            Err(_) => continue,
        };

        // Matches arrive in order, so lines are counted once, from each to the next.
        let (mut line, mut counted) = (1, 0);
        for cap in re.captures_iter(content) {
            let Some(found) = cap.get(0) else {
                continue;
            };
            let matched = found.as_str();
            // Skip matches that are clearly regex pattern definitions, not real
            // secret-shaped user data. Examples: the SECRET_PATTERNS array's own
            // entries, regex strings in test fixtures, etc.
            if crate::intelligence::test_stripping::looks_like_regex_pattern(matched)
                || !(spec.accepts)(content, &cap)
            {
                continue;
            }
            line += count_newlines(&content[counted..found.start()]);
            counted = found.start();
            // Take the first 4 characters by Unicode scalar, not bytes — a
            // multi-byte char (e.g. `…` = 3 bytes) inside the match will
            // panic `&matched[..4]` on a char boundary.
            let snippet_prefix: String = matched.chars().take(4).collect();
            let snippet = if matched.chars().count() > 4 {
                format!("{snippet_prefix}...")
            } else {
                "...".to_string()
            };
            results.push(SecretPattern {
                file: file_path.to_string(),
                line,
                pattern_name: spec.name.to_string(),
                snippet,
            });
        }
    }

    results
}

// ---------------------------------------------------------------------------
// SQL injection scanning
// ---------------------------------------------------------------------------

fn detect_language_from_path(path: &str) -> &'static str {
    if path.ends_with(".py") {
        "python"
    } else if path.ends_with(".js") || path.ends_with(".mjs") || path.ends_with(".cjs") {
        "javascript"
    } else if path.ends_with(".ts") || path.ends_with(".tsx") {
        "typescript"
    } else if path.ends_with(".rs") {
        "rust"
    } else if path.ends_with(".java") {
        "java"
    } else {
        "unknown"
    }
}

fn is_parameterized(sql_fragment: &str) -> bool {
    Regex::new(r"\$\d+|\?|:\w+|@\w+")
        .map(|re| re.is_match(sql_fragment))
        .unwrap_or(false)
}

pub fn scan_sql_injection(content: &str, file_path: &str) -> Vec<SqlInjectionRisk> {
    let lang = detect_language_from_path(file_path);
    let mut results = Vec::new();

    let patterns: &[(&str, &str)] = match lang {
        "python" => &[
            (
                r#"f["']([^"']*SELECT[^"']*\{[^}]+\}[^"']*)["']"#,
                "f-string",
            ),
            (
                r#"f["']([^"']*INSERT[^"']*\{[^}]+\}[^"']*)["']"#,
                "f-string",
            ),
            (
                r#"f["']([^"']*UPDATE[^"']*\{[^}]+\}[^"']*)["']"#,
                "f-string",
            ),
            (
                r#"f["']([^"']*DELETE[^"']*\{[^}]+\}[^"']*)["']"#,
                "f-string",
            ),
            (
                r#"["']([^"']*SELECT[^"']*%s[^"']*)["']\s*%"#,
                "percent-format",
            ),
        ],
        "javascript" | "typescript" => &[(
            r"`([^`]*(?:SELECT|INSERT|UPDATE|DELETE)[^`]*\$\{[^}]+\}[^`]*)`",
            "template-literal",
        )],
        "rust" => &[(
            r#"format!\s*\(\s*"([^"]*(?:SELECT|INSERT|UPDATE|DELETE)[^"]*\{\}[^"]*)""#,
            "format-macro",
        )],
        "java" => &[(
            r#"["']([^"']*(?:SELECT|INSERT|UPDATE|DELETE)[^"']*)["']\s*\+"#,
            "string-concat",
        )],
        _ => &[],
    };

    for (pattern, interpolation_type) in patterns {
        let re = match Regex::new(pattern) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for cap in re.captures_iter(content) {
            let full_match = cap.get(0).unwrap();
            let sql_fragment = cap.get(1).map(|m| m.as_str()).unwrap_or("");

            if is_parameterized(sql_fragment) {
                continue;
            }

            let line = content[..full_match.start()]
                .chars()
                .filter(|&c| c == '\n')
                .count()
                + 1;
            // Truncate by Unicode scalar, not bytes — a multi-byte char
            // straddling byte 60 would panic `&sql_fragment[..60]` on a
            // char boundary (the same hazard fixed for secret snippets above).
            let snippet: String = sql_fragment.chars().take(60).collect();
            results.push(SqlInjectionRisk {
                file: file_path.to_string(),
                line,
                language: lang.to_string(),
                snippet,
                interpolation_type: interpolation_type.to_string(),
            });
        }
    }

    results
}

// ---------------------------------------------------------------------------
// Input validation gaps
// ---------------------------------------------------------------------------

pub fn scan_validation_gaps(content: &str, file_path: &str, pagerank: f64) -> Vec<ValidationGap> {
    if pagerank < 0.5 {
        return vec![];
    }

    let validation_keywords = [
        "validate", "sanitize", "check", "parse", "regex", "is_valid", "assert", "guard", "ensure",
        "verify", "clean",
    ];

    let mut gaps = Vec::new();

    let re_rust_fn =
        match Regex::new(r"pub\s+(?:async\s+)?fn\s+([a-zA-Z_][a-zA-Z0-9_]*)\s*\(([^)]*)\)") {
            Ok(r) => r,
            Err(_) => return vec![],
        };

    let re_string_param = match Regex::new(r"(\w+)\s*:\s*(?:String|&str|&String)") {
        Ok(r) => r,
        Err(_) => return vec![],
    };

    for fn_cap in re_rust_fn.captures_iter(content) {
        let fn_name = fn_cap[1].to_string();
        let params = &fn_cap[2];
        let fn_start = fn_cap.get(0).unwrap().start();
        let line = content[..fn_start].chars().filter(|&c| c == '\n').count() + 1;

        let after_sig = &content[fn_start..];
        let body_start = after_sig.find('{').unwrap_or(0);
        let body_end = find_matching_brace(after_sig, body_start).unwrap_or(body_start + 1);
        let body = &after_sig[body_start..body_end];

        let has_validation = validation_keywords.iter().any(|kw| body.contains(kw));
        if has_validation {
            continue;
        }

        for param_cap in re_string_param.captures_iter(params) {
            gaps.push(ValidationGap {
                file: file_path.to_string(),
                function_name: fn_name.clone(),
                parameter: param_cap[1].to_string(),
                line,
            });
        }
    }

    gaps
}

fn find_matching_brace(s: &str, start_pos: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if start_pos >= bytes.len() || bytes[start_pos] != b'{' {
        return None;
    }
    let mut depth = 0usize;
    for (i, &b) in bytes[start_pos..].iter().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(start_pos + i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Exposure score
// ---------------------------------------------------------------------------

pub fn compute_exposure_entry(
    path: &str,
    pub_symbol_count: usize,
    inbound_edges: usize,
    test_coverage: f64,
    max_possible: usize,
) -> ExposureEntry {
    let raw = pub_symbol_count as f64 * inbound_edges as f64 * (1.0 - test_coverage);
    let score = if max_possible == 0 || raw == 0.0 {
        0.0
    } else {
        (raw / max_possible as f64).clamp(0.0, 1.0)
    };
    ExposureEntry {
        path: path.to_string(),
        pub_symbol_count,
        inbound_edges,
        test_coverage,
        exposure_score: score,
    }
}

// ---------------------------------------------------------------------------
// Unprotected endpoint detection
// ---------------------------------------------------------------------------

pub const DEFAULT_AUTH_PATTERNS: &[&str] = &[
    "auth",
    "authenticate",
    "authorize",
    "require_auth",
    "login_required",
    "authenticated",
    "guard",
    "middleware",
    "jwt",
    "bearer",
    "token_required",
    "permission_required",
];

pub fn endpoint_is_protected(content: &str, handler: &str, auth_patterns: &[&str]) -> bool {
    if handler == "handler" || handler == "<anonymous>" {
        let lower = content.to_lowercase();
        return auth_patterns.iter().any(|p| lower.contains(p));
    }

    let handler_pos = content.find(handler).unwrap_or(0);
    // Expand the byte-offset window to char boundaries before slicing — raw
    // offsets can split a multibyte UTF-8 char and panic `&content[start..end]`
    // (the same hazard fixed for the secret/SQLi snippets above; this window was
    // the missed instance). Both loops terminate: 0 and content.len() are always
    // char boundaries.
    let mut start = handler_pos.saturating_sub(200);
    while start > 0 && !content.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (handler_pos + 2000).min(content.len());
    while end < content.len() && !content.is_char_boundary(end) {
        end += 1;
    }
    let window = &content[start..end];
    let lower = window.to_lowercase();
    auth_patterns.iter().any(|p| lower.contains(p))
}

// ---------------------------------------------------------------------------
// Orchestrator
// ---------------------------------------------------------------------------

pub fn build_security_surface(
    index: &crate::core_graph::CodebaseIndex,
    auth_patterns: &[&str],
    focus: Option<&str>,
) -> SecuritySurface {
    use crate::intelligence::api_surface::detect_routes;

    let mut secret_patterns = Vec::new();
    let mut sql_injection_surface = Vec::new();
    let mut input_validation_gaps = Vec::new();
    let mut unprotected_endpoints = Vec::new();

    let max_pub_symbols = index
        .files
        .iter()
        .map(|f| {
            f.parse_result
                .as_ref()
                .map(|pr| {
                    pr.symbols
                        .iter()
                        .filter(|s| s.visibility == crate::parser::language::Visibility::Public)
                        .count()
                })
                .unwrap_or(0)
        })
        .max()
        .unwrap_or(1);
    let max_inbound = index
        .files
        .iter()
        .map(|f| index.graph.dependents(&f.relative_path).len())
        .max()
        .unwrap_or(1);
    let max_possible = max_pub_symbols * max_inbound;

    let mut exposure_scores = Vec::new();

    for file in &index.files {
        if let Some(focus_prefix) = focus {
            if !file.relative_path.starts_with(focus_prefix) {
                continue;
            }
        }

        let path = &file.relative_path;
        let content = &file.content;
        let pagerank = index.pagerank.get(path).copied().unwrap_or(0.0);

        // Strip test blocks AND comments before scanning so literal example
        // patterns (fake AWS keys, SQL injection demos, sample routes) in test
        // fixtures or documentation comments don't generate false-positive
        // security findings.
        let stripped =
            crate::intelligence::test_stripping::strip_test_blocks_and_comments(content, path);
        // scan_secret_patterns internally skips matches that look like regex
        // pattern definitions (filtered against the full match content, not
        // the truncated snippet).
        secret_patterns.extend(scan_secret_patterns(&stripped, path));
        sql_injection_surface.extend(scan_sql_injection(&stripped, path));
        input_validation_gaps.extend(scan_validation_gaps(&stripped, path, pagerank));

        let routes = detect_routes(&stripped, path);
        for route in routes {
            if !endpoint_is_protected(content, &route.handler, auth_patterns) {
                unprotected_endpoints.push(UnprotectedEndpoint {
                    file: path.clone(),
                    method: route.method,
                    path: route.path,
                    handler: route.handler,
                    line: route.line,
                });
            }
        }

        let pub_count = file
            .parse_result
            .as_ref()
            .map(|pr| {
                pr.symbols
                    .iter()
                    .filter(|s| s.visibility == crate::parser::language::Visibility::Public)
                    .count()
            })
            .unwrap_or(0);
        let inbound = index.graph.dependents(path).len();
        let has_tests = index.test_map.contains_key(path);
        let test_cov = if has_tests { 1.0 } else { 0.0 };

        let entry = compute_exposure_entry(path, pub_count, inbound, test_cov, max_possible);
        if entry.exposure_score > 0.0 {
            exposure_scores.push(entry);
        }
    }

    exposure_scores.sort_by(|a, b| {
        b.exposure_score
            .partial_cmp(&a.exposure_score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    SecuritySurface {
        skipped_credential_files: skipped_credential_files(index, focus),
        unprotected_endpoints,
        input_validation_gaps,
        secret_patterns,
        sql_injection_surface,
        exposure_scores,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_secret_aws_key() {
        let content = "const KEY = \"AKIAIOSFODNN7EXAMPLE123\";";
        let matches = scan_secret_patterns(content, "src/config.rs");
        assert!(
            matches.iter().any(|m| m.pattern_name == "aws_access_key"),
            "AWS key must be detected: {:?}",
            matches
        );
    }

    #[test]
    fn test_secret_github_pat() {
        let content = "token = \"ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghij\";";
        let matches = scan_secret_patterns(content, "src/github.rs");
        assert!(matches.iter().any(|m| m.pattern_name == "github_pat"));
    }

    #[test]
    fn test_secret_password_assignment() {
        let content = "password = \"supersecretpassword123\"";
        let matches = scan_secret_patterns(content, "src/auth.rs");
        assert!(matches
            .iter()
            .any(|m| m.pattern_name == "password_assignment"));
    }

    #[test]
    fn test_secret_connection_string() {
        let content = "url = \"postgres://admin:password123@localhost/mydb\"";
        let matches = scan_secret_patterns(content, "src/db.rs");
        assert!(matches
            .iter()
            .any(|m| m.pattern_name == "connection_string"));
    }

    #[test]
    fn test_secret_slack_token() {
        let content = "SLACK_TOKEN=xoxb-1234567890-abcdefghij";
        let matches = scan_secret_patterns(content, "src/notify.rs");
        assert!(matches.iter().any(|m| m.pattern_name == "slack_token"));
    }

    #[test]
    fn test_secret_excluded_test_file() {
        let content = "const KEY = \"AKIAIOSFODNN7EXAMPLE123\";";
        let matches = scan_secret_patterns(content, "tests/test_config.rs");
        assert!(
            matches.is_empty(),
            "test files must be excluded from secret scanning"
        );
    }

    #[test]
    fn test_secret_excluded_lock_file() {
        let content = "password = \"supersecret\"";
        for lock_file in &[
            "Cargo.lock",
            "package-lock.json",
            "yarn.lock",
            "Gemfile.lock",
            "poetry.lock",
        ] {
            let matches = scan_secret_patterns(content, lock_file);
            assert!(matches.is_empty(), "{lock_file} must be excluded");
        }
    }

    #[test]
    fn test_secret_excluded_env_example() {
        let content = "API_KEY=your_api_key_here";
        let matches = scan_secret_patterns(content, ".env.example");
        assert!(matches.is_empty(), ".env.example must be excluded");
    }

    #[test]
    fn test_secret_short_password_ignored() {
        let content = "password = \"short\"";
        let matches = scan_secret_patterns(content, "src/config.rs");
        assert!(
            !matches
                .iter()
                .any(|m| m.pattern_name == "password_assignment"),
            "short password must not match"
        );
    }

    #[test]
    fn test_secret_aws_key_must_be_20_chars() {
        let short = "AKIA123";
        let matches = scan_secret_patterns(short, "src/config.rs");
        assert!(
            !matches.iter().any(|m| m.pattern_name == "aws_access_key"),
            "short AKIA prefix must not match"
        );
    }

    #[test]
    fn test_secret_snippet_redaction() {
        let content = "const KEY = \"AKIAIOSFODNN7EXAMPLE123\";";
        let matches = scan_secret_patterns(content, "src/config.rs");
        let secret = matches
            .iter()
            .find(|m| m.pattern_name == "aws_access_key")
            .unwrap();
        assert!(secret.snippet.ends_with("..."), "snippet must be redacted");
        assert!(
            secret.snippet.len() < 20,
            "snippet must not expose full secret"
        );
    }

    // Declarations and PEM blocks are assembled at run time so that no secret
    // scanner reads a key-like literal in this file.
    const FAKE_VALUE: &str = concat!("Zq7Fake", "/Value+0000Xy9");
    const FAKE_BODY: &str = concat!("QUFRQUZB", "S0VL");
    const PEM_KINDS: [&str; 5] = ["RSA ", "EC ", "OPENSSH ", "ENCRYPTED ", ""];

    fn assignment(name: &str, value: &str) -> String {
        format!("{name} = \"{value}\"")
    }

    fn pem_line(edge: &str, label: &str) -> String {
        format!("-----{edge} {label}-----")
    }

    fn pem_block(label: &str, newline: &str) -> String {
        [
            pem_line("BEGIN", label),
            FAKE_BODY.to_string(),
            pem_line("END", label),
        ]
        .join(newline)
    }

    fn findings(content: &str, pattern_name: &str) -> Vec<SecretPattern> {
        scan_secret_patterns(content, "src/config.js")
            .into_iter()
            .filter(|m| m.pattern_name == pattern_name)
            .collect()
    }

    #[test]
    fn test_secret_keyword_anywhere_in_identifier() {
        let names = [
            "password2",
            "PASSWORD",
            "secret_access_key",
            "AWS_SECRET_ACCESS_KEY",
            "my_secret_thing",
            "db_password",
            "api_key_prod",
        ];
        let content: String = names
            .iter()
            .map(|name| assignment(name, FAKE_VALUE) + "\n")
            .collect();
        let mut lines: Vec<usize> = findings(&content, "password_assignment")
            .iter()
            .map(|m| m.line)
            .collect();
        lines.sort_unstable();
        assert_eq!(lines, (1..=names.len()).collect::<Vec<_>>());
    }

    #[test]
    fn test_secret_identifier_shapes() {
        let declarations = [
            assignment("secretAccessKey", FAKE_VALUE),
            assignment("AWSSecretAccessKey", FAKE_VALUE),
            assignment("apiKey", FAKE_VALUE),
            assignment("APIKeyProd", FAKE_VALUE),
            assignment("clientSecretValue", FAKE_VALUE),
            assignment("secret_key_base", FAKE_VALUE),
            assignment("passwordHash", FAKE_VALUE),
            assignment("password_2", FAKE_VALUE),
            assignment("tokenizer_secret", FAKE_VALUE),
            format!("{{\"aws_secret_access_key\": \"{FAKE_VALUE}\"}}"),
            format!("{{\n  \"name\": \"x\",\n  \"password\": \"{FAKE_VALUE}\"\n}}"),
            format!("{{\"spring.datasource.password\":\"{FAKE_VALUE}\"}}"),
            format!("env:\n  - 'client-secret-prod': '{FAKE_VALUE}'"),
            format!("x-api-key: \"{FAKE_VALUE}\""),
            // A weak password is still a password.
            assignment("password2", "supersecretpassword"),
            assignment("JWT_SECRET_KEY", "super-secret-key"),
            // Shapes whose value may hold anything that is not a placeholder.
            assignment("secret_token", "correct horse battery"),
            assignment("password", "$ecretPassw0rd"),
            // One capitalised word is a password like any other.
            r#"{"password": "Correcthorse"}"#.to_string(),
            r#"{"password": "Contraseña"}"#.to_string(),
            r#"{"password": "[FILTERED]"}"#.to_string(),
        ];
        for content in &declarations {
            assert_eq!(
                findings(content, "password_assignment").len(),
                1,
                "{content}"
            );
        }
    }

    #[test]
    fn test_secret_benign_declarations_are_silent() {
        let described = [
            "password_field_label",
            "secret_name",
            "passwordResetUrl",
            "token_count",
            "api_key_header",
            "secret_key_path",
            "TOKEN_ENDPOINT",
            "passwordPlaceholder",
            "secret_key_id",
            "token_type",
            "password_min_length",
            "secretsDir",
            "apiKeyEnvVar",
            "secretARN",
            "token_labels",
            "password2_label",
            "tokenizer",
            "secretary_email",
            "passwordless_login",
            "TOKENIZER_NAME",
            "TOKEN_ADDRESS",
            "tokenColor",
            "password_updated_at",
            "password_hasher",
        ];
        let by_value = [
            ("TOKEN_KEY", "auth_token"),
            ("TOKEN_STORAGE_KEY", "accessToken"),
            ("token_cache_key", "app.auth.token"),
            ("secret_env_key", "AWS_SECRET_ACCESS_KEY"),
            ("passwordMismatch", "Passwords do not match"),
            ("secret_access_key", "${AWS_SECRET_ACCESS_KEY}"),
            ("secret_access_key", "${{ secrets.AWS_SECRET }}"),
            ("secret_access_key", ""),
            ("password", ""),
        ];
        let lines = [
            r#"password = os.environ["DB_PASSWORD"]"#,
            r#"const apiKey = process.env.API_KEY_PRODUCTION;"#,
            r#"secret_access_key = env::var("AWS_SECRET_ACCESS_KEY")?;"#,
            r#"label: isSecret ? "secret" : "not-secret-value""#,
            r#"url = "grant?token_type=" + kind + "&next=1""#,
            r#"{"password": "Password"}"#,
            r#"{"password": "password"}"#,
            r#"{"password": "VARCHAR(255)"}"#,
            r#"{"password": "Enter your password"}"#,
            r#"{"@types/jsonwebtoken-types": "workspace:latest"}"#,
            r#"{"token": "entity.name.function"}"#,
            r#"RESET_TOKEN_PAGE_PATH: "/reset-token""#,
            r#"password_reset_view = "/account/reset""#,
        ];
        let declarations = described
            .iter()
            .map(|name| assignment(name, FAKE_VALUE))
            .chain(by_value.iter().map(|(n, v)| assignment(n, v)))
            .chain(lines.iter().map(|line| line.to_string()));
        let noisy: Vec<String> = declarations
            .filter(|content| !findings(content, "password_assignment").is_empty())
            .collect();
        assert!(noisy.is_empty(), "benign declarations reported: {noisy:#?}");
    }

    /// Patterns whose every finding stays reported.
    const REFERENCE: [(&str, &str); 5] = [
        ("aws_access_key", r"AKIA[0-9A-Z]{16}"),
        ("github_pat", r"ghp_[a-zA-Z0-9]{36}"),
        (
            "password_assignment",
            concat!(
                r#"(?i)(password|secret|api_key|token)"#,
                r#"\s*[:=]\s*["'][^"']{8,}["']"#
            ),
        ),
        ("connection_string", r"://[^:]+:[^@]+@"),
        ("slack_token", r"xox[baprs]-[0-9a-zA-Z-]{10,}"),
    ];

    #[test]
    fn test_secret_reports_everything_the_reference_patterns_find() {
        let values = [
            FAKE_VALUE,
            "<Zq7Fake9Lm2PqRs>",
            "<your-api-key>",
            "$correcthorsebattery",
            "$ABCDEFGHIJKL",
            "$DB_PASSWORD",
            "your_correcthorsebattery",
            "your_api_key_here",
            "replace_me_correcthorse",
            "changeme",
            "${DB_PASSWORD}",
            "${{ secrets.DEPLOY }}",
            "{{ deploy_token }}",
            "$(cat /run/secrets/db)",
            "%DB_PASSWORD%",
            "{access_token}",
            "[FILTERED]",
            "********",
            "xxxxxxxxxxxx",
            "00000000",
            "correct horse battery",
            "auth_token",
            "Passwords do not match",
            "/account/reset",
            "Contraseña",
        ];
        let shapes: [fn(&str, &str) -> String; 9] = [
            |name, value| format!("{name} = \"{value}\""),
            |name, value| format!("{name}='{value}'"),
            |name, value| format!("{name}: \"{value}\""),
            |name, value| format!("export {}=\"{value}\"", name.to_uppercase()),
            |name, value| format!("{{\"x\": 1, {name}: \"{value}\"}}"),
            |name, value| format!("cfg[\"x\"]; {name} = \"{value}\";"),
            |name, value| format!("const db_{name} = \"{value}\";"),
            |name, value| format!("  - {name}: '{value}'"),
            |name, value| format!("a=\"b\",{name}:\"{value}\",c=1"),
        ];
        let mut table = Vec::new();
        for value in values {
            for name in TRAILING_KEYWORDS {
                table.extend(shapes.iter().map(|shape| shape(name, value)));
            }
        }
        let lines: Vec<String> = table
            .into_iter()
            .chain([
                format!("id = AKIA{}", "Q".repeat(16)),
                format!("t = ghp_{}", "q".repeat(36)),
                format!("url = postgres://user:{FAKE_VALUE}@db/app"),
                format!("hook: xoxb-{}", "1".repeat(12)),
            ])
            .collect();
        let found = scan_secret_patterns(&lines.join("\n"), "src/config.js");
        for (name, pattern) in REFERENCE {
            let pattern = Regex::new(pattern).unwrap();
            let expected: Vec<usize> = (1..=lines.len())
                .filter(|&line| pattern.is_match(&lines[line - 1]))
                .collect();
            assert!(!expected.is_empty(), "{name} matches nothing in the table");
            let missing: Vec<&String> = expected
                .iter()
                .filter(|&&line| {
                    !found
                        .iter()
                        .any(|f| f.pattern_name == name && f.line == line)
                })
                .map(|&line| &lines[line - 1])
                .collect();
            assert!(missing.is_empty(), "{name} lost: {missing:#?}");
        }
    }

    #[test]
    fn test_secret_placeholders_are_silent_in_other_shapes() {
        let placeholders = [
            "${DB_PASSWORD}",
            "${db.password}",
            "********",
            "xxxxxxxxxxxx",
            "00000000",
            "<your-api-key>",
            "<password>",
            "changeme",
            "your_api_key_here",
            "your_password_here",
        ];
        let secrets = [
            "<Zq7Fake9Lm2PqRs>",
            "<Correcthorse>",
            "$correcthorsebattery",
            "$ABCDEFGHIJKL",
            "your-correcthorsebattery",
            "your_api_key_here9",
            "${FAKE}Value9",
            "**..**..",
        ];
        for (value, expected) in placeholders
            .iter()
            .map(|value| (value, 0))
            .chain(secrets.iter().map(|value| (value, 1)))
        {
            let content = assignment("password2", value);
            assert_eq!(
                findings(&content, "password_assignment").len(),
                expected,
                "{content}"
            );
        }
    }

    #[test]
    fn test_secret_private_key_blocks() {
        for kind in PEM_KINDS {
            let label = format!("{kind}PRIVATE KEY");
            for newline in ["\n", "\r\n", "\\n", "\\r\\n", "\\\\n", "\n    "] {
                let content = format!("const k = \"{}\";", pem_block(&label, newline));
                let found = findings(&content, "private_key");
                assert_eq!(found.len(), 1, "{content}");
                assert_eq!(found[0].line, 1);
            }
            let header = pem_line("BEGIN", &label);
            let concatenated = format!("k = \"{header}\\n\" +\n    \"{FAKE_BODY}\\n\"");
            assert_eq!(
                findings(&concatenated, "private_key").len(),
                1,
                "{concatenated}"
            );
        }
    }

    #[test]
    fn test_secret_encrypted_pem_headers() {
        let content = format!(
            "{}\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,AB8E2B5B2D989271273F\n\n{FAKE_BODY}\n",
            pem_line("BEGIN", "RSA PRIVATE KEY"),
        );
        assert_eq!(findings(&content, "private_key").len(), 1);
    }

    #[test]
    fn test_secret_private_key_header_alone_is_silent() {
        let header = pem_line("BEGIN", "PRIVATE KEY");
        let footer = pem_line("END", "PRIVATE KEY");
        let cases = [
            header.clone(),
            format!("const PEM_HEADER: &str = \"{header}\";"),
            format!("const MARKERS = [\"{header}\", \"{footer}\"];"),
            format!("if line.starts_with(\"{header}\") {{ parse_private_key(line) }}"),
            format!("pem = \"{header}\\n\" + encodedKeyMaterialBuffer + \"\\n{footer}\""),
            format!("{header}\n<paste your key here>\n{footer}"),
        ];
        for content in &cases {
            assert!(findings(content, "private_key").is_empty(), "{content}");
        }
    }

    #[test]
    fn test_secret_public_keys_and_certificates_are_silent() {
        let labels = [
            "PUBLIC KEY",
            "RSA PUBLIC KEY",
            "CERTIFICATE",
            "CERTIFICATE REQUEST",
            "PGP PUBLIC KEY BLOCK",
        ];
        for label in labels {
            let content = pem_block(label, "\n");
            assert!(
                scan_secret_patterns(&content, "src/trust.js").is_empty(),
                "{content}"
            );
        }
    }

    #[test]
    fn test_secret_whole_key_file_is_reported() {
        let mut index = crate::index::CodebaseIndex::empty();
        index.files.push(make_indexed_file(
            "ops/server_rsa",
            &pem_block("RSA PRIVATE KEY", "\n"),
            vec![],
        ));
        let surface = build_security_surface(&index, DEFAULT_AUTH_PATTERNS, None);
        assert_eq!(surface.secret_patterns.len(), 1);
        assert_eq!(surface.secret_patterns[0].pattern_name, "private_key");
    }

    #[test]
    fn test_secret_findings_never_carry_key_material() {
        let content = [
            assignment("AWS_SECRET_ACCESS_KEY", FAKE_VALUE),
            assignment("password2", FAKE_VALUE),
            format!("{{\"api_key_prod\": \"{FAKE_VALUE}\"}}"),
            assignment("key", &pem_block("PRIVATE KEY", "\\n")),
            pem_block("OPENSSH PRIVATE KEY", "\n"),
        ]
        .join("\n");
        let found = scan_secret_patterns(&content, "src/config.js");
        assert_eq!(found.len(), 5, "{found:?}");
        let serialized = serde_json::to_string(&found).unwrap();
        for secret in [FAKE_VALUE, FAKE_BODY] {
            for window in secret.as_bytes().windows(4) {
                let window = std::str::from_utf8(window).unwrap();
                assert!(!serialized.contains(window), "{serialized}");
            }
        }
        for finding in &found {
            let prefix = finding.snippet.strip_suffix("...").unwrap();
            assert!(prefix.chars().count() <= 4, "{}", finding.snippet);
        }
    }

    #[test]
    fn test_secret_scan_handles_long_lines() {
        let header = pem_line("BEGIN", "PRIVATE KEY");
        let content = [
            "token_".repeat(100_000),
            "secret: ".repeat(50_000),
            header + &"\\n".repeat(200_000),
        ]
        .concat();
        assert!(scan_secret_patterns(&content, "src/big.js").is_empty());
    }

    #[test]
    fn test_secret_scan_counts_lines_in_one_pass() {
        let content = (assignment("secret_a", FAKE_VALUE) + ";\n").repeat(1_000);
        LINE_BYTES_READ.set(0);
        let found = scan_secret_patterns(&content, "src/big.js");
        let lines: Vec<usize> = found.iter().map(|finding| finding.line).collect();
        assert_eq!(lines, (1..=1_000).collect::<Vec<_>>());
        let read = LINE_BYTES_READ.get();
        assert!(
            read > content.len() / 2 && read <= content.len(),
            "read {read} of {} bytes",
            content.len()
        );
    }

    #[test]
    fn test_sql_injection_python_fstring() {
        let content = r#"query = f"SELECT * FROM users WHERE id = {user_id}""#;
        let risks = scan_sql_injection(content, "src/repo.py");
        assert!(
            !risks.is_empty(),
            "f-string SQL interpolation must be detected"
        );
        assert_eq!(risks[0].language, "python");
    }

    #[test]
    fn test_sql_injection_js_template_literal() {
        let content = "const q = `SELECT * FROM orders WHERE id = ${orderId}`;";
        let risks = scan_sql_injection(content, "src/db.js");
        assert!(
            !risks.is_empty(),
            "JS template literal SQL must be detected"
        );
        assert_eq!(risks[0].language, "javascript");
    }

    #[test]
    fn test_sql_injection_rust_format() {
        let content = r#"let q = format!("SELECT * FROM products WHERE name = '{}'", name);"#;
        let risks = scan_sql_injection(content, "src/repo.rs");
        assert!(!risks.is_empty(), "Rust format! SQL must be detected");
        assert_eq!(risks[0].language, "rust");
    }

    #[test]
    fn test_sql_injection_java_concatenation() {
        let content = r#"String q = "SELECT * FROM accounts WHERE id = " + accountId;"#;
        let risks = scan_sql_injection(content, "src/AccountRepo.java");
        assert!(
            !risks.is_empty(),
            "Java string concatenation SQL must be detected"
        );
        assert_eq!(risks[0].language, "java");
    }

    #[test]
    fn test_sql_injection_multibyte_snippet_no_panic() {
        // A multi-byte char straddling byte 60 of the captured fragment used
        // to panic the byte-slice `sql_fragment[..60]` on a char boundary.
        // Fragment = "SELECT " (7) + 51×'a' (58) + '€' (starts byte 58) + "{id}",
        // so byte 60 lands inside the euro sign.
        let content = format!(r#"q = f"SELECT {}€{{id}}""#, "a".repeat(51));
        let risks = scan_sql_injection(&content, "src/repo.py");
        assert_eq!(risks.len(), 1, "multibyte f-string SQL must be detected");
        assert!(
            risks[0].snippet.chars().count() <= 60,
            "snippet must be truncated by scalar, not byte-sliced"
        );
    }

    #[test]
    fn test_sql_injection_parameterized_safe() {
        let content = r#"db.query("SELECT * FROM users WHERE id = $1", [userId])"#;
        let risks = scan_sql_injection(content, "src/repo.js");
        assert!(
            risks.is_empty(),
            "parameterized query must not be flagged as injection risk"
        );
    }

    #[test]
    fn test_sql_injection_parameterized_question_mark_safe() {
        let content = r#"db.prepare("SELECT * FROM users WHERE id = ?").bind(id)"#;
        let risks = scan_sql_injection(content, "src/repo.js");
        assert!(
            risks.is_empty(),
            "? parameterized query must not be flagged"
        );
    }

    #[test]
    fn test_sql_injection_no_sql_keywords_not_flagged() {
        let content = r#"const msg = `Hello ${name}`;"#;
        let risks = scan_sql_injection(content, "src/greet.js");
        assert!(
            risks.is_empty(),
            "template literal without SQL keywords must not be flagged"
        );
    }

    #[test]
    fn test_sql_injection_rust_no_format_macro_not_flagged() {
        let content = r#"let msg = format!("Hello {}", name);"#;
        let risks = scan_sql_injection(content, "src/greet.rs");
        assert!(
            risks.is_empty(),
            "format! without SQL keywords must not be flagged"
        );
    }

    #[test]
    fn test_exposure_score_range() {
        let entry = compute_exposure_entry("src/api.rs", 10, 5, 0.0, 100);
        assert!(entry.exposure_score >= 0.0);
        assert!(entry.exposure_score <= 1.0);
    }

    #[test]
    fn test_exposure_score_fully_tested_is_lower() {
        let untested = compute_exposure_entry("src/a.rs", 10, 5, 0.0, 100);
        let tested = compute_exposure_entry("src/b.rs", 10, 5, 1.0, 100);
        assert!(
            untested.exposure_score > tested.exposure_score,
            "untested file must have higher exposure"
        );
    }

    #[test]
    fn test_exposure_score_zero_symbols_is_zero() {
        let entry = compute_exposure_entry("src/empty.rs", 0, 0, 0.0, 100);
        assert_eq!(entry.exposure_score, 0.0);
    }

    #[test]
    fn test_exposure_max_possible_zero_returns_zero() {
        let entry = compute_exposure_entry("src/x.rs", 5, 3, 0.0, 0);
        assert_eq!(
            entry.exposure_score, 0.0,
            "max_possible=0 must produce score 0"
        );
    }

    #[test]
    fn test_exposure_score_clamped_to_one() {
        let entry = compute_exposure_entry("src/x.rs", 100, 100, 0.0, 1);
        assert!(entry.exposure_score <= 1.0);
    }

    #[test]
    fn test_validation_gap_public_string_param_no_validation() {
        let content = r#"
pub fn create_user(name: String) {
    db.insert(name);
}
"#;
        let gaps = scan_validation_gaps(content, "src/user.rs", 0.8);
        assert!(
            !gaps.is_empty(),
            "unvalidated String param must be detected"
        );
    }

    #[test]
    fn test_validation_gap_with_validate_call_not_flagged() {
        let content = r#"
pub fn create_user(name: String) {
    validate(&name);
    db.insert(name);
}
"#;
        let gaps = scan_validation_gaps(content, "src/user.rs", 0.8);
        assert!(
            gaps.is_empty(),
            "function with validate() call must not be flagged"
        );
    }

    #[test]
    fn test_validation_gap_low_pagerank_skipped() {
        let content = r#"
pub fn do_thing(input: String) {
    process(input);
}
"#;
        let gaps = scan_validation_gaps(content, "src/util.rs", 0.1);
        assert!(
            gaps.is_empty(),
            "low-pagerank file must not be scanned for validation gaps"
        );
    }

    #[test]
    fn test_validation_gap_sanitize_keyword_not_flagged() {
        let content = r#"
pub fn process_input(data: String) {
    let clean = sanitize(&data);
    store(clean);
}
"#;
        let gaps = scan_validation_gaps(content, "src/proc.rs", 0.9);
        assert!(
            gaps.is_empty(),
            "function with sanitize() call must not be flagged"
        );
    }

    #[test]
    fn test_endpoint_protected_by_file_level_auth_keyword() {
        let content = "app.use(authenticate); app.get('/admin', adminHandler);";
        assert!(
            endpoint_is_protected(content, "adminHandler", DEFAULT_AUTH_PATTERNS),
            "file containing authenticate keyword must be considered protected"
        );
    }

    #[test]
    fn test_endpoint_unprotected_no_auth_keywords() {
        let content = "app.get('/public', publicHandler);";
        assert!(
            !endpoint_is_protected(content, "publicHandler", DEFAULT_AUTH_PATTERNS),
            "file with no auth keywords must be unprotected"
        );
    }

    #[test]
    fn test_endpoint_protected_multibyte_window_no_panic() {
        // The ±window around the handler is a byte-offset slice; a multibyte
        // char straddling a boundary used to panic `&content[start..end]`.
        // Pad with euro signs so both the start (handler_pos-200) and end
        // (handler_pos+2000) boundaries land inside a multibyte char.
        let pad = "€".repeat(120); // 360 bytes before the handler
        let tail = "€".repeat(800); // multibyte run after, past +2000-ish
        let content = format!("{pad} app.get('/x', myHandler); {tail}");
        // Must not panic; return value is irrelevant to the regression.
        let _ = endpoint_is_protected(&content, "myHandler", DEFAULT_AUTH_PATTERNS);
    }

    // -----------------------------------------------------------------------
    // build_security_surface orchestrator tests
    // -----------------------------------------------------------------------

    fn make_indexed_file(
        path: &str,
        content: &str,
        symbols: Vec<crate::parser::language::Symbol>,
    ) -> std::sync::Arc<crate::core_graph::IndexedFile> {
        std::sync::Arc::new(crate::core_graph::IndexedFile {
            relative_path: path.to_string(),
            language: Some("rust".into()),
            size_bytes: content.len() as u64,
            token_count: content.len() / 4,
            parse_result: Some(crate::parser::language::ParseResult {
                symbols,
                imports: vec![],
                exports: vec![],
            }),
            content: content.to_string(),
            mtime_ns: None,
        })
    }

    fn make_pub_symbol(name: &str) -> crate::parser::language::Symbol {
        crate::parser::language::Symbol {
            name: name.to_string(),
            kind: crate::parser::language::SymbolKind::Function,
            visibility: crate::parser::language::Visibility::Public,
            signature: format!("pub fn {name}()"),
            body: String::new(),
            start_line: 1,
            end_line: 5,
        }
    }

    #[test]
    fn test_build_security_surface_empty_index() {
        let index = crate::core_graph::CodebaseIndex::empty();
        let surface = build_security_surface(&index, DEFAULT_AUTH_PATTERNS, None);
        assert!(surface.secret_patterns.is_empty());
        assert!(surface.sql_injection_surface.is_empty());
        assert!(surface.input_validation_gaps.is_empty());
        assert!(surface.unprotected_endpoints.is_empty());
        assert!(surface.exposure_scores.is_empty());
    }

    #[test]
    fn test_build_security_surface_detects_secrets() {
        let mut index = crate::core_graph::CodebaseIndex::empty();
        let content = "const KEY = \"AKIAIOSFODNN7EXAMPLE123\";";
        index
            .files
            .push(make_indexed_file("src/config.rs", content, vec![]));

        let surface = build_security_surface(&index, DEFAULT_AUTH_PATTERNS, None);
        assert!(
            !surface.secret_patterns.is_empty(),
            "AWS key in file content must be detected"
        );
        assert_eq!(surface.secret_patterns[0].file, "src/config.rs");
    }

    #[test]
    fn test_build_security_surface_detects_sql_injection() {
        let mut index = crate::core_graph::CodebaseIndex::empty();
        let content = r#"let q = format!("SELECT * FROM users WHERE id = '{}'", id);"#;
        index
            .files
            .push(make_indexed_file("src/repo.rs", content, vec![]));

        let surface = build_security_surface(&index, DEFAULT_AUTH_PATTERNS, None);
        assert!(
            !surface.sql_injection_surface.is_empty(),
            "SQL injection via format! must be detected"
        );
        assert_eq!(surface.sql_injection_surface[0].file, "src/repo.rs");
    }

    #[test]
    fn test_build_security_surface_detects_validation_gaps() {
        let mut index = crate::core_graph::CodebaseIndex::empty();
        let content = "pub fn create_user(name: String) {\n    db.insert(name);\n}\n";
        index
            .files
            .push(make_indexed_file("src/user.rs", content, vec![]));
        // Set high pagerank so validation gap scanning activates
        index.pagerank.insert("src/user.rs".to_string(), 0.8);

        let surface = build_security_surface(&index, DEFAULT_AUTH_PATTERNS, None);
        assert!(
            !surface.input_validation_gaps.is_empty(),
            "public fn with unvalidated String param must be flagged"
        );
    }

    #[test]
    fn test_build_security_surface_detects_unprotected_endpoints() {
        let mut index = crate::core_graph::CodebaseIndex::empty();
        // Express-style route that detect_routes can find — must include an express import
        // so the framework-import gate allows route detection.
        let content = "const express = require('express');\napp.get('/api/users', listUsers);";
        index
            .files
            .push(make_indexed_file("src/routes.js", content, vec![]));
        // Override language to JS so detect_routes matches
        std::sync::Arc::make_mut(&mut index.files[0]).language = Some("javascript".into());

        let surface = build_security_surface(&index, DEFAULT_AUTH_PATTERNS, None);
        assert!(
            !surface.unprotected_endpoints.is_empty(),
            "Express route without auth must be flagged as unprotected"
        );
        assert_eq!(surface.unprotected_endpoints[0].file, "src/routes.js");
    }

    #[test]
    fn test_build_security_surface_exposure_scores_with_pub_symbols() {
        use crate::schema::EdgeType;

        let mut index = crate::core_graph::CodebaseIndex::empty();
        let symbols = vec![make_pub_symbol("handle_request"), make_pub_symbol("serve")];
        index.files.push(make_indexed_file(
            "src/api.rs",
            "pub fn handle_request() {}\npub fn serve() {}",
            symbols,
        ));

        // Add inbound edge so exposure > 0
        index
            .graph
            .add_edge("src/main.rs", "src/api.rs", EdgeType::Import);

        let surface = build_security_surface(&index, DEFAULT_AUTH_PATTERNS, None);
        // File has 2 public symbols, 1 inbound edge, no tests -> exposure > 0
        assert!(
            !surface.exposure_scores.is_empty(),
            "file with pub symbols and inbound edges must have exposure score"
        );
        assert_eq!(surface.exposure_scores[0].path, "src/api.rs");
        assert!(surface.exposure_scores[0].exposure_score > 0.0);
        assert_eq!(surface.exposure_scores[0].pub_symbol_count, 2);
        assert_eq!(surface.exposure_scores[0].inbound_edges, 1);
    }

    #[test]
    fn test_build_security_surface_focus_filters_files() {
        let mut index = crate::core_graph::CodebaseIndex::empty();
        let secret_content = "const KEY = \"AKIAIOSFODNN7EXAMPLE123\";";
        index
            .files
            .push(make_indexed_file("src/config.rs", secret_content, vec![]));
        index
            .files
            .push(make_indexed_file("other/util.rs", secret_content, vec![]));

        // Focus on "src/" -> other/util.rs should be excluded
        let surface = build_security_surface(&index, DEFAULT_AUTH_PATTERNS, Some("src/"));
        assert_eq!(
            surface.secret_patterns.len(),
            1,
            "only files matching focus prefix should be scanned"
        );
        assert_eq!(surface.secret_patterns[0].file, "src/config.rs");
    }

    #[test]
    fn test_build_security_surface_exposure_sorted_descending() {
        use crate::schema::EdgeType;

        let mut index = crate::core_graph::CodebaseIndex::empty();

        // File A: 1 pub symbol, 1 inbound edge
        index.files.push(make_indexed_file(
            "src/a.rs",
            "pub fn a() {}",
            vec![make_pub_symbol("a")],
        ));
        // File B: 3 pub symbols, 2 inbound edges (higher exposure)
        index.files.push(make_indexed_file(
            "src/b.rs",
            "pub fn b1() {}\npub fn b2() {}\npub fn b3() {}",
            vec![
                make_pub_symbol("b1"),
                make_pub_symbol("b2"),
                make_pub_symbol("b3"),
            ],
        ));

        index
            .graph
            .add_edge("src/main.rs", "src/a.rs", EdgeType::Import);
        index
            .graph
            .add_edge("src/main.rs", "src/b.rs", EdgeType::Import);
        index
            .graph
            .add_edge("src/lib.rs", "src/b.rs", EdgeType::Import);

        let surface = build_security_surface(&index, DEFAULT_AUTH_PATTERNS, None);
        assert!(
            surface.exposure_scores.len() >= 2,
            "both files should have exposure > 0"
        );
        assert!(
            surface.exposure_scores[0].exposure_score >= surface.exposure_scores[1].exposure_score,
            "exposure scores must be sorted descending"
        );
        assert_eq!(
            surface.exposure_scores[0].path, "src/b.rs",
            "file with more pub symbols and edges should rank first"
        );
    }

    #[test]
    fn test_build_security_surface_cfg_test_blocks_not_flagged() {
        // Secrets and SQL patterns inside #[cfg(test)] mod tests { ... } must
        // NOT generate security findings — they are test fixtures, not real
        // credentials or injection vectors.
        let mut index = crate::core_graph::CodebaseIndex::empty();
        let content = r#"
pub fn real_function() {}

#[cfg(test)]
mod tests {
    // Test fixture: fake AWS key used to verify pattern detection
    const FAKE_KEY: &str = "AKIAIOSFODNN7EXAMPLE123";
    // Test fixture: SQL injection pattern used in unit test assertions
    fn sql_example() {
        let q = format!("SELECT * FROM users WHERE id = '{}'", id);
    }
}
"#;
        index
            .files
            .push(make_indexed_file("src/security.rs", content, vec![]));

        let surface = build_security_surface(&index, DEFAULT_AUTH_PATTERNS, None);
        assert!(
            surface.secret_patterns.is_empty(),
            "AWS key inside #[cfg(test)] must not be flagged as a secret: {:?}",
            surface.secret_patterns
        );
        assert!(
            surface.sql_injection_surface.is_empty(),
            "SQL format! inside #[cfg(test)] must not be flagged as injection: {:?}",
            surface.sql_injection_surface
        );
    }

    #[test]
    fn test_build_security_surface_tested_file_zero_exposure() {
        use crate::intelligence::test_map::{TestConfidence, TestFileRef};

        let mut index = crate::core_graph::CodebaseIndex::empty();
        let symbols = vec![make_pub_symbol("handle")];
        index.files.push(make_indexed_file(
            "src/api.rs",
            "pub fn handle() {}",
            symbols,
        ));

        // Mark the file as having test coverage
        index.test_map.insert(
            "src/api.rs".to_string(),
            vec![TestFileRef {
                path: "tests/api_test.rs".to_string(),
                confidence: TestConfidence::Both,
            }],
        );

        let surface = build_security_surface(&index, DEFAULT_AUTH_PATTERNS, None);
        // test_cov = 1.0 -> raw = pub_count * inbound * (1 - 1.0) = 0
        assert!(
            surface.exposure_scores.is_empty(),
            "fully tested file must have zero exposure"
        );
    }
}
