//! No diff, review or verify response may carry content of a credential file.
#![cfg(feature = "daemon")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, RwLock};

use axum::body::Body;
use axum::http::Request;
use cxpak::commands::diff::extract_changes;
use cxpak::commands::serve::{build_index, SharedSnapshot};
use serde_json::{json, Value};
use tower::ServiceExt;

const SECRET: &str = "zebra_marker";

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// Ten distinct lines, each carrying the marker, so a one-line edit still reads as a rename.
fn secret_body(tag: &str) -> String {
    (0..10)
        .map(|i| format!("{SECRET}_{tag}_{i}=value number {i}\n"))
        .collect()
}

fn repo() -> (tempfile::TempDir, PathBuf, git2::Repository) {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let repo = git2::Repository::init(&root).unwrap();
    (dir, root, repo)
}

/// Makes the index match the working tree, deletions included.
fn stage_all(repo: &git2::Repository) {
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"].iter(), git2::IndexAddOption::FORCE, None)
        .unwrap();
    index.update_all(["*"].iter(), None).unwrap();
    index.write().unwrap();
}

fn commit_all(repo: &git2::Repository) {
    stage_all(repo);
    let tree_id = repo.index().unwrap().write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let sig = git2::Signature::now("t", "t@t").unwrap();
    let parent = repo.head().ok().map(|h| h.peel_to_commit().unwrap());
    let parents: Vec<&git2::Commit> = parent.iter().collect();
    repo.commit(Some("HEAD"), &sig, &sig, "c", &tree, &parents)
        .unwrap();
}

fn shown(root: &Path, git_ref: Option<&str>) -> (Vec<String>, String) {
    let changes = extract_changes(root, git_ref).unwrap();
    (
        changes.iter().map(|c| c.path.clone()).collect(),
        changes.iter().map(|c| c.diff_text.clone()).collect(),
    )
}

/// An ordinary change beside a modified, an added and a deleted credential file.
fn changed_repo() -> (tempfile::TempDir, PathBuf) {
    let (dir, root, repo) = repo();
    write(&root, ".env", &secret_body("old_env"));
    write(&root, "credentials.json", &secret_body("old_json"));
    write(&root, "src/lib.rs", "pub fn first_name() {}\n");
    commit_all(&repo);
    write(&root, ".env", &secret_body("new_env"));
    std::fs::remove_file(root.join("credentials.json")).unwrap();
    write(&root, "secrets.yml", &secret_body("added"));
    write(&root, "src/lib.rs", "pub fn second_name() {}\n");
    stage_all(&repo);
    (dir, root)
}

#[test]
fn diff_omits_changed_added_and_deleted_credential_files() {
    let (_dir, root) = changed_repo();

    let (paths, text) = shown(&root, None);

    assert_eq!(paths, ["src/lib.rs"]);
    assert!(!text.contains(SECRET), "{text}");
}

/// Renames `from` to `to` over a commit holding both, and checks the diff of the staged
/// rename and then of the committed one.
fn assert_rename_withheld(from: &str, to: &str, existing_target: bool, edit: bool) {
    let (_dir, root, repo) = repo();
    write(&root, from, &secret_body("moved"));
    if existing_target {
        write(
            &root,
            to,
            &(0..10)
                .map(|i| format!("setting {i}\n"))
                .collect::<String>(),
        );
    }
    write(&root, "src/lib.rs", "pub fn first_name() {}\n");
    commit_all(&repo);

    std::fs::rename(root.join(from), root.join(to)).unwrap();
    if edit {
        let body = std::fs::read_to_string(root.join(to)).unwrap();
        write(&root, to, &body.replace("number 3", "number three"));
    }
    stage_all(&repo);

    for git_ref in [None, Some("HEAD~1")] {
        if git_ref.is_some() {
            commit_all(&repo);
        }
        let (paths, text) = shown(&root, git_ref);
        assert!(
            paths.is_empty() && !text.contains(SECRET),
            "{from} -> {to} at {git_ref:?}: {paths:?}\n{text}"
        );
    }
}

#[test]
fn diff_judges_the_old_name_of_a_rename() {
    assert_rename_withheld(".env", "settings.txt", false, false);
}

#[test]
fn diff_judges_the_new_name_of_a_rename() {
    assert_rename_withheld("notes.txt", "id_rsa", false, false);
}

