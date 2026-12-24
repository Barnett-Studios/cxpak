use std::path::Path;

use cxpak::scanner::defaults::BUILTIN_IGNORES;
use cxpak::scanner::{ScanError, Scanner};

/// Absolute path to the simple_repo fixture.
fn fixture_root() -> std::path::PathBuf {
    // CARGO_MANIFEST_DIR points at the crate root (where Cargo.toml lives).
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
    Path::new(&manifest)
        .join("tests")
        .join("fixtures")
        .join("simple_repo")
}

/// Ensure the `.git` directory exists in the fixture so Scanner::new() accepts it.
/// Using `std::fs::create_dir_all` is safe to call even when the directory already
/// exists.
fn ensure_git_dir(root: &Path) {
    std::fs::create_dir_all(root.join(".git")).expect("failed to create fixture .git directory");
}

// ---------------------------------------------------------------------------
// Scanner::new validation
// ---------------------------------------------------------------------------

#[test]
fn scanner_rejects_non_repo() {
    // Use a temporary directory that has no .git subdirectory.
    let tmp = tempfile::tempdir().expect("tempdir");
    let result = Scanner::new(tmp.path());
    assert!(
        matches!(result, Err(ScanError::NotARepository(_))),
        "expected NotARepository error"
    );
}

#[test]
fn scanner_accepts_fixture_with_git_dir() {
    let root = fixture_root();
    ensure_git_dir(&root);
    Scanner::new(&root).expect("Scanner::new should succeed when .git exists");
}

// ---------------------------------------------------------------------------
// File discovery
// ---------------------------------------------------------------------------

#[test]
fn scanner_finds_source_files() {
    let root = fixture_root();
    ensure_git_dir(&root);

    let scanner = Scanner::new(&root).expect("Scanner::new");
    let files = scanner.scan().expect("scan");

    let relative_paths: Vec<&str> = files.iter().map(|f| f.relative_path.as_str()).collect();

    // These five files must be present.
    assert!(
        relative_paths.contains(&"src/main.rs"),
        "expected src/main.rs, got: {relative_paths:?}"
    );
    assert!(
        relative_paths.contains(&"src/lib.rs"),
        "expected src/lib.rs, got: {relative_paths:?}"
    );
    assert!(
        relative_paths.contains(&"tests/test.rs"),
        "expected tests/test.rs, got: {relative_paths:?}"
    );
    assert!(
        relative_paths.contains(&"README.md"),
        "expected README.md, got: {relative_paths:?}"
    );
    assert!(
        relative_paths.contains(&"Cargo.toml"),
        "expected Cargo.toml, got: {relative_paths:?}"
    );
}

#[test]
fn scanner_results_are_sorted_by_relative_path() {
    let root = fixture_root();
    ensure_git_dir(&root);

    let scanner = Scanner::new(&root).expect("Scanner::new");
    let files = scanner.scan().expect("scan");

    let paths: Vec<&str> = files.iter().map(|f| f.relative_path.as_str()).collect();
    let mut sorted = paths.clone();
    sorted.sort();
    assert_eq!(paths, sorted, "files should be sorted by relative_path");
}

// ---------------------------------------------------------------------------
// Gitignore / built-in ignore enforcement
// ---------------------------------------------------------------------------

#[test]
fn scanner_respects_gitignore_target_dir() {
    let root = fixture_root();
    ensure_git_dir(&root);

    let scanner = Scanner::new(&root).expect("Scanner::new");
    let files = scanner.scan().expect("scan");

    let relative_paths: Vec<&str> = files.iter().map(|f| f.relative_path.as_str()).collect();

    // `target/` is in .gitignore, so target/debug/binary must not appear.
    let has_target = relative_paths
        .iter()
        .any(|p| p.starts_with("target/") || *p == "target");
    assert!(
        !has_target,
        "target/ should be excluded by .gitignore, got: {relative_paths:?}"
    );
}

#[test]
fn scanner_respects_gitignore_log_files() {
    let root = fixture_root();
    ensure_git_dir(&root);

    let scanner = Scanner::new(&root).expect("Scanner::new");
    let files = scanner.scan().expect("scan");

    let relative_paths: Vec<&str> = files.iter().map(|f| f.relative_path.as_str()).collect();

    // `*.log` is in .gitignore, so app.log must not appear.
    let has_log = relative_paths.iter().any(|p| p.ends_with(".log"));
    assert!(
        !has_log,
        "*.log files should be excluded by .gitignore, got: {relative_paths:?}"
    );
}

