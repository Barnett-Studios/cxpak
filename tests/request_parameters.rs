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

#[test]
fn a_parameter_the_method_does_not_declare_is_ignored() {
    let idx = index();
    for (method, params) in [
        ("cxpak/health", json!({"focus": 5})),
        ("cxpak/overview", json!({"tokens": "bogus"})),
        ("cxpak/drift", json!({"limit": "1"})),
        ("cxpak/conventions", json!({"limit": "1"})),
    ] {
        call(&idx, method, params).expect(method);
    }
    let got = mcp(&idx, "cxpak_context", json!({"op": "stats", "depth": "x"}));
    assert_ne!(got["result"]["isError"], true, "{got}");
}

fn mcp(index: &CodebaseIndex, tool: &str, args: Value) -> Value {
    let snapshot = std::sync::Arc::new(std::sync::RwLock::new(None));
    cxpak::commands::serve::handle_tool_call(
        None,
        tool,
        &args,
        index,
        std::path::Path::new("/tmp"),
        &snapshot,
    )
}

fn mcp_json(index: &CodebaseIndex, tool: &str, args: Value) -> Value {
    let got = mcp(index, tool, args);
    serde_json::from_str(got["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn focus_is_a_path_prefix_and_a_trailing_slash_limits_it_to_a_folder() {
    let mut idx = index();
    let mut other = idx.files[0].as_ref().clone();
    other.relative_path = "src/ab/six.rs".into();
    idx.files.push(std::sync::Arc::new(other));
    for (focus, expected) in [("src/a", 4), ("src/a/", 3), ("src/a/one", 1)] {
        let lsp = call(&idx, "cxpak/overview", json!({"focus": focus})).unwrap();
        assert_eq!(lsp["total_files"], expected, "LSP {focus}");
        let args = json!({"op": "stats", "focus": focus});
        assert_eq!(
            mcp_json(&idx, "cxpak_context", args)["files"],
            expected,
            "MCP {focus}"
        );
    }
}

#[test]
fn mcp_call_graph_unknown_target_is_an_error() {
    let got = mcp(
        &index(),
        "cxpak_graph",
        json!({"op": "call_graph", "target": "nope"}),
    );
    assert_eq!(got["result"]["isError"], true, "{got}");
    assert!(got.to_string().contains("unknown target `nope`"), "{got}");
}

/// Compact size of one entry plus its separator, as the cap counts it.
fn entry_bytes(edge: &CallEdge) -> usize {
    serde_json::to_value(edge).unwrap().to_string().len() + 1
}

fn capped(edges: Vec<CallEdge>) -> Value {
    let mut idx = index();
    idx.call_graph.edges = edges;
    call(&idx, "cxpak/callGraph", Value::Null).unwrap()
}

/// Edges whose entries add up to exactly `bytes`.
fn edges_of(bytes: usize, name: &str) -> Vec<CallEdge> {
    let one = edge(0, name, 1, name);
    let count = bytes / entry_bytes(&one) - 1;
    let mut edges = vec![one.clone(); count];
    let mut last = one;
    let rest = bytes - count * entry_bytes(&last);
    last.caller_symbol += &"x".repeat(rest - entry_bytes(&last));
    edges.push(last);
    edges
}

#[test]
fn the_cap_is_inclusive_and_cuts_whole_entries() {
    use cxpak::lsp::methods::MAX_LIST_BYTES;
    let mut edges = edges_of(MAX_LIST_BYTES, "alpha");
    let count = edges.len();
    let at = capped(edges.clone());
    assert_eq!(at["edges"].as_array().unwrap().len(), count);
    assert!(at.get("truncated").is_none());

    edges.push(edge(0, "alpha", 1, "beta"));
    let above = capped(edges);
    assert_eq!(above["edges"].as_array().unwrap().len(), count);
    assert_eq!(above["omitted"], 1);
}

#[test]
fn a_single_entry_larger_than_the_cap_is_omitted() {
    let got = capped(vec![edge(0, &"a".repeat(200 * 1024), 1, "beta")]);
    assert_eq!(got["edges"], json!([]));
    assert_eq!(got["total"], 1);
    assert_eq!(got["omitted"], 1);
    assert_eq!(got["truncated"], true);
}

#[test]
fn non_ascii_names_are_counted_in_bytes_and_stay_whole() {
    use cxpak::lsp::methods::MAX_LIST_BYTES;
    let name = "функция_日本語";
    let mut edges = edges_of(MAX_LIST_BYTES, name);
    edges.push(edge(0, name, 1, name));
    let got = capped(edges);
    let shown = got["edges"].as_array().unwrap();
    assert!(serde_json::to_string(shown).unwrap().len() <= MAX_LIST_BYTES + 1);
    assert!(shown.iter().all(|e| e["callee_symbol"] == name));
    assert_eq!(got["omitted"], 1);
}

/// A git repository with two commits and an uncommitted change in two directories.
fn repo() -> tempfile::TempDir {
    let temp = tempfile::TempDir::new().unwrap();
    let git = git2::Repository::init(temp.path()).unwrap();
    let signature = git2::Signature::now("t", "t@example.com").unwrap();
    let write = |text: &str| {
        for file in FILES {
            let path = temp.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!("fn {text}() {{}}\n")).unwrap();
        }
    };
    for text in ["first", "second"] {
        write(text);
        let mut staged = git.index().unwrap();
        for file in FILES {
            staged.add_path(std::path::Path::new(file)).unwrap();
        }
        staged.write().unwrap();
        let tree = git.find_tree(staged.write_tree().unwrap()).unwrap();
        let parent = git.head().ok().map(|h| h.peel_to_commit().unwrap());
        let parents: Vec<_> = parent.iter().collect();
        git.commit(Some("HEAD"), &signature, &signature, text, &tree, &parents)
            .unwrap();
    }
    write("third");
    temp
}

/// Imports and calls along one -> two -> three, mixed naming.
fn rich_index(root: &std::path::Path) -> CodebaseIndex {
    use cxpak::parser::language::{ParseResult, Symbol, SymbolKind, Visibility};
    let symbol = |name: &str, visibility, body: &str| Symbol {
        name: name.into(),
        kind: SymbolKind::Function,
        visibility,
        signature: format!("fn {name}()"),
        body: body.into(),
        start_line: 1,
        end_line: 3,
    };
    let names = ["alpha", "beta", "gamma", "deltaValue", "epsilon_value"];
    let mut idx = index();
    for (i, file) in idx.files.iter_mut().enumerate() {
        let next = names.get(i + 1).copied().unwrap_or("done");
        let body = format!("fn {}(input: u8) {{ {next}(input); }}", names[i]);
        let file = std::sync::Arc::make_mut(file);
        file.content = format!("pub {body}\nfn h() {{ x.unwrap(); }}\n");
        file.parse_result = Some(ParseResult {
            symbols: vec![
                symbol(names[i], Visibility::Public, &body),
                symbol("helper", Visibility::Private, "fn helper() {}"),
            ],
            imports: vec![],
            exports: vec![],
        });
    }
    // src/a imports mostly from outside itself, which makes it a drift hotspot.
    for (from, to) in [(0, 1), (1, 2), (0, 3), (0, 4), (1, 3), (1, 4)] {
        idx.graph
            .add_edge(FILES[from], FILES[to], cxpak::schema::EdgeType::Import);
    }
    idx.cross_lang_edges
        .push(cxpak::intelligence::cross_lang::CrossLangEdge {
            source_file: FILES[0].into(),
            source_symbol: "alpha".into(),
            source_language: "rust".into(),
            target_file: FILES[3].into(),
            target_symbol: "delta".into(),
            target_language: "c".into(),
            bridge_type: cxpak::core_graph::graph::BridgeType::FfiBinding,
        });
    idx.test_map.insert(
        FILES[0].into(),
        vec![cxpak::intelligence::test_map::TestFileRef {
            path: FILES[4].into(),
            confidence: cxpak::intelligence::test_map::TestConfidence::NameMatch,
        }],
    );
    let mut schema = cxpak::schema::SchemaIndex {
        tables: Default::default(),
        views: Default::default(),
        functions: Default::default(),
        orm_models: Default::default(),
        migrations: vec![],
    };
    schema.tables.insert(
        "users".into(),
        cxpak::schema::TableSchema {
            name: "users".into(),
            columns: vec![],
            primary_key: None,
            indexes: vec![],
            file_path: FILES[0].into(),
            start_line: 1,
        },
    );
    idx.schema = Some(schema);
    idx.conventions = cxpak::conventions::build_convention_profile(&idx, root);
    let observed = idx.conventions.errors.unwrap_usage.as_mut().unwrap();
    observed.percentage = 40.0;
    idx
}

/// For each declared parameter, two requests that differ only in that parameter.
fn probe(method: &str, name: &str) -> (Value, Value) {
    let with = |base: Value, value: Value| {
        let mut changed = base.clone();
        if !changed.is_object() {
            changed = json!({});
        }
        changed[name] = value;
        (base, changed)
    };
    let none = || json!("src/nowhere");
    let [one, two, three, ..] = FILES;
    match (method, name) {
        ("cxpak/conventions", "tokens") => with(json!({}), json!(1)),
        ("cxpak/conventions", "category") => with(json!({}), json!("naming")),
        ("cxpak/conventions", "strength") => with(json!({}), json!("convention")),
        ("cxpak/blastRadius", "files") => with(json!({}), json!([three])),
        ("cxpak/blastRadius", "file") => with(json!({}), json!(three)),
        ("cxpak/blastRadius", "depth") => with(json!({"files": [three]}), json!(1)),
        ("cxpak/blastRadius", "focus") => with(json!({"files": [three]}), none()),
        ("cxpak/overview", "focus") => with(json!({}), none()),
        ("cxpak/trace", "target" | "symbol") => with(json!({}), json!("alpha")),
        ("cxpak/trace", "focus") => with(json!({"target": "alpha"}), none()),
        ("cxpak/diff", "ref" | "git_ref") => with(json!({}), json!("HEAD~1")),
        ("cxpak/diff", "focus") => with(json!({}), none()),
        ("cxpak/diff", "tokens") => with(json!({}), json!(1)),
        ("cxpak/diff", "review") => with(json!({}), json!(true)),
        ("cxpak/diff", "max_files" | "max_bytes_per_file") => with(json!({}), json!(1)),
        ("cxpak/search", "pattern" | "query") => with(json!({}), json!("src")),
        ("cxpak/search", "limit") => with(json!({"pattern": "src"}), json!(1)),
        ("cxpak/search", "focus") => with(json!({"pattern": "src"}), none()),
        ("cxpak/apiSurface", "focus") => with(json!({}), none()),
        ("cxpak/apiSurface", "include") => with(json!({}), json!("routes")),
        ("cxpak/apiSurface", "tokens") => with(json!({}), json!(1)),
        ("cxpak/deadCode", "focus" | "workspace") => with(json!({}), none()),
        ("cxpak/deadCode", "limit") => with(json!({}), json!(1)),
        ("cxpak/callGraph", "target") => with(json!({}), json!("alpha")),
        ("cxpak/callGraph", "depth") => with(json!({"target": "alpha"}), json!(2)),
        ("cxpak/callGraph", "focus" | "workspace") => with(json!({}), none()),
        ("cxpak/graph", "op") => with(json!({}), json!("nodes")),
        ("cxpak/graph", "id") => with(json!({"op": "node"}), json!(one)),
        ("cxpak/graph", "from") => with(json!({"op": "path", "to": three}), json!(one)),
        ("cxpak/graph", "to") => with(json!({"op": "path", "from": one}), json!(three)),
        ("cxpak/graph", "direction") => with(json!({"op": "neighbors", "id": two}), json!("in")),
        ("cxpak/graph", "seeds") => with(json!({"op": "subgraph"}), json!([one])),
        ("cxpak/graph", "depth") => with(json!({"op": "subgraph", "seeds": [one]}), json!(2)),
        ("cxpak/retrieval", "op") => with(json!({"query": "alpha"}), json!("search")),
        ("cxpak/retrieval", "query") => with(json!({"op": "search"}), json!("alpha")),
        ("cxpak/retrieval", "symbol") => with(json!({"op": "references"}), json!("alpha")),
        ("cxpak/retrieval", "seeds") => with(json!({"op": "expand"}), json!([one])),
        ("cxpak/retrieval", "depth") => with(json!({"op": "expand", "seeds": [one]}), json!(2)),
        ("cxpak/retrieval", "limit") => with(json!({"op": "search", "query": "helper"}), json!(1)),
        ("cxpak/predict", "files") => with(json!({}), json!([three])),
        ("cxpak/predict", "depth") => with(json!({"files": [three]}), json!(1)),
        ("cxpak/predict", "focus") => with(json!({"files": [three]}), none()),
        ("cxpak/drift", "save_baseline") => with(json!({}), json!(true)),
        ("cxpak/drift", "focus") => with(json!({}), none()),
        ("cxpak/securitySurface", "focus") => with(json!({}), none()),
        ("cxpak/dataFlow", "symbol") => with(json!({}), json!("alpha")),
        ("cxpak/dataFlow", "sink") => with(json!({"symbol": "alpha"}), json!("beta")),
        ("cxpak/dataFlow", "depth") => with(json!({"symbol": "alpha"}), json!(0)),
        ("cxpak/dataFlow", "focus") => with(json!({"symbol": "alpha"}), none()),
        _ => panic!("no probe for {method} `{name}`"),
    }
}

/// Why `changed` shows no effect of its one differing parameter, if it does not.
/// Each call starts without stored state, and two `base` calls must agree, so a
/// difference can only come from the parameter.
fn no_effect(
    root: &std::path::Path,
    run: impl Fn(Value) -> String,
    base: Value,
    changed: Value,
) -> Option<String> {
    let timestamp = regex::Regex::new(r"\d{4}-\d\d-\d\dT[\d:.]+(Z|\+\d\d:\d\d)?").unwrap();
    let clean = |params: Value| {
        let _ = std::fs::remove_dir_all(root.join(".cxpak"));
        timestamp.replace_all(&run(params), "<time>").into_owned()
    };
    let first = clean(base.clone());
    let second = clean(base);
    if first != second {
        return Some(format!("unstable: {first:.200} / {second:.200}"));
    }
    (clean(changed) == first).then(|| format!("no effect: {first:.200}"))
}

/// The JSON-RPC response of the language server to one request, sent to a
/// registered method name. `None` sends no `params` member.
fn over_lsp(
    index: &std::sync::Arc<CodebaseIndex>,
    root: &std::path::Path,
    method: &'static str,
    params: Option<Value>,
) -> Value {
    use tower::{Service, ServiceExt};
    use tower_lsp::jsonrpc::Request;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let shared = std::sync::Arc::new(std::sync::RwLock::new(index.clone()));
        let (mut service, _socket) =
            cxpak::lsp::build_service(shared, std::sync::Arc::new(root.to_path_buf()));
        let initialize = Request::build("initialize")
            .params(json!({"capabilities": {}}))
            .id(1)
            .finish();
        service
            .ready()
            .await
            .unwrap()
            .call(initialize)
            .await
            .unwrap();
        let mut request = Request::build(method).id(2);
        if let Some(params) = params {
            request = request.params(params);
        }
        let response = service.ready().await.unwrap().call(request.finish()).await;
        serde_json::to_value(response.unwrap().unwrap()).unwrap()
    })
}