#[test]
fn diff_follows_a_rename_that_also_edits() {
    assert_rename_withheld(".env", "settings.txt", false, true);
}

#[test]
fn diff_follows_a_rename_over_an_existing_file() {
    assert_rename_withheld(".env", "config.txt", true, false);
}

#[test]
fn diff_shows_an_ordinary_rename_in_full() {
    let (_dir, root, repo) = repo();
    write(&root, "a.txt", "one\ntwo\nthree\nfour\nfive\n");
    commit_all(&repo);
    std::fs::rename(root.join("a.txt"), root.join("b.txt")).unwrap();
    stage_all(&repo);

    let (paths, text) = shown(&root, None);

    assert_eq!(paths, ["a.txt", "b.txt"]);
    assert_eq!(text.matches("three").count(), 2, "{text}");
}

#[test]
fn cli_diff_omits_credential_files() {
    let (_dir, root) = changed_repo();

    let out = Command::new(env!("CARGO_BIN_EXE_cxpak"))
        .args(["diff", "--tokens", "10k"])
        .arg(&root)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();

    assert!(out.status.success(), "{text}");
    assert!(text.contains("second_name"), "{text}");
    assert!(!text.contains(SECRET), "{text}");
}

fn mcp(root: &Path, tool: &str, args: Value) -> String {
    let index = build_index(root).unwrap();
    let snapshot: SharedSnapshot = Arc::new(RwLock::new(None));
    let reply = cxpak::commands::serve::handle_tool_call(
        Some(json!(1)),
        tool,
        &args,
        &index,
        root,
        &snapshot,
    );
    reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{reply}"))
        .to_string()
}

#[test]
fn mcp_diff_omits_credential_files() {
    let (_dir, root) = changed_repo();

    let text = mcp(&root, "cxpak_diff", json!({ "review": true }));
    let result: Value = serde_json::from_str(&text).unwrap();

    assert_eq!(result["changed_files"], 1, "{text}");
    assert_eq!(result["review"]["changed_paths"], json!(["src/lib.rs"]));
    assert!(!text.contains(SECRET), "{text}");
}

#[test]
fn mcp_diff_omits_a_capitalised_name_under_non_ascii_folders() {
    let (_dir, root, repo) = repo();
    write(&root, "src/lib.rs", "pub fn first_name() {}\n");
    commit_all(&repo);
    write(&root, "données/秘密/SECRETS.YML", &secret_body("capitals"));
    write(&root, "src/lib.rs", "pub fn second_name() {}\n");
    stage_all(&repo);

    let text = mcp(&root, "cxpak_diff", json!({ "review": true }));
    let result: Value = serde_json::from_str(&text).unwrap();

    assert_eq!(result["review"]["changed_paths"], json!(["src/lib.rs"]));
    assert!(!text.contains(SECRET), "{text}");
}

/// (scan root, credential file below it): the pattern's folder is partly or wholly the root's.
const IN_TOOL_FOLDER: &[(&str, &str)] = &[
    (".kube", "config"),
    (".dbeaver", "credentials-config.json"),
    (".docker", "config.json"),
    (".config", "composer/auth.json"),
    (".aws/sso", "cache/0a1b.json"),
    ("etc/kubernetes", "admin.conf"),
];

/// A repository rooted at `folder` with a changed (or deleted) credential file and source file.
fn tool_folder_repo(folder: &str, file: &str, delete: bool) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap().join(folder);
    std::fs::create_dir_all(&root).unwrap();
    let repo = git2::Repository::init(&root).unwrap();
    write(&root, file, &secret_body("old"));
    write(&root, "src/lib.rs", "pub fn first_name() {}\n");
    commit_all(&repo);
    if delete {
        std::fs::remove_file(root.join(file)).unwrap();
    } else {
        write(&root, file, &secret_body("new"));
    }
    write(&root, "src/lib.rs", "pub fn second_name() {}\n");
    stage_all(&repo);
    (dir, root)
}

