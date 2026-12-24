//! A declared request parameter changes the response, and an invalid value is an error.
#![cfg(feature = "lsp")]

use cxpak::index::CodebaseIndex;
use cxpak::intelligence::call_graph::{CallConfidence, CallEdge, CallGraph};
use serde_json::{json, Value};

const FILES: [&str; 5] = [
    "src/a/one.rs",
    "src/a/two.rs",
    "src/a/three.rs",
    "src/b/four.rs",
    "src/b/five.rs",
];

fn edge(from: usize, caller: &str, to: usize, callee: &str) -> CallEdge {
    CallEdge {
        caller_file: FILES[from].into(),
        caller_symbol: caller.into(),
        callee_file: FILES[to].into(),
        callee_symbol: callee.into(),
        confidence: CallConfidence::Exact,
        resolution_note: None,
    }
}

/// A chain one -> two -> three, and a separate pair four -> five.
fn index() -> CodebaseIndex {
    let counter = cxpak::budget::counter::TokenCounter::new();
    let mut content = std::collections::HashMap::new();
    let files = FILES
        .iter()
        .map(|p| {
            content.insert(p.to_string(), "fn alpha() {}\n".to_string());
            cxpak::scanner::ScannedFile {
                relative_path: p.to_string(),
                absolute_path: std::path::Path::new("/tmp").join(p),
                language: Some("rust".into()),
                size_bytes: 14,
            }
        })
        .collect();
    let mut index = CodebaseIndex::build_with_content(files, Default::default(), &counter, content);
    index.call_graph = CallGraph {
        edges: vec![
            edge(0, "alpha", 1, "beta"),
            edge(1, "beta", 2, "gamma"),
            edge(3, "delta", 4, "epsilon"),
        ],
        unresolved: vec![],
    };
    index
}

fn call(index: &CodebaseIndex, method: &str, params: Value) -> Result<Value, String> {
    cxpak::lsp::methods::handle_custom_method(method, params, index, std::path::Path::new("/tmp"))
        .map(|v| v.expect("a result"))
        .map_err(|e| format!("{e:?}"))
}

fn edges(params: Value) -> usize {
    call(&index(), "cxpak/callGraph", params).unwrap()["edges"]
        .as_array()
        .unwrap()
        .len()
}

#[test]
fn call_graph_without_params_returns_the_same_shape_as_before() {
    let idx = index();
    let got = call(&idx, "cxpak/callGraph", Value::Null).unwrap();
    assert_eq!(got, json!({"edges": idx.call_graph.edges, "total": 3}));
}

#[test]
fn call_graph_honours_target_and_depth() {
    assert_eq!(edges(json!({"target": "alpha"})), 1);
    assert_eq!(edges(json!({"target": "alpha", "depth": 2})), 2);
}

#[test]
fn call_graph_honours_focus_and_workspace() {
    assert_eq!(edges(json!({"focus": "src/b/"})), 1);
    assert_eq!(edges(json!({"workspace": "src/a/"})), 2);
}

#[test]
fn call_graph_unknown_target_is_an_error() {
    let err = call(&index(), "cxpak/callGraph", json!({"target": "nope"})).unwrap_err();
    assert!(err.contains("unknown target `nope`"), "{err}");
}

#[test]
fn call_graph_known_target_without_edges_is_empty() {
    let mut idx = index();
    idx.call_graph.edges.clear();
    let got = call(&idx, "cxpak/callGraph", json!({"target": "one.rs"})).unwrap();
    assert_eq!(got["total"], 0);
}

#[test]
fn call_graph_depth_without_target_is_an_error() {
    let err = call(&index(), "cxpak/callGraph", json!({"depth": 2})).unwrap_err();
    assert!(err.contains("target"), "{err}");
}

#[test]
fn oversized_call_graph_says_what_was_cut() {
    let mut idx = index();
    idx.call_graph.edges = (0..5000).map(|_| edge(0, "alpha", 1, "beta")).collect();
    let got = call(&idx, "cxpak/callGraph", Value::Null).unwrap();
    let shown = got["edges"].as_array().unwrap().len();
    assert!(got.to_string().len() < 140 * 1024);
    assert_eq!(got["total"], 5000);
    assert_eq!(got["truncated"], true);
    assert_eq!(got["omitted"], 5000 - shown);
    assert!(got["hint"].as_str().unwrap().contains("target"));
}