#[test]
fn every_declared_lsp_parameter_has_a_handler() {
    use cxpak::lsp::methods::LSP_PARAMS;
    let dir = repo();
    let idx = std::sync::Arc::new(rich_index(dir.path()));
    let mut ignored = Vec::new();
    for (method, names) in LSP_PARAMS {
        for name in names.iter() {
            let (base, changed) = probe(method, name);
            let run = |params| over_lsp(&idx, dir.path(), method, Some(params)).to_string();
            if let Some(why) = no_effect(dir.path(), run, base, changed) {
                ignored.push(format!("{method} {name}: {why}"));
            }
        }
    }
    assert!(ignored.is_empty(), "{ignored:#?}");
}

/// For each input an MCP op declares, two requests that differ only in it.
fn mcp_probe(op: &str, name: &str) -> (Value, Value) {
    let with = |base: Value, value: Value| {
        let mut changed = base.clone();
        changed[name] = value;
        (base, changed)
    };
    let none = || json!("src/nowhere");
    let [one, two, three, ..] = FILES;
    let task = json!({"task": "alpha"});
    let files = json!({"files": [three]});
    match (op, name) {
        (_, "task") => with(json!({}), json!("alpha")),
        ("context" | "briefing", "tokens") => with(task, json!("1")),
        ("context" | "context_for_task" | "briefing", "focus") => with(task, none()),
        ("context", "mode") => with(task, json!("briefing")),
        ("context" | "briefing", "cost_model") => with(task, json!("claude-opus-4-8")),
        ("context_for_task", "limit") => with(task, json!(1)),
        ("pack_context", "files") => with(json!({}), json!([one])),
        ("pack_context", "tokens") => with(json!({"files": [one]}), json!("1")),
        ("pack_context", "include_dependencies") => with(json!({"files": [one]}), json!(true)),
        ("pack_context", "include_tests") => with(json!({"files": [one]}), json!(false)),
        ("pack_context", "focus") => with(json!({"files": [one]}), none()),
        ("search", "pattern") => with(json!({}), json!("fn")),
        ("search", "limit") => with(json!({"pattern": "fn"}), json!(1)),
        ("search", "focus") => with(json!({"pattern": "fn"}), none()),
        ("search", "context_lines") => with(json!({"pattern": "unwrap"}), json!(0)),
        ("trace", "target") => with(json!({}), json!("alpha")),
        ("trace", "focus") => with(json!({"target": "alpha"}), none()),
        ("blast_radius" | "predict", "files") => with(json!({}), json!([three])),
        ("blast_radius" | "predict", "depth") => with(files, json!(1)),
        ("blast_radius" | "predict", "focus") => with(files, none()),
        ("call_graph", "target") => with(json!({}), json!("alpha")),
        ("call_graph", "depth") => with(json!({"target": "alpha"}), json!(2)),
        ("dead_code" | "risks", "limit") => with(json!({}), json!(1)),
        ("api_surface", "include") => with(json!({}), json!("routes")),
        ("api_surface" | "diff", "tokens") => with(json!({}), json!("1")),
        ("data_flow", "symbol") => with(json!({}), json!("alpha")),
        ("data_flow", "sink") => with(json!({"symbol": "alpha"}), json!("beta")),
        ("data_flow", "depth") => with(json!({"symbol": "alpha"}), json!(0)),
        ("data_flow", "focus") => with(json!({"symbol": "alpha"}), none()),
        ("cross_lang", "file") => with(json!({}), json!(two)),
        ("review", "since") => with(json!({}), json!("9999")),
        ("diff", "git_ref") | ("verify", "ref") => with(json!({}), json!("HEAD")),
        ("diff", "review") => with(json!({}), json!(true)),
        ("conventions", "category") => with(json!({}), json!("naming")),
        ("conventions", "strength") => with(json!({}), json!("convention")),
        ("drift", "save_baseline") => with(json!({}), json!(true)),
        ("visual", "type") => with(json!({}), json!("risk")),
        ("visual", "format") => with(json!({"type": "risk"}), json!("svg")),
        ("visual", "symbol") => with(json!({"type": "flow", "format": "json"}), json!("alpha")),
        ("visual", "files") => with(json!({"type": "diff"}), json!(three)),
        ("onboard", "format") => with(json!({}), json!("markdown")),
        ("graph", "graph_op") => with(json!({}), json!("nodes")),
        ("graph", "id") => with(json!({"graph_op": "node"}), json!(one)),
        ("graph", "from") => with(json!({"graph_op": "path", "to": three}), json!(one)),
        ("graph", "to") => with(json!({"graph_op": "path", "from": one}), json!(three)),
        ("graph", "direction") => with(json!({"graph_op": "neighbors", "id": two}), json!("in")),
        ("graph", "seeds") => with(json!({"graph_op": "subgraph"}), json!([one])),
        ("graph", "depth") => with(json!({"graph_op": "subgraph", "seeds": [one]}), json!(2)),
        ("retrieval", "retrieval_op") => with(json!({"query": "alpha"}), json!("references")),
        ("retrieval", "query") => with(json!({}), json!("alpha")),
        ("retrieval", "symbol") => with(json!({"retrieval_op": "references"}), json!("alpha")),
        ("retrieval", "seeds") => with(json!({"retrieval_op": "expand"}), json!([one])),
        ("retrieval", "depth") => with(json!({"retrieval_op": "expand", "seeds": [one]}), json!(2)),
        ("retrieval", "limit") => with(json!({"query": "helper"}), json!(1)),
        (_, "focus" | "workspace") => with(json!({}), none()),
        _ => panic!("no probe for {op} `{name}`"),
    }
}