// ---------------------------------------------------------------------------
// Built-in defaults
// ---------------------------------------------------------------------------

#[test]
fn builtin_ignores_contains_node_modules() {
    assert!(
        BUILTIN_IGNORES.contains(&"node_modules"),
        "BUILTIN_IGNORES should contain 'node_modules'"
    );
}

#[test]
fn builtin_ignores_contains_pycache() {
    assert!(
        BUILTIN_IGNORES.contains(&"__pycache__"),
        "BUILTIN_IGNORES should contain '__pycache__'"
    );
}

#[test]
fn builtin_ignores_contains_ds_store() {
    assert!(
        BUILTIN_IGNORES.contains(&".DS_Store"),
        "BUILTIN_IGNORES should contain '.DS_Store'"
    );
}

// ---------------------------------------------------------------------------
// Language detection
// ---------------------------------------------------------------------------

#[test]
fn language_detection_rust() {
    let root = fixture_root();
    ensure_git_dir(&root);

    let scanner = Scanner::new(&root).expect("Scanner::new");
    let files = scanner.scan().expect("scan");

    let main_rs = files
        .iter()
        .find(|f| f.relative_path == "src/main.rs")
        .expect("src/main.rs should be in scan results");

    assert_eq!(
        main_rs.language.as_deref(),
        Some("rust"),
        "src/main.rs should be detected as 'rust'"
    );
}

#[test]
fn language_detection_markdown() {
    let root = fixture_root();
    ensure_git_dir(&root);

    let scanner = Scanner::new(&root).expect("Scanner::new");
    let files = scanner.scan().expect("scan");

    let readme = files
        .iter()
        .find(|f| f.relative_path == "README.md")
        .expect("README.md should be in scan results");

    assert_eq!(
        readme.language.as_deref(),
        Some("markdown"),
        "README.md should be detected as 'markdown'"
    );
}

// ---------------------------------------------------------------------------
// Credential material never reaches the index (cxpak#39)
// ---------------------------------------------------------------------------

/// Build a throwaway repo containing the named files, each with trivial content.
fn repo_with(files: &[&str]) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join(".git")).expect("create .git");
    for f in files {
        let p = tmp.path().join(f);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).expect("create parent");
        }
        std::fs::write(&p, "placeholder\n").expect("write fixture file");
    }
    tmp
}

fn scanned_paths(root: &Path) -> Vec<String> {
    Scanner::new(root)
        .expect("scanner")
        .scan()
        .expect("scan")
        .into_iter()
        .map(|f| f.relative_path)
        .collect()
}

#[test]
fn credential_files_are_never_scanned() {
    // Measured on the published 3.1.4 image before this list existed: a repo holding
    // `id_rsa`, `server.key` and `credentials.json` indexed all three, and
    // `credentials.json` was packed verbatim into the `overview` bundle. The only
    // protection was whether the user's gitignore happened to cover them.
    let secrets = [
        "id_rsa",
        "id_dsa",
        "id_ecdsa",
        "id_ed25519",
        "server.key",
        "server.pem",
        "bundle.p12",
        "cert.pfx",
        "app.jks",
        "release.keystore",
        "credentials.json",
        "credentials.yml",
        "credentials.yaml",
        "secrets.json",
        "secrets.yml",
        "secrets.yaml",
        ".env",
        ".env.production",
        ".netrc",
        ".npmrc",
        ".pypirc",
        // Nested, because a denylist that only matches at the root is a denylist
        // anyone defeats by putting the key in `config/`.
        "config/deploy.key",
        "deploy/credentials.json",
        // cxpak#78: the completeness gaps against this list's own stated rule, measured
        // independently against post-#67 main (and `deploy_key` the reviewer flagged on
        // the same ticket). `*.asc`/`*.der` deliberately excluded — the issue itself
        // flags both as more often public (detached signatures, public certs) than
        // secret, so the coverage win is not worth the false-exclusion cost.
        "credentials",
        "id_rsa_work",
        "id_ed25519_github",
        "deploy_key",
        "AuthKey_ABC123.p8",
        "deploy.ppk",
        "secring.gpg",
        "kubeconfig",
        "service-account.json",
        "terraform.tfstate",
        "terraform.tfstate.backup",
        ".git-credentials",
        ".pgpass",
        ".my.cnf",
        ".htpasswd",
        ".dockercfg",
        ".s3cfg",
        ".boto",
    ];
    let tmp = repo_with(&secrets);
    let scanned = scanned_paths(tmp.path());
    let leaked: Vec<&String> = scanned.iter().collect();
    assert!(
        leaked.is_empty(),
        "credential material reached the index: {leaked:?}"
    );
}