#[test]
fn invalid_values_are_errors() {
    let idx = index();
    for (method, params, name) in [
        (
            "cxpak/callGraph",
            json!({"depth": "two", "target": "alpha"}),
            "depth",
        ),
        (
            "cxpak/callGraph",
            json!({"depth": -1, "target": "alpha"}),
            "depth",
        ),
        ("cxpak/callGraph", json!({"target": 7}), "target"),
        ("cxpak/callGraph", json!({"focus": ["src"]}), "focus"),
        ("cxpak/deadCode", json!({"limit": "ten"}), "limit"),
        ("cxpak/apiSurface", json!({"tokens": "lots"}), "tokens"),
        (
            "cxpak/apiSurface",
            json!({"include": "everything"}),
            "include",
        ),
        (
            "cxpak/drift",
            json!({"save_baseline": "yes"}),
            "save_baseline",
        ),
    ] {
        let err = call(&idx, method, params).expect_err(method);
        assert!(err.contains(name), "{method}: {err}");
    }
}

#[test]
fn overview_honours_focus_and_tokens_is_not_declared() {
    let idx = index();
    let got = call(&idx, "cxpak/overview", json!({"focus": "src/b/"})).unwrap();
    assert_eq!(got["total_files"], 2);
    assert_eq!(got["languages"], 1);
    for id in ["overview", "trace"] {
        let cap = cxpak::capability::catalog().iter().find(|c| c.id == id);
        assert!(!cap.unwrap().inputs.contains(&"tokens"), "{id}");
    }
}

/// [`index`] with a private function `alpha` in every file.
fn index_with_symbols() -> CodebaseIndex {
    use cxpak::parser::language::{ParseResult, Symbol, SymbolKind, Visibility};
    let mut idx = index();
    for file in &mut idx.files {
        std::sync::Arc::make_mut(file).parse_result = Some(ParseResult {
            symbols: vec![Symbol {
                name: "alpha".into(),
                kind: SymbolKind::Function,
                visibility: Visibility::Private,
                signature: "fn alpha()".into(),
                body: "fn alpha() {}".into(),
                start_line: 1,
                end_line: 1,
            }],
            imports: vec![],
            exports: vec![],
        });
    }
    idx
}

#[test]
fn trace_honours_focus() {
    let idx = index_with_symbols();
    let count = |params| call(&idx, "cxpak/trace", params).unwrap()["count"].clone();
    assert_eq!(count(json!({"target": "alpha"})), 5);
    assert_eq!(count(json!({"target": "alpha", "focus": "src/b/"})), 2);
}

#[test]
fn dead_code_honours_limit_focus_and_workspace() {
    let idx = index_with_symbols();
    let shown = |params| {
        call(&idx, "cxpak/deadCode", params).unwrap()["dead_symbols"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(shown(json!({})), 5);
    assert_eq!(shown(json!({"limit": 1})), 1);
    assert_eq!(shown(json!({"focus": "src/b/"})), 2);
    assert_eq!(shown(json!({"workspace": "src/a/"})), 3);
}

#[test]
fn predict_honours_focus() {
    let mut idx = index();
    idx.graph
        .add_edge(FILES[0], FILES[1], cxpak::schema::EdgeType::Import);
    let impact = |focus: Value| {
        let params = json!({"files": [FILES[1]], "focus": focus});
        call(&idx, "cxpak/predict", params).unwrap()["structural_impact"]
            .as_array()
            .unwrap()
            .len()
    };
    assert!(impact(Value::Null) > 0);
    assert_eq!(impact(json!("src/nowhere/")), 0);
}

#[test]
fn search_honours_limit_and_focus() {
    let idx = index();
    let count = |params| {
        call(&idx, "cxpak/search", params).unwrap()["matches"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(count(json!({"pattern": "src", "limit": 1})), 1);
    assert_eq!(count(json!({"pattern": "src", "focus": "src/b/"})), 2);
}

#[test]
fn mcp_rejects_invalid_values_and_accepts_numeric_tokens() {
    let idx = index();
    let snapshot = std::sync::Arc::new(std::sync::RwLock::new(None));
    let mcp = |args: Value| {
        cxpak::commands::serve::handle_tool_call(
            None,
            "cxpak_context",
            &args,
            &idx,
            std::path::Path::new("/tmp"),
            &snapshot,
        )
    };
    let bad = mcp(json!({"op": "context_for_task", "task": "alpha", "limit": "lots"}));
    assert_eq!(bad["result"]["isError"], true, "{bad}");
    let ok = mcp(json!({"op": "pack_context", "files": [FILES[0]], "tokens": 1234}));
    assert!(ok.to_string().contains("1234"), "{ok}");
}