#[cfg(feature = "visual")]
#[test]
fn every_declared_mcp_parameter_has_an_effect() {
    let dir = repo();
    let idx = rich_index(dir.path());
    let earlier = cxpak::auto_context::diff::create_snapshot(&index());
    let mut ignored = Vec::new();
    for cap in cxpak::capability::catalog() {
        for name in cap.inputs {
            let (base, changed) = mcp_probe(cap.id, name);
            let run = |mut args: Value| {
                args["op"] = json!(cap.id);
                let request = json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {"name": cap.intent.tool_name(), "arguments": args},
                });
                let snapshot = std::sync::Arc::new(std::sync::RwLock::new(Some(earlier.clone())));
                let mut response = Vec::new();
                cxpak::commands::serve::mcp_stdio_loop_with_io(
                    dir.path(),
                    &idx,
                    &snapshot,
                    format!("{request}\n").as_bytes(),
                    &mut response,
                )
                .unwrap();
                String::from_utf8(response).unwrap()
            };
            if let Some(why) = no_effect(dir.path(), run, base, changed) {
                ignored.push(format!("{} {name}: {why}", cap.id));
            }
        }
    }
    assert!(ignored.is_empty(), "{ignored:#?}");
}

#[test]
fn mcp_conventions_and_onboard_ignore_focus() {
    let dir = repo();
    let idx = rich_index(dir.path());
    for op in ["conventions", "onboard"] {
        let run = |mut args: Value| {
            args["op"] = json!(op);
            mcp(&idx, "cxpak_insight", args).to_string()
        };
        let plain = run(json!({}));
        for focus in [json!("src/nowhere"), json!(5)] {
            assert_eq!(run(json!({"focus": focus})), plain, "{op}");
        }
    }
}

