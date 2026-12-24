//! Indexing deeply nested source on a small, fixed stack.
//!
//! A stack overflow aborts the whole process, so each case runs in a child copy
//! of this test binary and the parent asserts on its exit status.

use cxpak::budget::counter::TokenCounter;
use cxpak::cache::parse::parse_with_cache;
use cxpak::index::CodebaseIndex;
use cxpak::intelligence::call_graph::extract_call_sites_from_source;
use cxpak::scanner::Scanner;
use std::process::Command;

const CASE_VAR: &str = "CXPAK_DEEP_NESTING_CASE";
const STACK_BYTES: usize = 512 * 1024;
const DEPTH: usize = 10_000;
/// For shapes whose symbol bodies or import prefixes grow with the square of
/// the depth.
const SQUARE_DEPTH: usize = 5_000;

struct Case {
    file: &'static str,
    source: String,
    /// A call the graph must contain, as (caller symbol, callee symbol).
    edge: Option<(&'static str, &'static str)>,
    /// A symbol the parser must report.
    symbol: Option<&'static str>,
    /// An imported name the parser must report.
    import: Option<&'static str>,
}

fn nest(open: &str, inner: &str, close: &str, depth: usize) -> String {
    format!("{}{inner}{}", open.repeat(depth), close.repeat(depth))
}

fn case(name: &str) -> Case {
    let (file, source) = match name {
        "rust_calls" => (
            "a.rs",
            format!(
                "fn h() {{}}\nfn f() {{ {}; }}\n",
                nest("(", "h()", ")", DEPTH)
            ),
        ),
        "python_calls" => (
            "a.py",
            format!(
                "def h():\n  pass\ndef f():\n  {}\n",
                nest("(", "h()", ")", DEPTH)
            ),
        ),
        "typescript_calls" => (
            "a.ts",
            format!(
                "function h() {{}}\nfunction f() {{ {}; }}\n",
                nest("(", "h()", ")", DEPTH)
            ),
        ),
        "c_declarator" => (
            "a.c",
            format!(
                "void h(void) {{}}\nint {}(void) {{ h(); }}\n",
                nest("(", "f", ")", DEPTH)
            ),
        ),
        "cpp_declarator" => (
            "a.cpp",
            format!(
                "void h() {{}}\nint {}() {{ h(); }}\n",
                nest("(", "f", ")", DEPTH)
            ),
        ),
        "clojure_calls" => (
            "a.clj",
            format!(
                "(ns a)\n(defn h [])\n(defn f [] {})\n",
                nest("(g ", "(h)", ")", DEPTH)
            ),
        ),
        "clojure_let" => (
            "a.clj",
            format!(
                "(ns a)\n(defn h [])\n(defn f [] {})\n",
                nest("(let [x 1] ", "(h)", ")", SQUARE_DEPTH)
            ),
        ),
        "clojure_destructuring" => (
            "a.clj",
            format!(
                "(ns a)\n(defn h [])\n(defn f [{}] (h))\n",
                nest("[", "x", "]", DEPTH)
            ),
        ),
        "clojure_require" => (
            "a.clj",
            format!(
                "(ns a (:require {}))\n(defn h [])\n(defn f [] (h))\n",
                nest("[p ", "q", "]", SQUARE_DEPTH)
            ),
        ),
        "clojure_methods" => (
            "a.clj",
            format!(
                "(ns a)\n(defn h [])\n(defn f [] {})\n",
                nest("(reify P (m [_] ", "(h)", "))", DEPTH)
            ),
        ),
        "rust_use" => (
            "a.rs",
            format!("use {};\n", nest("a::{", "leaf", "}", SQUARE_DEPTH)),
        ),
        "css_blocks" => ("a.css", nest("a {", "--x: 1;", "}", DEPTH)),
        "css_braces" => ("a.css", format!("a {}", nest("{", "--x: 1;", "}", DEPTH))),
        "html_elements" => (
            "a.html",
            nest("<div>", "<nav></nav>", "</div>", SQUARE_DEPTH),
        ),
        "xml_elements" => ("a.xml", nest("<a>", "x", "</a>", DEPTH)),
        "xml_unclosed" => ("a.xml", "<a>".repeat(DEPTH)),
        "ruby_classes" => (
            "a.rb",
            nest("class A\n", "def leaf\nend\n", "end\n", SQUARE_DEPTH),
        ),
        "ruby_modules" => (
            "a.rb",
            nest("module A\n", "def leaf\nend\n", "end\n", SQUARE_DEPTH),
        ),
        "sql_blocks" => ("a.sql", nest("BEGIN\n", "SELECT 1;\n", "END;\n", DEPTH)),
        "es_mapping" => (
            "mapping.json",
            format!(
                "{{\"mappings\":{{\"properties\":{{\"a\":{}}}}}}}",
                nest("{\"properties\":{\"a\":", "{}", "}}", DEPTH)
            ),
        ),
        other => panic!("unknown case {other}"),
    };
    let edge = matches!(
        name,
        "rust_calls"
            | "python_calls"
            | "typescript_calls"
            | "clojure_calls"
            | "clojure_let"
            | "clojure_destructuring"
            | "clojure_require"
            | "clojure_methods"
    )
    .then_some(if file.ends_with(".clj") {
        ("a/f", "a/h")
    } else {
        ("f", "h")
    });
    let symbol = match name {
        "html_elements" => Some("nav"),
        "ruby_classes" | "ruby_modules" => Some("leaf"),
        _ => None,
    };
    Case {
        file,
        source,
        edge,
        symbol,
        import: (name == "rust_use").then_some("leaf"),
    }
}

