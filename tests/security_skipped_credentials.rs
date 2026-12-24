//! The security surface names committed files the scanner skips as credential material.
#![cfg(feature = "daemon")]

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use axum::body::Body;
use axum::http::Request;
use cxpak::commands::serve::{
    build_index, build_index_with_workspace, build_router_for_test, mcp_stdio_loop_with_io,
    SharedSnapshot,
};
use cxpak::index::CodebaseIndex;
use serde_json::{json, Value};
use tower::ServiceExt;

const SECRET: &str = "zebra_marker";

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    git2::Repository::init(&root).unwrap();
    write(&root, "src/main.rs", "fn main() {}\n");
    track(&root, &["src/main.rs"]);
    (dir, root)
}

/// Adds `names` to the git index, whatever the ignore rules say.
fn track(root: &Path, names: &[&str]) {
    let repo = git2::Repository::open(root).unwrap();
    let mut index = repo.index().unwrap();
    for name in names {
        index.add_path(Path::new(name)).unwrap();
    }
    index.write().unwrap();
}

fn commit_file(root: &Path, rel: &str, content: &str) {
    write(root, rel, content);
    track(root, &[rel]);
}

async fn post(index: CodebaseIndex, root: &Path, route: &str, body: Value) -> Value {
    let shared = Arc::new(RwLock::new(Arc::new(index)));
    let app = build_router_for_test(shared, Arc::new(root.to_path_buf()));
    let request = Request::builder()
        .method("POST")
        .uri(route)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn surface(root: &Path) -> Value {
    let index = build_index(root).unwrap();
    post(index, root, "/v1/security_surface", json!({})).await
}

fn listed(response: &Value) -> Vec<String> {
    response["skipped_credential_files"]
        .as_array()
        .unwrap_or_else(|| panic!("no list in {response}"))
        .iter()
        .map(|entry| {
            assert_eq!(entry["reason"], "credential_name", "{entry}");
            entry["path"].as_str().unwrap().to_string()
        })
        .collect()
}

fn mcp(root: &Path, index: &CodebaseIndex) -> Value {
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params":
        {"name": "cxpak_insight", "arguments": {"op": "security_surface"}}});
    let snapshot: SharedSnapshot = Arc::new(RwLock::new(None));
    let mut output = Vec::new();
    mcp_stdio_loop_with_io(
        root,
        index,
        &snapshot,
        std::io::Cursor::new(format!("{request}\n")),
        &mut output,
    )
    .unwrap();
    let envelope: Value = serde_json::from_slice(&output).unwrap();
    serde_json::from_str(envelope["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn tracked_key_file_is_listed_on_every_transport_without_content() {
    let (_dir, root) = repo();
    commit_file(&root, "deploy_key", SECRET);
    let index = build_index(&root).unwrap();

    #[allow(unused_mut)]
    let mut responses = vec![
        post(index.clone(), &root, "/v1/security_surface", json!({})).await,
        post(index.clone(), &root, "/security_surface", json!({})).await,
        mcp(&root, &index),
    ];
    #[cfg(feature = "lsp")]
    responses.push(
        cxpak::lsp::methods::handle_custom_method(
            "cxpak/securitySurface",
            Value::Null,
            &index,
            &root,
        )
        .unwrap()
        .unwrap(),
    );

    for response in responses {
        assert_eq!(listed(&response), ["deploy_key"]);
        let text = response.to_string();
        assert!(!text.contains(SECRET), "{text}");
    }
}

#[tokio::test]
async fn only_tracked_files_are_listed_whatever_the_ignore_rules_say() {
    let (_dir, root) = repo();
    write(&root, ".gitignore", ".env\nprod.env\n");
    write(&root, ".env", SECRET);
    write(&root, "id_rsa", SECRET);
    commit_file(&root, "prod.env", SECRET);

    assert_eq!(listed(&surface(&root).await), ["prod.env"]);
}

#[tokio::test]
async fn repository_without_such_files_gives_an_empty_list() {
    let (_dir, root) = repo();
    let response = surface(&root).await;

    assert!(listed(&response).is_empty());
    let mut keys: Vec<&String> = response.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "exposure_scores",
            "input_validation_gaps",
            "secret_patterns",
            "skipped_credential_files",
            "sql_injection_surface",
            "unprotected_endpoints",
        ]
    );
}

/// Each name gets its own repository, so case variants do not collide on a
/// case-insensitive file system.
#[test]
fn every_corpus_secret_name_is_listed_when_tracked() {
    let corpus = include_str!("fixtures/secret_file_names.txt");
    let (excluded, _) = corpus.split_once("\n[known-gaps]\n").unwrap();
    let mut checked = 0;
    let mut missing = Vec::new();
    for name in excluded.lines().map(str::trim) {
        if name.is_empty() || name.starts_with('#') {
            continue;
        }
        let (_dir, root) = repo();
        let nested = format!("sub/dir/{name}");
        commit_file(&root, name, SECRET);
        commit_file(&root, &nested, SECRET);
        let response = mcp(&root, &build_index(&root).unwrap());
        let mut expected = vec![name.to_string(), nested];
        expected.sort();
        if listed(&response) != expected {
            missing.push(name);
        }
        checked += 1;
    }
    assert!(checked > 0, "corpus is empty");
    assert!(missing.is_empty(), "not listed: {missing:#?}");
}