#[tokio::test]
async fn http_conventions_ignores_focus() {
    use tower::ServiceExt;
    let dir = repo();
    let app = cxpak::commands::serve::build_router_for_test(
        std::sync::Arc::new(std::sync::RwLock::new(std::sync::Arc::new(rich_index(
            dir.path(),
        )))),
        std::sync::Arc::new(dir.path().to_path_buf()),
    );
    let run = |body: Value| {
        let app = app.clone();
        async move {
            let request = axum::http::Request::post("/v1/conventions")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, bytes)
        }
    };
    let plain = run(json!({})).await;
    assert!(plain.0.is_success());
    for focus in [json!("src/nowhere"), json!(5)] {
        assert_eq!(run(json!({"focus": focus})).await, plain, "{focus}");
    }
}

/// Every input the catalog declares for an LSP capability is accepted by its method.
#[test]
fn catalog_inputs_are_lsp_parameters() {
    // Not on LSP: search matches paths, and the selectors are spelled `op`.
    let not_on_lsp = [
        ("search", "context_lines"),
        ("retrieval", "retrieval_op"),
        ("graph", "graph_op"),
    ];
    for cap in cxpak::capability::catalog() {
        if !cap.projections.lsp {
            continue;
        }
        let mut words = cap.id.split('_');
        let mut method = format!("cxpak/{}", words.next().unwrap());
        for word in words {
            method += &word[..1].to_uppercase();
            method += &word[1..];
        }
        let (_, names) = cxpak::lsp::methods::LSP_PARAMS
            .iter()
            .find(|(m, _)| *m == method)
            .unwrap_or_else(|| panic!("{method} is not listed"));
        for input in cap.inputs {
            assert!(
                names.contains(input) || not_on_lsp.contains(&(cap.id, *input)),
                "{method} ignores `{input}`"
            );
        }
    }
}