#[tokio::test]
async fn no_diff_surface_shows_a_credential_file_from_inside_its_folder() {
    for (folder, file) in IN_TOOL_FOLDER {
        for delete in [false, true] {
            let (_dir, root) = tool_folder_repo(folder, file, delete);
            let (paths, text) = shown(&root, None);
            assert_eq!(paths, ["src/lib.rs"], "{folder}/{file}");
            assert!(!text.contains(SECRET), "{folder}/{file}: {text}");
        }
        let (_dir, root) = tool_folder_repo(folder, file, false);

        let out = Command::new(env!("CARGO_BIN_EXE_cxpak"))
            .args(["diff", "--tokens", "10k", "."])
            .current_dir(&root)
            .output()
            .unwrap();
        let cli = String::from_utf8(out.stdout).unwrap();
        assert!(cli.contains("second_name"), "{folder}: {cli}");

        let mcp = mcp(&root, "cxpak_diff", json!({ "review": true }));

        let index = build_index(&root).unwrap();
        let router = cxpak::commands::serve::build_router_for_test(
            Arc::new(RwLock::new(Arc::new(index))),
            Arc::new(root),
        );
        let request = Request::builder().uri("/diff").body(Body::empty()).unwrap();
        let response = router.oneshot(request).await.unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let http = String::from_utf8(body.to_vec()).unwrap();
        assert!(http.contains("src/lib.rs"), "{folder}: {http}");

        for text in [cli, mcp, http] {
            assert!(!text.contains(SECRET), "{folder}/{file}: {text}");
        }
    }
}

#[tokio::test]
async fn http_diff_omits_credential_files() {
    let (_dir, root) = changed_repo();
    let index = build_index(&root).unwrap();
    let router = cxpak::commands::serve::build_router_for_test(
        Arc::new(RwLock::new(Arc::new(index))),
        Arc::new(root),
    );

    let request = Request::builder().uri("/diff").body(Body::empty()).unwrap();
    let response = router.oneshot(request).await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    let result: Value = serde_json::from_str(&text).unwrap();

    assert_eq!(result["changed_files"], 1, "{text}");
    assert!(!text.contains(SECRET), "{text}");
}

#[test]
fn review_does_not_call_a_changed_credential_file_missing() {
    let (_dir, root, repo) = repo();
    for round in 0..4 {
        write(&root, ".env", &format!("ROUND={round}\n"));
        write(
            &root,
            "src/config.rs",
            &format!("pub fn round_{round}() {{}}\n"),
        );
        commit_all(&repo);
    }
    write(&root, ".env", "ROUND=next\n");
    write(&root, "src/config.rs", "pub fn round_next() {}\n");

    let text = mcp(&root, "cxpak_diff", json!({ "review": true }));
    let result: Value = serde_json::from_str(&text).unwrap();

    assert_eq!(result["review"]["omissions"], json!([]), "{text}");
}

/// Functions in the repository's dominant style, so a `PascalCase` one is a violation.
fn snake_case_functions() -> String {
    (0..20)
        .map(|i| format!("pub fn ordinary_name_{i}() {{}}\n"))
        .collect()
}

#[test]
fn mcp_verify_does_not_read_a_credential_file() {
    let (_dir, root, repo) = repo();
    write(&root, "src/lib.rs", &snake_case_functions());
    write(&root, ".env.old.rs", "pub fn ZebraMarkerMoved() {}\n");
    commit_all(&repo);
    write(&root, ".env.new.rs", "pub fn ZebraMarkerAdded() {}\n");
    write(&root, "src/added.rs", "pub fn OrdinaryViolation() {}\n");
    std::fs::rename(root.join(".env.old.rs"), root.join("src/moved.rs")).unwrap();
    stage_all(&repo);

    let text = mcp(&root, "cxpak_verify", json!({}));

    assert!(text.contains("OrdinaryViolation"), "{text}");
    assert!(!text.contains("ZebraMarker"), "{text}");
}

#[test]
fn diff_follows_a_rename_among_many_deletions() {
    let (_dir, root, repo) = repo();
    for i in 0..1100 {
        write(&root, &format!("aa/{i}.txt"), &format!("filler {i}\n"));
    }
    write(&root, "zz/.env", &secret_body("moved"));
    commit_all(&repo);
    std::fs::remove_dir_all(root.join("aa")).unwrap();
    std::fs::rename(root.join("zz/.env"), root.join("zz/settings.txt")).unwrap();
    stage_all(&repo);

    let (paths, text) = shown(&root, None);

    assert_eq!(paths.len(), 1100, "{:?}", &paths[1099..]);
    assert!(!text.contains(SECRET));
}