#[tokio::test]
async fn list_follows_files_added_and_removed_after_indexing() {
    let (_dir, root) = repo();
    let index = build_index(&root).unwrap();
    let ask = |index: CodebaseIndex| post(index, &root, "/v1/security_surface", json!({}));

    commit_file(&root, "deploy_key", SECRET);
    assert_eq!(listed(&ask(index.clone()).await), ["deploy_key"]);

    std::fs::remove_file(root.join("deploy_key")).unwrap();
    assert!(listed(&ask(index).await).is_empty());
}

#[tokio::test]
async fn list_follows_git_add_and_git_rm_cached() {
    let (_dir, root) = repo();
    write(&root, "deploy_key", SECRET);
    let index = build_index(&root).unwrap();
    let ask = |index: CodebaseIndex| post(index, &root, "/v1/security_surface", json!({}));
    assert!(listed(&ask(index.clone()).await).is_empty());

    track(&root, &["deploy_key"]);
    assert_eq!(listed(&ask(index.clone()).await), ["deploy_key"]);

    let mut git_index = git2::Repository::open(&root).unwrap().index().unwrap();
    git_index.remove_path(Path::new("deploy_key")).unwrap();
    git_index.write().unwrap();
    assert!(root.join("deploy_key").is_file());
    assert!(listed(&ask(index).await).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn tracked_symlink_to_a_credential_file_is_listed() {
    let (_dir, root) = repo();
    write(&root, ".env", SECRET);
    std::os::unix::fs::symlink(".env", root.join("settings")).unwrap();
    track(&root, &["settings"]);

    assert_eq!(listed(&surface(&root).await), ["settings"]);
}

#[tokio::test]
async fn focus_and_workspace_limit_the_list() {
    let (_dir, root) = repo();
    commit_file(&root, "deploy_key", SECRET);
    commit_file(&root, "api/id_rsa", SECRET);
    commit_file(&root, "web/.env", SECRET);

    let all = surface(&root).await;
    assert_eq!(listed(&all), ["api/id_rsa", "deploy_key", "web/.env"]);

    let index = build_index(&root).unwrap();
    let focused = post(
        index,
        &root,
        "/v1/security_surface",
        json!({"focus": "api/"}),
    )
    .await;
    assert_eq!(listed(&focused), ["api/id_rsa"]);

    let scoped = build_index_with_workspace(&root, Some("web")).unwrap();
    assert_eq!(listed(&mcp(&root, &scoped)), ["web/.env"]);
}

#[tokio::test]
async fn cxpakignore_limits_the_list() {
    let (_dir, root) = repo();
    write(&root, ".cxpakignore", "fixtures/\n");
    commit_file(&root, "fixtures/id_rsa", SECRET);
    commit_file(&root, "deploy_key", SECRET);

    assert_eq!(listed(&surface(&root).await), ["deploy_key"]);
}

#[tokio::test]
async fn without_a_git_repository_every_skipped_file_is_listed() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    write(&root, "src/main.rs", "fn main() {}\n");
    write(&root, "deploy_key", SECRET);
    write(&root, "web/.env", SECRET);

    assert_eq!(listed(&surface(&root).await), ["deploy_key", "web/.env"]);
}

#[tokio::test]
async fn linked_worktree_lists_its_own_tracked_files() {
    let (_dir, root) = repo();
    let repo = git2::Repository::open(&root).unwrap();
    let tree_id = repo.index().unwrap().write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let sig = git2::Signature::now("t", "t@t").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "c", &tree, &[])
        .unwrap();
    let outside = tempfile::TempDir::new().unwrap();
    let linked = outside.path().canonicalize().unwrap().join("linked");
    repo.worktree("linked", &linked, None).unwrap();
    commit_file(&linked, "deploy_key", SECRET);

    assert_eq!(listed(&surface(&linked).await), ["deploy_key"]);
    assert!(listed(&surface(&root).await).is_empty());
}

#[tokio::test]
async fn tracked_files_of_a_submodule_are_listed() {
    let (_dir, root) = repo();
    let child = root.join("libs/child");
    let child_repo = git2::Repository::init(&child).unwrap();
    commit_file(&child, "deploy_key", SECRET);
    write(&child, ".env", SECRET);
    let tree_id = child_repo.index().unwrap().write_tree().unwrap();
    let tree = child_repo.find_tree(tree_id).unwrap();
    let sig = git2::Signature::now("t", "t@t").unwrap();
    child_repo
        .commit(Some("HEAD"), &sig, &sig, "c", &tree, &[])
        .unwrap();
    track(&root, &["libs/child"]);

    assert_eq!(listed(&surface(&root).await), ["libs/child/deploy_key"]);
}

const IN_UNSCANNED_FOLDERS: [&str; 3] =
    ["build/id_rsa", "node_modules/pkg/.env", "vendor/deploy_key"];

#[tokio::test]
async fn tracked_files_in_folders_never_scanned_are_listed() {
    let (_dir, root) = repo();
    for name in IN_UNSCANNED_FOLDERS {
        commit_file(&root, name, SECRET);
    }

    assert_eq!(listed(&surface(&root).await), IN_UNSCANNED_FOLDERS);
}

#[tokio::test]
async fn without_git_files_in_folders_never_scanned_are_not_listed() {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    write(&root, "src/main.rs", "fn main() {}\n");
    write(&root, "deploy_key", SECRET);
    for name in IN_UNSCANNED_FOLDERS {
        write(&root, name, SECRET);
    }

    assert_eq!(listed(&surface(&root).await), ["deploy_key"]);
}