#[test]
fn mcp_trace_focus_narrows_symbol_matches() {
    let dir = repo();
    let idx = rich_index(dir.path());
    // Every file of the fixture declares a `helper` symbol.
    let matches = |focus: Option<&str>| {
        let mut args = json!({"op": "trace", "target": "helper"});
        if let Some(focus) = focus {
            args["focus"] = json!(focus);
        }
        mcp_json(&idx, "cxpak_graph", args)["symbol_matches"].clone()
    };
    assert_eq!(matches(None), FILES.len());
    assert_eq!(matches(Some(FILES[3])), 1);
}

#[test]
fn every_method_answers_without_params_as_with_an_empty_object() {
    let dir = repo();
    let idx = std::sync::Arc::new(rich_index(dir.path()));
    let timestamp = regex::Regex::new(r"\d{4}-\d\d-\d\dT[\d:.]+(Z|\+\d\d:\d\d)?").unwrap();
    for (method, _) in cxpak::lsp::methods::LSP_PARAMS {
        let answer = |params| {
            let _ = std::fs::remove_dir_all(dir.path().join(".cxpak"));
            let response = over_lsp(&idx, dir.path(), method, params).to_string();
            timestamp.replace_all(&response, "<time>").into_owned()
        };
        let empty = answer(Some(json!({})));
        assert_eq!(answer(None), empty, "{method} without params");
        assert_eq!(answer(Some(Value::Null)), empty, "{method} with null");
    }
}