/// `tests/fixtures/secret_file_names.txt` as (must be excluded, known gaps).
fn secret_name_corpus() -> (Vec<&'static str>, Vec<&'static str>) {
    let (excluded, gaps) = include_str!("fixtures/secret_file_names.txt")
        .split_once("\n[known-gaps]\n")
        .expect("corpus has a [known-gaps] section");
    let names = |section: &'static str| {
        section
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect::<Vec<_>>()
    };
    (names(excluded), names(gaps))
}

/// The root and subfolder spellings of `name` that the scanner keeps. Each name gets its own
/// repository, so case variants do not collide on a case-insensitive file system.
fn scanned_spellings(name: &str) -> Vec<String> {
    let nested = format!("sub/dir/{name}");
    let tmp = repo_with(&[name, &nested]);
    scanned_paths(tmp.path())
}

#[test]
fn every_corpus_secret_name_is_excluded() {
    let (excluded, _) = secret_name_corpus();
    assert!(!excluded.is_empty(), "corpus is empty");
    let leaked: Vec<String> = excluded.iter().flat_map(|n| scanned_spellings(n)).collect();
    assert!(
        leaked.is_empty(),
        "secret file names reached the index: {leaked:#?}"
    );
}

#[test]
fn auth_json_is_excluded_at_the_repository_root_only() {
    let ordinary = [
        "i18n/de/auth.json",
        "locales/en/auth.json",
        "messages/fr/auth.json",
        "src/auth.json",
    ];
    let tmp = repo_with(&[&["auth.json"][..], &ordinary].concat());
    assert_eq!(scanned_paths(tmp.path()), ordinary);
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

#[test]
fn folder_patterns_hold_when_the_scan_root_is_inside_the_folder() {
    for (folder, file) in IN_TOOL_FOLDER {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("real path").join(folder);
        std::fs::create_dir_all(root.join(".git")).expect("create .git");
        std::fs::create_dir_all(root.join(file).parent().unwrap()).expect("create parent");
        std::fs::write(root.join(file), "placeholder\n").expect("write fixture file");
        std::fs::write(root.join("notes.txt"), "placeholder\n").expect("write fixture file");
        assert_eq!(scanned_paths(&root), ["notes.txt"], "{folder}/{file}");
    }
}

#[test]
fn a_repository_below_a_tool_folder_name_keeps_its_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp
        .path()
        .canonicalize()
        .expect("real path")
        .join("containers/project");
    std::fs::create_dir_all(root.join(".git")).expect("create .git");
    std::fs::create_dir_all(root.join("src")).expect("create src");
    std::fs::write(root.join("src/auth.json"), "{}\n").expect("write fixture file");
    assert_eq!(scanned_paths(&root), ["src/auth.json"]);
}

#[test]
fn every_known_gap_is_still_a_gap() {
    let (_, gaps) = secret_name_corpus();
    let closed: Vec<&str> = gaps
        .into_iter()
        .filter(|n| scanned_spellings(n).len() != 2)
        .collect();
    assert!(
        closed.is_empty(),
        "now excluded, move above [known-gaps]: {closed:#?}"
    );
}