fn index_case(name: &str) {
    let case = case(name);
    let dir = tempfile::tempdir().expect("tempdir");
    git2::Repository::init(dir.path()).expect("git init");
    std::fs::write(dir.path().join(case.file), &case.source).expect("write source");

    let counter = TokenCounter::new();
    let files = Scanner::new(dir.path())
        .expect("scanner")
        .scan()
        .expect("scan");
    let (parsed, _) = parse_with_cache(&files, dir.path(), &counter, false);
    let index = CodebaseIndex::build(files, parsed, &counter);

    let file = index
        .files
        .iter()
        .find(|f| f.relative_path == case.file)
        .expect("file indexed");
    let parsed = file.parse_result.as_ref().expect("file parsed");
    if matches!(
        name,
        "rust_calls" | "python_calls" | "typescript_calls" | "c_declarator" | "cpp_declarator"
    ) {
        let language = file.language.as_deref().expect("language");
        let calls = extract_call_sites_from_source(&case.source, language, "f");
        assert!(calls.iter().any(|c| c == "h"), "missing call f -> h");
    }
    if let Some((caller, callee)) = case.edge {
        assert!(
            index
                .call_graph
                .edges
                .iter()
                .any(|e| e.caller_symbol == caller && e.callee_symbol == callee),
            "missing edge {caller} -> {callee}"
        );
    }
    if let Some(symbol) = case.symbol {
        assert!(
            parsed.symbols.iter().any(|s| s.name == symbol),
            "missing symbol {symbol}"
        );
    }
    if let Some(import) = case.import {
        assert!(
            parsed
                .imports
                .iter()
                .any(|i| i.names.iter().any(|n| n == import)),
            "missing import {import}"
        );
    }
}

/// The body of every child process; does nothing in a normal test run.
#[test]
fn child() {
    let Ok(name) = std::env::var(CASE_VAR) else {
        return;
    };
    rayon::ThreadPoolBuilder::new()
        .stack_size(STACK_BYTES)
        .build()
        .expect("thread pool")
        .install(|| index_case(&name));
}

fn assert_indexes(name: &str) {
    let out = Command::new(std::env::current_exe().expect("current_exe"))
        .args(["--exact", "child", "--nocapture"])
        .env(CASE_VAR, name)
        .output()
        .expect("spawn child");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let tail: String = stderr.chars().rev().take(2000).collect();
    assert!(
        out.status.success(),
        "{name}: child exited with {}\n{}",
        out.status,
        tail.chars().rev().collect::<String>()
    );
}

macro_rules! deep {
    ($($(#[$attr:meta])* $name:ident),* $(,)?) => {
        $(
            $(#[$attr])*
            #[test]
            fn $name() {
                assert_indexes(stringify!($name));
            }
        )*
    };
}

deep!(
    #[cfg(feature = "lang-rust")]
    rust_calls,
    #[cfg(feature = "lang-python")]
    python_calls,
    #[cfg(feature = "lang-typescript")]
    typescript_calls,
    #[cfg(feature = "lang-c")]
    c_declarator,
    #[cfg(feature = "lang-cpp")]
    cpp_declarator,
    #[cfg(feature = "lang-clojure")]
    clojure_calls,
    #[cfg(feature = "lang-clojure")]
    clojure_let,
    #[cfg(feature = "lang-clojure")]
    clojure_destructuring,
    #[cfg(feature = "lang-clojure")]
    clojure_require,
    #[cfg(feature = "lang-clojure")]
    clojure_methods,
    #[cfg(feature = "lang-rust")]
    rust_use,
    #[cfg(feature = "lang-css")]
    css_blocks,
    #[cfg(feature = "lang-css")]
    css_braces,
    #[cfg(feature = "lang-html")]
    html_elements,
    #[cfg(feature = "lang-xml")]
    xml_elements,
    #[cfg(feature = "lang-xml")]
    xml_unclosed,
    #[cfg(feature = "lang-ruby")]
    ruby_classes,
    #[cfg(feature = "lang-ruby")]
    ruby_modules,
    #[cfg(feature = "lang-sql")]
    sql_blocks,
    es_mapping,
);