#[test]
fn limit_edges_over_the_language_server() {
    let dir = repo();
    let idx = std::sync::Arc::new(rich_index(dir.path()));
    for (method, base, list) in [
        ("cxpak/deadCode", json!({}), "dead_symbols"),
        ("cxpak/search", json!({"pattern": "src"}), "matches"),
        (
            "cxpak/retrieval",
            json!({"op": "search", "query": "helper"}),
            "hits",
        ),
    ] {
        let ask = |limit: Value| {
            let mut params = base.clone();
            params["limit"] = limit;
            over_lsp(&idx, dir.path(), method, Some(params))
        };
        let count = |limit: Value| {
            let got = ask(limit);
            got["result"][list]
                .as_array()
                .unwrap_or_else(|| panic!("{method}: {got}"))
                .len()
        };
        let all = count(json!(u64::MAX));
        assert!(all > 1, "{method} fixture needs more than one entry");
        assert_eq!(count(json!(0)), 0, "{method}");
        assert_eq!(count(json!(1)), 1, "{method}");
        assert_eq!(count(json!(all)), all, "{method}");
        assert_eq!(count(json!(all + 1)), all, "{method}");
        for invalid in [json!(-1), json!(1e30), json!(1.5)] {
            let got = ask(invalid.clone());
            assert!(
                got["error"]["message"]
                    .as_str()
                    .is_some_and(|m| m.contains("`limit`")),
                "{method} {invalid}: {got}"
            );
        }
    }
}