#[test]
fn ordinary_source_that_merely_mentions_secrets_is_still_scanned() {
    // The bound, and the reason this list is exact names rather than the `*secret*` /
    // `*credentials*` globs the ticket proposed. Those globs drop real source out of the
    // index with no diagnostic — the same silent-exclusion defect, pointed the other way.
    //
    // Without it, `credential_files_are_never_scanned` is satisfied by a scanner that
    // returns nothing at all.
    let sources = [
        "src/secrets_manager.rs",
        "src/credentials_test.go",
        "src/SecretScanner.java",
        "src/keyring.py",
        "src/env_loader.ts",
        "docs/secrets.md",
        "src/credentials.rs",
        "src/Credentials.java",
        "docs/deploy_key.md",
        "src/id_rsa_parser.go",
        "src/ID_RSA_HELPER.RS",
        "src/Keychain.swift",
        "src/env.ts",
        "src/config.env.ts",
        "src/ssh_host_key.rs",
        "src/key_properties.py",
        "src/service_account.py",
        "src/msal_token_cache.py",
        "docs/client_secret.md",
        "docs/tfstate.md",
        "infra/variables.tf",
        "infra/terraform.tfvars.example",
        "src/private.rs",
        "src/kdbx.rs",
        "src/vault_pass.rs",
        "docs/ovpn.md",
        "config/wg.conf",
        "config/config.json",
        "config/settings.xml",
        "src/kube/config",
        "locales/hosts.yml",
        "src/vault_token.rs",
        "src/oauth_creds.ts",
        "docs/auth.md",
        "config/auth.yaml",
        "config/apps.json",
        "config/hosts.json",
        "config/adc.json",
        "data/credentials.db",
        "data/connections.toml",
        "data/cache/0a1b.json",
        "k8s/scheduler.conf",
        "k8s/kubelet.conf",
        "src/local.settings.ts",
        "src/pkcs12.rs",
        "infra/variables.tf.json",
        "deploy/kubernetes/admin.conf",
        "deploy/kubernetes/scheduler.conf",
        "config/credentials-config.json",
        "config/SiteManager.xml",
        "data/recentservers.xml",
        "composer/auth.json",
    ];
    let tmp = repo_with(&sources);
    let scanned = scanned_paths(tmp.path());
    let mut missing: Vec<&str> = sources
        .iter()
        .copied()
        .filter(|s| !scanned.iter().any(|p| p == s))
        .collect();
    missing.sort_unstable();
    assert!(
        missing.is_empty(),
        "real source was excluded by the credential denylist: {missing:?}"
    );
}

// cxpak#78 round 2: a bare credential name also matches a DIRECTORY of the same name under
// `ignore::overrides::Override`'s gitignore-style semantics, pruning the whole subtree — the
// same silent-exclusion defect the exact-name design was chosen to avoid, reached through a
// different door. `id_rsa_*`'s trailing wildcard has the sibling problem one level down: gitignore
// glob has no "stop before a dot" token, so it also matches a real source file sharing the prefix.
#[test]
fn a_directory_named_credentials_does_not_prune_its_contents() {
    let tmp = repo_with(&["src/credentials/mod.rs"]);
    let scanned = scanned_paths(tmp.path());
    assert!(
        scanned.iter().any(|p| p == "src/credentials/mod.rs"),
        "a directory named 'credentials' must not prune real source beneath it: {scanned:?}"
    );
}

#[test]
fn a_directory_named_kubeconfig_does_not_prune_its_contents() {
    let tmp = repo_with(&["pkg/kubeconfig/loader.go"]);
    let scanned = scanned_paths(tmp.path());
    assert!(
        scanned.iter().any(|p| p == "pkg/kubeconfig/loader.go"),
        "a directory named 'kubeconfig' must not prune real source beneath it: {scanned:?}"
    );
}

#[test]
fn id_rsa_suffix_glob_does_not_exclude_a_same_prefixed_source_file() {
    let tmp = repo_with(&["src/id_rsa_helper.rs"]);
    let scanned = scanned_paths(tmp.path());
    assert!(
        scanned.iter().any(|p| p == "src/id_rsa_helper.rs"),
        "id_rsa_* must not swallow a real source file sharing its prefix: {scanned:?}"
    );
}

// The control for the glob-collision fix: the extensionless key file id_rsa_* exists to
// catch must still be excluded — the fix is a language exemption, not a removed pattern.
#[test]
fn id_rsa_suffix_glob_still_excludes_the_extensionless_key_file() {
    let tmp = repo_with(&["id_rsa_work", "src/id_rsa_helper.rs"]);
    let scanned = scanned_paths(tmp.path());
    assert!(
        !scanned.iter().any(|p| p == "id_rsa_work"),
        "the extensionless suffixed key must still be excluded: {scanned:?}"
    );
    assert!(
        scanned.iter().any(|p| p == "src/id_rsa_helper.rs"),
        "and the real source file must still be kept: {scanned:?}"
    );
}

// Watcher parity (cxpak#78 round 3): classify_changes (src/commands/watch.rs) must apply
// the identical credential-exclusion rule the initial scan does. That test lives next to
// classify_changes itself (`classify_changes_ignores_credential_files` /
// `classify_changes_does_not_ignore_real_source_colliding_with_a_credential_pattern` in
// src/commands/watch.rs's own test module) — classify_changes is `pub(crate)`, not
// reachable from this external integration test, and a same-crate unit test is also where
// the earlier version of this test's bug lived: it scanned the same tree twice and called
// that "parity", which is true of any two calls to the same function and would stay green
// even if the watcher's ignore rule were deleted outright.
