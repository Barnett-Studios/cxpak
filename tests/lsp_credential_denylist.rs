//! No LSP response may carry content of a file the scanner refuses to index.
//!
//! `hover` answers only when the word under the cursor names an indexed symbol, so every
//! probed file here holds that symbol's name: a `Some` answer means the file was read.
#![cfg(feature = "lsp")]

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use cxpak::commands::serve::SharedIndex;
use cxpak::lsp::CxpakLspBackend;
use tower_lsp::lsp_types::{
    DidChangeTextDocumentParams, DidOpenTextDocumentParams, HoverParams, Position,
    TextDocumentContentChangeEvent, TextDocumentIdentifier, TextDocumentItem,
    TextDocumentPositionParams, Url, VersionedTextDocumentIdentifier,
};
use tower_lsp::{LanguageServer, LspService};

const PROBE: &str = "zebra_symbol";

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn commit_all(repo: &git2::Repository) {
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"].iter(), git2::IndexAddOption::FORCE, None)
        .unwrap();
    index.write().unwrap();
    let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
    let sig = git2::Signature::now("t", "t@t").unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
}

/// A repository whose index holds the probe symbol.
fn workspace() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::TempDir::new().unwrap();
    git2::Repository::init(dir.path()).unwrap();
    write(dir.path(), "src/lib.rs", "pub fn zebra_symbol() {}\n");
    let root = cxpak::lsp::workspace_root(dir.path()).unwrap();
    (dir, root)
}

fn serve(root: &Path) -> (LspService<CxpakLspBackend>, SharedIndex) {
    let index = cxpak::commands::serve::build_index(root).unwrap();
    let shared: SharedIndex = Arc::new(RwLock::new(Arc::new(index)));
    let path = Arc::new(root.to_path_buf());
    let backend_index = Arc::clone(&shared);
    let (service, _socket) =
        LspService::new(move |client| CxpakLspBackend::new(client, backend_index, path));
    (service, shared)
}

fn uri(root: &Path, rel: &str) -> Url {
    Url::from_file_path(root.join(rel)).unwrap()
}

async fn hovers(service: &LspService<CxpakLspBackend>, uri: Url) -> bool {
    let params = HoverParams {
        text_document_position_params: TextDocumentPositionParams {
            text_document: TextDocumentIdentifier { uri },
            position: Position {
                line: 0,
                character: 0,
            },
        },
        work_done_progress_params: Default::default(),
    };
    service.inner().hover(params).await.unwrap().is_some()
}

async fn open(service: &LspService<CxpakLspBackend>, uri: Url) {
    service
        .inner()
        .did_open(DidOpenTextDocumentParams {
            text_document: TextDocumentItem {
                uri,
                language_id: "plaintext".into(),
                version: 1,
                text: PROBE.into(),
            },
        })
        .await;
}

#[tokio::test]
async fn hover_does_not_read_a_credential_file_from_disk() {
    let (_dir, root) = workspace();
    let denied = [
        ".env",
        ".env.local",
        "id_rsa",
        "credentials.json",
        "config/server.key",
    ];
    for rel in denied {
        write(&root, rel, PROBE);
    }
    let (service, _) = serve(&root);

    for rel in denied {
        assert!(!hovers(&service, uri(&root, rel)).await, "{rel} was read");
    }
}

#[tokio::test]
async fn hover_does_not_read_a_file_the_ignore_rules_exclude() {
    let (_dir, root) = workspace();
    write(&root, ".gitignore", "from_gitignore.txt\n");
    write(&root, ".cxpakignore", "from_cxpakignore.txt\n");
    let denied = [
        "from_gitignore.txt",
        "from_cxpakignore.txt",
        "dist/built_in.txt",
    ];
    for rel in denied {
        write(&root, rel, PROBE);
    }
    let (service, _) = serve(&root);

    for rel in denied {
        assert!(!hovers(&service, uri(&root, rel)).await, "{rel} was read");
    }
}

#[tokio::test]
async fn hover_still_reads_an_ordinary_file_that_is_not_indexed() {
    let (_dir, root) = workspace();
    let (service, _) = serve(&root);
    write(&root, "src/fresh/new.rs", PROBE);

    assert!(hovers(&service, uri(&root, "src/fresh/new.rs")).await);
}

#[tokio::test]
async fn hover_does_not_answer_from_an_open_credential_file() {
    let (_dir, root) = workspace();
    let (service, _) = serve(&root);

    open(&service, uri(&root, "notes.txt")).await;
    assert!(hovers(&service, uri(&root, "notes.txt")).await);

    // Never saved to disk, so only the name can be judged.
    open(&service, uri(&root, ".env")).await;
    assert!(!hovers(&service, uri(&root, ".env")).await);

    let changed = uri(&root, "credentials.json");
    service
        .inner()
        .did_change(DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier {
                uri: changed.clone(),
                version: 2,
            },
            content_changes: vec![TextDocumentContentChangeEvent {
                range: None,
                range_length: None,
                text: PROBE.into(),
            }],
        })
        .await;
    assert!(!hovers(&service, changed).await);
}