/// Status and body of one POST through the server's router.
fn over_http(
    app: &axum::Router,
    runtime: &tokio::runtime::Runtime,
    path: &str,
    body: &Value,
) -> (axum::http::StatusCode, String) {
    use tower::ServiceExt;
    let request = axum::http::Request::post(path)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    runtime.block_on(async {
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    })
}

fn router(index: CodebaseIndex, root: &std::path::Path) -> axum::Router {
    cxpak::commands::serve::build_router_for_test(
        std::sync::Arc::new(std::sync::RwLock::new(std::sync::Arc::new(index))),
        std::sync::Arc::new(root.to_path_buf()),
    )
}

#[test]
fn every_declared_http_parameter_has_an_effect() {
    let dir = repo();
    let app = router(rich_index(dir.path()), dir.path());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut ignored = Vec::new();
    for cap in cxpak::capability::catalog() {
        if !cap.projections.http {
            continue;
        }
        // The route of `graph` and of `retrieval` names its selector `op`.
        let documented: &[&str] = match cap.id {
            "conventions" => &["tokens"],
            _ => &[],
        };
        for name in cap.inputs.iter().chain(documented) {
            let path = format!("/v1/{}", cap.id);
            let (base, changed) = http_probe(cap.id, name);
            let run = |body: Value| {
                let (status, text) = over_http(&app, &runtime, &path, &body);
                format!("{status} {text}")
            };
            if let Some(why) = no_effect(dir.path(), run, base, changed) {
                ignored.push(format!("{path} {name}: {why}"));
            }
        }
    }
    assert!(ignored.is_empty(), "{ignored:#?}");
}

/// For each input an HTTP route declares, two bodies that differ only in it.
fn http_probe(id: &str, name: &str) -> (Value, Value) {
    let with = |base: Value, key: &str, value: Value| {
        let mut changed = base.clone();
        changed[key] = value;
        (base, changed)
    };
    let [one, two, three, ..] = FILES;
    let folder = || json!("src/b");
    match (id, name) {
        ("graph", "graph_op") => with(json!({}), "op", json!("nodes")),
        ("graph", "id") => with(json!({"op": "node"}), name, json!(one)),
        ("graph", "from") => with(json!({"op": "path", "to": three}), name, json!(one)),
        ("graph", "to") => with(json!({"op": "path", "from": one}), name, json!(three)),
        ("graph", "direction") => with(json!({"op": "neighbors", "id": two}), name, json!("in")),
        ("graph", "seeds") => with(json!({"op": "subgraph"}), name, json!([one])),
        ("graph", "depth") => with(json!({"op": "subgraph", "seeds": [one]}), name, json!(0)),
        ("retrieval", "retrieval_op") => with(json!({"query": "alpha"}), "op", json!("search")),
        ("retrieval", "query") => with(json!({"op": "search"}), name, json!("alpha")),
        ("retrieval", "limit") => with(json!({"op": "search", "query": "fn"}), name, json!(1)),
        ("retrieval", "symbol") => with(json!({"op": "references"}), name, json!("alpha")),
        ("retrieval", "seeds") => with(json!({"op": "expand"}), name, json!([one])),
        ("retrieval", "depth") => with(json!({"op": "expand", "seeds": [one]}), name, json!(0)),
        ("briefing", "task") => with(json!({}), name, json!("alpha")),
        ("briefing", "tokens") => with(json!({"task": "alpha"}), name, json!(1)),
        ("briefing", "focus") => with(json!({"task": "alpha"}), name, folder()),
        ("briefing", "cost_model") => {
            with(json!({"task": "alpha"}), name, json!("claude-opus-4-8"))
        }
        ("call_graph", "target") => with(json!({}), name, json!("alpha")),
        ("call_graph", "depth") => with(json!({"target": "alpha"}), name, json!(2)),
        ("call_graph" | "dead_code" | "architecture", "workspace" | "focus") => {
            with(json!({}), name, folder())
        }
        ("dead_code" | "risks", "limit") => with(json!({}), name, json!(1)),
        ("risks" | "security_surface" | "drift", "focus") => with(json!({}), name, folder()),
        ("drift", "save_baseline") => with(json!({}), name, json!(true)),
        ("data_flow", "symbol") => with(json!({}), name, json!("alpha")),
        ("data_flow", "sink") => with(json!({"symbol": "alpha"}), name, json!("beta")),
        ("data_flow", "depth") => with(json!({"symbol": "alpha"}), name, json!(0)),
        ("data_flow", "focus") => with(json!({"symbol": "alpha"}), name, folder()),
        ("cross_lang", "file") => with(json!({}), name, json!(two)),
        ("cross_lang", "focus") => with(json!({}), name, json!("src/nowhere")),
        // `three` changes with files under src/a only, so a src/b focus must drop them.
        ("predict", "files") => with(json!({}), name, json!([three])),
        ("predict", "depth") => with(json!({"files": [three]}), name, json!(0)),
        ("predict", "focus") => with(json!({"files": [three]}), name, folder()),
        ("conventions", "category") => with(json!({}), name, json!("naming")),
        ("conventions", "strength") => with(json!({}), name, json!("convention")),
        ("conventions", "tokens") => with(json!({}), name, json!(1)),
        other => panic!("no HTTP request exercises {other:?}"),
    }
}

#[test]
fn http_parameters_select_what_the_other_surfaces_select() {
    let dir = repo();
    let app = router(rich_index(dir.path()), dir.path());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let get = |path: &str, body: Value| -> Value {
        let (status, text) = over_http(&app, &runtime, path, &body);
        assert_eq!(status, 200, "{path} {body}: {text}");
        serde_json::from_str(&text).unwrap()
    };
    let [one, two, _, four, five] = FILES;

    let all = get("/v1/dead_code", json!({}));
    let limited = get("/v1/dead_code", json!({"limit": 1}));
    assert_eq!(limited["dead_symbols"].as_array().unwrap().len(), 1);
    assert_eq!(limited["total"], all["total"]);
    assert_eq!(
        get("/v1/dead_code", json!({"workspace": "src/b"})),
        get("/v1/dead_code", json!({"focus": "src/b"}))
    );
    assert_eq!(
        get(
            "/v1/dead_code",
            json!({"focus": "src/a", "workspace": "src/b"})
        ),
        get("/v1/dead_code", json!({"focus": "src/a"}))
    );
    assert_eq!(
        get("/v1/architecture", json!({"workspace": "src/b"})),
        get("/v1/architecture", json!({"focus": "src/b"}))
    );
    assert_eq!(
        get("/v1/risks", json!({"limit": 2}))["risks"],
        json!(get("/v1/risks", json!({}))["risks"].as_array().unwrap()[..2])
    );

    let edges = |body| {
        get("/v1/call_graph", body)["edges"]
            .as_array()
            .unwrap()
            .len()
    };
    assert_eq!(edges(json!({"target": "alpha", "depth": 2})), 2);
    assert_eq!(edges(json!({"depth": 2})), 3);
    assert_eq!(edges(json!({"target": "nothing", "depth": 2})), 0);
    assert_eq!(edges(json!({"workspace": "src/b"})), 1);

    let between = get("/v1/cross_lang", json!({"file": four}));
    assert_eq!(between["edges"][0]["source_file"], one);
    for file in [two, five] {
        assert_eq!(
            get("/v1/cross_lang", json!({"file": file}))["edges"],
            json!([])
        );
    }

    for (path, body) in [
        ("/v1/dead_code", json!({"limit": "one"})),
        ("/v1/risks", json!({"limit": -1})),
        ("/v1/call_graph", json!({"depth": "two"})),
        ("/v1/drift", json!({"save_baseline": "yes"})),
        ("/v1/data_flow", json!({"symbol": "alpha", "sink": 5})),
        ("/v1/cross_lang", json!({"file": 5})),
    ] {
        let (status, text) = over_http(&app, &runtime, path, &body);
        assert_eq!(status, 422, "{path} {body}: {text}");
    }
    let (status, text) = over_http(&app, &runtime, "/v1/cross_lang", &json!({"file": "../x"}));
    assert_eq!(status, 400, "{text}");
}

#[test]
fn http_dead_code_without_parameters_is_the_unfocused_detection() {
    let dir = repo();
    let idx = rich_index(dir.path());
    let dead = cxpak::intelligence::dead_code::detect_dead_code(&idx, None);
    let expected = json!({"total": dead.len(), "dead_symbols": dead});
    let app = router(idx, dir.path());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (status, text) = over_http(&app, &runtime, "/v1/dead_code", &json!({}));
    assert_eq!(status, 200, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), expected);
}