#[cfg(unix)]
#[tokio::test]
async fn hover_does_not_reach_a_credential_file_through_a_symlink() {
    use std::os::unix::fs::symlink;

    let (_dir, root) = workspace();
    write(&root, ".env", PROBE);
    symlink(root.join(".env"), root.join("indexed_link.txt")).unwrap();
    let (service, _) = serve(&root);
    let listed = cxpak::scanner::Scanner::new(&root).unwrap().scan().unwrap();
    assert!(
        listed
            .iter()
            .all(|f| !f.relative_path.ends_with("_link.txt")),
        "{listed:?}"
    );
    symlink(root.join(".env"), root.join("later_link.txt")).unwrap();

    assert!(!hovers(&service, uri(&root, "indexed_link.txt")).await);
    assert!(!hovers(&service, uri(&root, "later_link.txt")).await);

    open(&service, uri(&root, "later_link.txt")).await;
    assert!(!hovers(&service, uri(&root, "later_link.txt")).await);
}

#[cfg(unix)]
#[tokio::test]
async fn watcher_does_not_index_a_symlink_to_a_credential_file() {
    use cxpak::daemon::watcher::FileChange;

    let (_dir, root) = workspace();
    write(&root, ".env", PROBE);
    let (_service, shared) = serve(&root);
    let link = root.join("later_link.txt");
    std::os::unix::fs::symlink(root.join(".env"), &link).unwrap();

    let changes = [FileChange::Created(link)];
    assert!(cxpak::commands::serve::process_watcher_changes(&changes, &root, &shared).is_none());
}

#[tokio::test]
async fn hover_does_not_read_outside_the_workspace() {
    let (_dir, root) = workspace();
    let outside = tempfile::TempDir::new_in(root.parent().unwrap()).unwrap();
    write(outside.path(), "plain.txt", PROBE);
    let outside_name = outside.path().file_name().unwrap().to_str().unwrap();
    let (service, _) = serve(&root);

    // `%2F` hides the dot segment from URL normalisation; `to_file_path` decodes it.
    let root_uri = Url::from_file_path(&root).unwrap();
    let escaping = Url::parse(&format!("{root_uri}/..%2F{outside_name}%2Fplain.txt")).unwrap();
    assert!(escaping.to_file_path().unwrap().starts_with(&root));
    assert!(!hovers(&service, escaping).await);

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.path().join("plain.txt"), root.join("out.txt")).unwrap();
        assert!(!hovers(&service, uri(&root, "out.txt")).await);
    }
}

#[tokio::test]
async fn hover_judges_a_differently_cased_name_by_the_file_it_opens() {
    let (_dir, root) = workspace();
    write(&root, ".env", PROBE);
    if !root.join(".ENV").exists() {
        return; // case-sensitive file system: `.ENV` names no file
    }
    let (service, _) = serve(&root);

    assert!(!hovers(&service, uri(&root, ".ENV")).await);
    open(&service, uri(&root, ".ENV")).await;
    assert!(!hovers(&service, uri(&root, ".ENV")).await);
}

#[tokio::test]
async fn hover_judges_capitals_under_non_ascii_folders() {
    let (_dir, root) = workspace();
    let denied = [
        "données/秘密/CREDENTIALS.JSON",
        "données/秘密/.Docker/Config.json",
    ];
    for rel in denied {
        write(&root, rel, PROBE);
    }
    write(&root, "données/秘密/notes.txt", PROBE);
    let (service, _) = serve(&root);

    assert!(hovers(&service, uri(&root, "données/秘密/notes.txt")).await);
    for rel in denied {
        assert!(!hovers(&service, uri(&root, rel)).await, "{rel} was read");
    }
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

#[tokio::test]
async fn hover_and_watcher_skip_a_credential_file_from_inside_its_folder() {
    use cxpak::daemon::watcher::FileChange;

    for (folder, file) in IN_TOOL_FOLDER {
        let dir = tempfile::TempDir::new().unwrap();
        let repo_root = dir.path().join(folder);
        std::fs::create_dir_all(&repo_root).unwrap();
        git2::Repository::init(&repo_root).unwrap();
        write(&repo_root, "src/lib.rs", "pub fn zebra_symbol() {}\n");
        let root = cxpak::lsp::workspace_root(&repo_root).unwrap();
        let (service, shared) = serve(&root);
        write(&root, file, PROBE);
        write(&root, "notes.txt", PROBE);

        assert!(hovers(&service, uri(&root, "notes.txt")).await);
        assert!(!hovers(&service, uri(&root, file)).await, "{folder}/{file}");

        let changes = [FileChange::Created(root.join(file))];
        assert!(
            cxpak::commands::serve::process_watcher_changes(&changes, &root, &shared).is_none(),
            "{folder}/{file}"
        );
        let changes = [FileChange::Created(root.join("notes.txt"))];
        assert!(
            cxpak::commands::serve::process_watcher_changes(&changes, &root, &shared).is_some()
        );
    }
}

#[test]
fn lsp_diff_omits_credential_files() {
    let (_dir, root) = workspace();
    write(&root, ".env", "TOKEN=old-env\n");
    write(&root, "credentials.json", "{\"key\": \"old-json\"}\n");
    let repo = git2::Repository::open(&root).unwrap();
    commit_all(&repo);
    write(&root, ".env", "TOKEN=new-env\n");
    std::fs::remove_file(root.join("credentials.json")).unwrap();
    write(&root, "src/lib.rs", "pub fn zebra_symbol() { }\n");

    let index = cxpak::commands::serve::build_index(&root).unwrap();
    let result = cxpak::lsp::methods::handle_custom_method(
        "cxpak/diff",
        serde_json::json!({}),
        &index,
        &root,
    )
    .unwrap()
    .unwrap();

    let paths: Vec<&str> = result["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["src/lib.rs"], "{result}");
    assert_eq!(result["count"], 1);
}
