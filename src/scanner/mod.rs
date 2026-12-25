pub mod defaults;

use std::collections::HashSet;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::overrides::OverrideBuilder;
use ignore::{Match, WalkBuilder};
use rayon::prelude::*;

use defaults::{BUILTIN_IGNORES, CREDENTIAL_IGNORES};

/// Build the credential-pattern matcher once, as a plain [`Gitignore`] rather than an
/// [`ignore::overrides::Override`] — `.matched()` is then askable about a FILE
/// directly, so no directory ever reaches this matcher and no directory is ever pruned by
/// it (cxpak#78 round 2).
///
/// Exported so every path that decides "is this file credential material" — the initial
/// scan (`Scanner::scan`) and the watcher's incremental classification
/// (`commands::watch::classify_changes`) — builds it the same way and cannot diverge on
/// what the denylist contains (cxpak#78 round 3: the watcher kept its own
/// `BUILTIN_IGNORES`-only copy and never consulted `CREDENTIAL_IGNORES` at all, so a live
/// `credentials.json`/`.env`/`id_rsa` created or modified while `cxpak watch` was running
/// got incrementally indexed — exactly what a fresh scan excludes).
pub fn build_credential_matcher(root: &Path) -> Result<Gitignore, ignore::Error> {
    let mut builder = GitignoreBuilder::new(root);
    builder.case_insensitive(true)?;
    for pattern in CREDENTIAL_IGNORES {
        builder.add_line(None, pattern)?;
    }
    builder.build()
}

/// Is `path` excluded as credential material, per `matcher` (built by
/// [`build_credential_matcher`])? Names match ignoring case. A pattern without `/` judges
/// the basename alone; a `**/folder/name` pattern also requires the parent folders, which may
/// lie above the matcher's root; `/name` requires the file to sit at that root. See
/// [`build_credential_matcher`] for why a directory must never reach this check.
///
/// `path`, its absolute spelling and the real path it resolves to are all judged, so a
/// symlink to a credential file is credential material too. The file need not exist. A
/// relative `path` resolves against the current directory.
///
/// A recognised source extension (`detect_language(path).is_some()`) exempts ONLY a
/// suffix-glob match (the `id_*_*` family — gitignore glob has no "stop before a dot"
/// token, so `id_rsa_*` also matches every `id_rsa_*.{rs,go,...}` real source file). An
/// EXACT filename match (`credentials.json`, `kubeconfig`, …) is never exempted this way:
/// the whole name is deliberate, not a coincidental prefix collision.
pub fn is_credential_match(matcher: &Gitignore, path: &Path) -> bool {
    if is_credential_name(matcher, path) {
        return true;
    }
    let Ok(full) = std::path::absolute(path) else {
        return false;
    };
    // The deepest ancestor that exists carries the symlinks of a path that may not.
    let real = full.ancestors().find_map(|ancestor| {
        let rest = full.strip_prefix(ancestor).ok()?;
        // Collected from components: joining an empty rest leaves a trailing separator.
        let real = ancestor.canonicalize().ok()?.join(rest);
        Some(real.components().collect::<PathBuf>())
    });
    is_credential_spelled(matcher, path, &full, real.as_deref())
}

/// Judges the absolute and the resolved spelling of `path`. Reads nothing from disk.
fn is_credential_spelled(
    matcher: &Gitignore,
    path: &Path,
    full: &Path,
    real: Option<&Path>,
) -> bool {
    [Some(full), real.filter(|real| *real != full)]
        .into_iter()
        .flatten()
        .any(|spelling| {
            // Without its root the matcher cannot strip its own prefix, so folder patterns
            // see every parent.
            let unrooted: PathBuf = spelling
                .components()
                .filter(|part| matches!(part, Component::Normal(_)))
                .collect();
            is_credential_name(matcher, &unrooted)
                || (spelling != path && is_credential_name(matcher, spelling))
        })
}

/// Paths, relative to `root`, that `diff` must not show: both names of a change whose old or new
/// name is credential material. May rewrite `diff` to detect renames: read its content first.
pub fn credential_paths_in_diff(
    root: &Path,
    diff: &mut git2::Diff<'_>,
) -> Result<HashSet<String>, Box<dyn std::error::Error>> {
    let matcher = build_credential_matcher(root)?;
    let is_secret = |delta: &git2::DiffDelta<'_>| {
        [delta.old_file().path(), delta.new_file().path()]
            .into_iter()
            .flatten()
            .any(|name| is_credential_match(&matcher, &root.join(name)))
    };
    let mut withheld = HashSet::new();
    if !diff.deltas().any(|delta| is_secret(&delta)) {
        return Ok(withheld);
    }
    // Every source is compared: the default limit leaves renames undetected in a large diff.
    diff.find_similar(Some(
        git2::DiffFindOptions::new()
            .renames(true)
            .break_rewrites(true)
            .renames_from_rewrites(true)
            .rename_limit(usize::MAX),
    ))?;
    for delta in diff.deltas().filter(is_secret) {
        let names = [delta.old_file().path(), delta.new_file().path()];
        let names = names.into_iter().flatten();
        withheld.extend(names.map(|name| name.to_string_lossy().into_owned()));
    }
    Ok(withheld)
}

/// Credential files that belong to the repository at `root`, as sorted paths relative to it: in
/// a git repository the tracked ones, including those of checked-out submodules and those an
/// ignore rule covers; otherwise the ones [`Scanner::scan`] skips. `.cxpakignore` applies to
/// both. No file is opened.
pub fn credential_files(root: &Path) -> Result<Vec<String>, ScanError> {
    let repo = if root.join(".git").exists() {
        git2::Repository::open(root)
    } else {
        git2::Repository::discover(root)
    };
    let mut tracked = Vec::new();
    let mut found = match repo.and_then(|repo| tracked_files(&repo, &mut tracked)) {
        Ok(()) => tracked_credential_files(root, &tracked)?,
        Err(_) => {
            let mut skipped = Vec::new();
            Scanner::new(root)?.walk(|_| true, &mut skipped)?;
            skipped
        }
    };
    found.sort();
    // A conflicted path has one git index entry per side.
    found.dedup();
    Ok(found)
}

/// Appends the working-tree path of every file in the git index of `repo` and of its
/// checked-out submodules, with whether git tracks it as a symlink.
fn tracked_files(
    repo: &git2::Repository,
    files: &mut Vec<(PathBuf, bool)>,
) -> Result<(), git2::Error> {
    let Some(workdir) = repo.workdir() else {
        return Ok(());
    };
    let workdir = workdir
        .canonicalize()
        .map_err(|e| git2::Error::from_str(&e.to_string()))?;
    for entry in repo.index()?.iter() {
        let path = workdir.join(String::from_utf8_lossy(&entry.path).as_ref());
        if entry.mode != u32::from(git2::FileMode::Commit) {
            files.push((path, entry.mode == u32::from(git2::FileMode::Link)));
        } else if let Ok(submodule) = git2::Repository::open(&path) {
            tracked_files(&submodule, files)?;
        }
    }
    Ok(())
}

/// The members of `tracked` under `root` that the scanner's credential rule skips.
fn tracked_credential_files(
    root: &Path,
    tracked: &[(PathBuf, bool)],
) -> Result<Vec<String>, ScanError> {
    let matcher = build_credential_matcher(root).map_err(|e| ScanError::Override(e.to_string()))?;
    let mut cxpak_ignore = GitignoreBuilder::new(root);
    let file = root.join(".cxpakignore");
    if file.is_file() {
        if let Some(e) = cxpak_ignore.add(&file) {
            return Err(ScanError::Override(e.to_string()));
        }
    }
    let cxpak_ignore = cxpak_ignore
        .build()
        .map_err(|e| ScanError::Override(e.to_string()))?;
    let real_root = root
        .canonicalize()
        .map_err(|e| ScanError::Walk(e.to_string()))?;
    let full_root = std::path::absolute(root).map_err(|e| ScanError::Walk(e.to_string()))?;
    Ok(tracked
        .par_iter()
        .filter_map(|(path, link)| Some((path.strip_prefix(&real_root).ok()?, *link)))
        .filter(|&(rel, link)| {
            let path = root.join(rel);
            // Only a symlink has to be resolved on disk: git tracks no file below one.
            let credential = if link {
                is_credential_match(&matcher, &path)
            } else {
                let (full, real) = (full_root.join(rel), real_root.join(rel));
                is_credential_name(&matcher, &path)
                    || is_credential_spelled(&matcher, &path, &full, Some(&real))
            };
            credential
                && !cxpak_ignore
                    .matched_path_or_any_parents(rel, false)
                    .is_ignore()
                && path.symlink_metadata().is_ok_and(|meta| !meta.is_dir())
        })
        .map(|(rel, _)| rel.to_string_lossy().replace('\\', "/"))
        .collect())
}

fn is_credential_name(matcher: &Gitignore, path: &Path) -> bool {
    if path.file_name().is_none() {
        return false;
    }
    match matcher.matched(path, false) {
        Match::Ignore(glob) => {
            let suffix_glob = glob.original().ends_with("_*");
            !(suffix_glob && detect_language(path).is_some())
        }
        _ => false,
    }
}

/// A single file discovered by the scanner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedFile {
    /// Path relative to the scanned root, using forward slashes.
    pub relative_path: String,
    /// Absolute path on disk.
    pub absolute_path: PathBuf,
    /// Detected programming language, if any.
    pub language: Option<String>,
    /// File size in bytes.
    pub size_bytes: u64,
}

/// Errors that can occur during scanning.
#[derive(Debug)]
pub enum ScanError {
    /// The given root path does not contain a `.git` directory, so it is not
    /// recognised as a repository root.
    NotARepository(PathBuf),
    /// An I/O or `ignore`-crate error occurred during directory walking.
    Walk(String),
    /// Failed to build the override rule set.
    Override(String),
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScanError::NotARepository(p) => {
                write!(
                    f,
                    "not a git repository (no .git directory found in {})",
                    p.display()
                )
            }
            ScanError::Walk(msg) => write!(f, "directory walk error: {msg}"),
            ScanError::Override(msg) => write!(f, "override builder error: {msg}"),
        }
    }
}

impl std::error::Error for ScanError {}

/// Scans a repository root, honouring `.gitignore`, an optional `.cxpakignore`,
/// and a set of built-in default patterns.
pub struct Scanner {
    root: PathBuf,
}

impl Scanner {
    /// Create a new `Scanner` rooted at `root`.
    ///
    /// Returns `ScanError::NotARepository` when `root/.git` does not exist.
    pub fn new(root: &Path) -> Result<Self, ScanError> {
        let git_dir = root.join(".git");
        if !git_dir.exists() {
            return Err(ScanError::NotARepository(root.to_path_buf()));
        }
        Ok(Self {
            root: root.to_path_buf(),
        })
    }

    /// Walk the repository and return all matching files, sorted by relative path.
    pub fn scan(&self) -> Result<Vec<ScannedFile>, ScanError> {
        self.walk(|_| true, &mut Vec::new())
    }

    /// The path to read in place of `path`: the file it resolves to, when [`Scanner::scan`]
    /// would list that file. `None` when the file is excluded, missing or outside the root.
    pub fn scannable_path(&self, path: &Path) -> Option<PathBuf> {
        let real = path.canonicalize().ok()?;
        let wanted = self
            .root
            .join(real.strip_prefix(self.root.canonicalize().ok()?).ok()?);
        let target = wanted.clone();
        let files = self
            .walk(move |entry| target.starts_with(entry), &mut Vec::new())
            .ok()?;
        files
            .iter()
            .any(|f| f.absolute_path == wanted)
            .then_some(wanted)
    }

    /// [`Scanner::scan`], descending only into the entries `enter` accepts. The relative paths of
    /// the files skipped as credential material are appended to `skipped`.
    fn walk(
        &self,
        enter: impl Fn(&Path) -> bool + Send + Sync + 'static,
        skipped: &mut Vec<String>,
    ) -> Result<Vec<ScannedFile>, ScanError> {
        // Build override rules that exclude built-in patterns.
        // The `ignore` crate treats overrides as *include* rules; prefixing with `!`
        // makes them negative (i.e. "exclude these").
        //
        // CREDENTIAL_IGNORES is deliberately NOT fed in here (cxpak#78 round 2): an
        // Override's gitignore-style matching prunes a DIRECTORY of the same name exactly
        // as it would a file, so a bare `credentials` or `kubeconfig` pattern silently
        // dropped every file under `src/credentials/`/`pkg/kubeconfig/`, real source
        // included — walked into and checked per-file below instead, via `credential_match`.
        let mut override_builder = OverrideBuilder::new(&self.root);
        for pattern in BUILTIN_IGNORES {
            // A `!` prefix means "this path should NOT be included".
            let negated = format!("!{pattern}");
            override_builder
                .add(&negated)
                .map_err(|e| ScanError::Override(e.to_string()))?;
        }
        let overrides = override_builder
            .build()
            .map_err(|e| ScanError::Override(e.to_string()))?;

        let credential_matcher =
            build_credential_matcher(&self.root).map_err(|e| ScanError::Override(e.to_string()))?;

        // Build the walker.
        let mut builder = WalkBuilder::new(&self.root);
        builder
            .git_ignore(true) // respect .gitignore
            .git_global(true) // honor ~/.gitignore_global (often excludes .env, *.pem, etc.)
            .git_exclude(true) // honor .git/info/exclude (per-repo exclusions)
            // `hidden(true)` SKIPS hidden entries — the comment here used to say
            // "visit hidden files", which is what was intended and the opposite of
            // what it did (#39). Every dotfile was silently absent from every
            // bundle: `.github/workflows`, `.editorconfig`, `.eslintrc`, the files
            // that say how a project builds and what conventions it holds.
            //
            // Walking them is only safe because the credential denylist landed
            // first: `.env` used to be excluded incidentally, by being hidden, and
            // this line is what removed that accident. See BUILTIN_IGNORES.
            .hidden(false)
            .overrides(overrides)
            .filter_entry(move |entry| enter(entry.path()));

        // Load .cxpakignore if present.
        let cxpak_ignore = self.root.join(".cxpakignore");
        if cxpak_ignore.is_file() {
            builder.add_ignore(&cxpak_ignore);
        }

        let mut files: Vec<ScannedFile> = Vec::new();

        for result in builder.build() {
            let entry = result.map_err(|e| ScanError::Walk(e.to_string()))?;

            // Skip directories themselves; we only want files.
            if entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                continue;
            }

            let absolute_path = entry.path().to_path_buf();

            // Compute relative path from root, normalised to forward slashes.
            let relative_path = absolute_path
                .strip_prefix(&self.root)
                .unwrap_or(&absolute_path)
                .to_string_lossy()
                .replace('\\', "/");

            // Judged as a file: `src/credentials/mod.rs` is `mod.rs`, whatever its folder
            // is called. The watcher shares this check.
            if is_credential_match(&credential_matcher, &absolute_path) {
                skipped.push(relative_path);
                continue;
            }

            let language = detect_language(&absolute_path);

            // A link is read through, so it has its target's size.
            let target = entry
                .path_is_symlink()
                .then(|| std::fs::metadata(&absolute_path).ok())
                .flatten();
            let size_bytes = target
                .or_else(|| entry.metadata().ok())
                .map_or(0, |m| m.len());

            files.push(ScannedFile {
                relative_path,
                absolute_path,
                language,
                size_bytes,
            });
        }

        files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));

        Ok(files)
    }

    /// Scan files restricted to a workspace prefix.
    ///
    /// When `workspace` is `None`, behaves identically to `scan()`.
    /// When `workspace` is `Some(prefix)`, only files whose `relative_path`
    /// starts with `prefix` are returned.
    ///
    /// The comparison is path-component-aware: prefix `"src"` matches
    /// `"src/main.rs"` and `"src"` itself, but NOT `"src_utils/x.rs"`.
    pub fn scan_workspace(&self, workspace: Option<&str>) -> Result<Vec<ScannedFile>, ScanError> {
        let all = self.scan()?;
        match workspace {
            None => Ok(all),
            Some(prefix) => Ok(all
                .into_iter()
                .filter(|f| path_starts_with_workspace(&f.relative_path, prefix))
                .collect()),
        }
    }
}

/// Returns `true` when `path` falls inside the workspace `ws` using
/// path-component-aware comparison.
///
/// Rules:
/// - Exact match: `"src"` matches `"src"`.
/// - Directory prefix: `"src"` matches `"src/main.rs"` (a trailing `/` is
///   inserted before the comparison so `"src"` never matches `"src_utils/…"`).
pub(crate) fn path_starts_with_workspace(path: &str, ws: &str) -> bool {
    if path == ws {
        return true;
    }
    let needle = if ws.ends_with('/') {
        ws.to_string()
    } else {
        format!("{ws}/")
    };
    path.starts_with(&needle)
}

/// Disambiguate `.m` files between Objective-C and MATLAB by sniffing the
/// first 256 bytes of the file for Objective-C markers.
///
/// Returns `"objc"` if the file starts with `#import`, `#include`, `@interface`,
/// `@implementation`, `@property`, or `@class`.  Returns `"matlab"` otherwise.
fn disambiguate_m_extension(path: &Path) -> &'static str {
    let mut buf = [0u8; 256];
    if let Ok(mut f) = std::fs::File::open(path) {
        use std::io::Read;
        if let Ok(n) = f.read(&mut buf) {
            let head = std::str::from_utf8(&buf[..n]).unwrap_or("").trim_start();
            if head.starts_with('#') || head.starts_with('@') {
                return "objc";
            }
        }
    }
    "matlab"
}

/// Detect a programming language from a file's name or extension.
pub fn detect_language(path: &Path) -> Option<String> {
    // First: check by filename (for extensionless files like Dockerfile, Makefile)
    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
        let lang = match name {
            "Dockerfile" | "Makefile" | "GNUmakefile" => match name {
                "Dockerfile" => Some("dockerfile"),
                _ => Some("makefile"),
            },
            _ if name.starts_with("Dockerfile.") => Some("dockerfile"),
            _ => None,
        };
        if let Some(l) = lang {
            return Some(l.to_string());
        }
    }

    // Case-sensitive check first (only .R needs this)
    let raw_ext = path.extension()?.to_string_lossy();
    if raw_ext.as_ref() == "R" {
        return Some("r".to_string());
    }

    // Then: check by extension (lowercased)
    let ext = raw_ext.to_lowercase();
    let lang = match ext.as_str() {
        // Existing languages
        "rs" => "rust",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "java" => "java",
        "py" => "python",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "hpp" | "cc" | "hh" | "cxx" => "cpp",
        "rb" => "ruby",
        "cs" => "csharp",
        "swift" => "swift",
        "kt" | "kts" => "kotlin",
        // New Tier 1
        "sh" | "bash" => "bash",
        "php" => "php",
        "dart" => "dart",
        "scala" | "sc" => "scala",
        "lua" => "lua",
        "luau" => "luau",
        "clj" | "cljs" | "cljc" | "edn" => "clojure",
        "ex" | "exs" => "elixir",
        "zig" => "zig",
        "hs" => "haskell",
        "groovy" | "gradle" => "groovy",
        "mm" => "objc", // C++/ObjC mixed — always objc
        "m" => return Some(disambiguate_m_extension(path).to_string()),
        "r" => "r",
        "jl" => "julia",
        "ml" => "ocaml",
        "mli" => "ocaml_interface",
        // New Tier 2
        "css" => "css",
        "scss" => "scss",
        "md" | "mdx" => "markdown",
        "json" => "json",
        "yml" | "yaml" => "yaml",
        "toml" => "toml",
        "hcl" | "tf" | "tfvars" => "hcl",
        "proto" => "proto",
        "svelte" => "svelte",
        "mk" => "makefile",
        "html" | "htm" => "html",
        "graphql" | "gql" => "graphql",
        "xml" | "xsd" | "xsl" | "svg" => "xml",
        "sql" => "sql",
        "prisma" => "prisma",
        _ => return None,
    };
    Some(lang.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn credential_files_of_a_subfolder_root_are_relative_to_it() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = git2::Repository::init(dir.path()).unwrap();
        std::fs::create_dir(dir.path().join("web")).unwrap();
        let mut index = repo.index().unwrap();
        for name in ["deploy_key", "web/id_rsa"] {
            std::fs::write(dir.path().join(name), "x").unwrap();
            index.add_path(std::path::Path::new(name)).unwrap();
        }
        index.write().unwrap();

        let found = super::credential_files(&dir.path().join("web")).unwrap();

        assert_eq!(found, ["id_rsa"]);
    }

    use super::*;
    use std::fs;

    fn setup_git_repo(dir: &Path) {
        fs::create_dir_all(dir.join(".git")).unwrap();
    }

    #[test]
    fn test_scanner_not_a_repository() {
        let tmp = tempfile::tempdir().unwrap();
        match Scanner::new(tmp.path()) {
            Err(err) => assert!(
                format!("{err}").contains("not a git repository"),
                "unexpected error: {err}"
            ),
            Ok(_) => panic!("expected NotARepository error"),
        }
    }

    #[test]
    fn test_scanner_basic_scan() {
        let tmp = tempfile::tempdir().unwrap();
        setup_git_repo(tmp.path());
        fs::write(tmp.path().join("main.rs"), "fn main() {}").unwrap();
        fs::write(tmp.path().join("readme.txt"), "hello").unwrap();

        let scanner = Scanner::new(tmp.path()).unwrap();
        let files = scanner.scan().unwrap();
        assert!(files.len() >= 2);

        let rs_file = files.iter().find(|f| f.relative_path == "main.rs");
        assert!(rs_file.is_some());
        assert_eq!(rs_file.unwrap().language.as_deref(), Some("rust"));

        let txt_file = files.iter().find(|f| f.relative_path == "readme.txt");
        assert!(txt_file.is_some());
        assert_eq!(txt_file.unwrap().language, None);
    }

    #[test]
    fn test_scanner_cxpakignore() {
        let tmp = tempfile::tempdir().unwrap();
        setup_git_repo(tmp.path());
        fs::write(tmp.path().join("keep.rs"), "fn keep() {}").unwrap();
        fs::write(tmp.path().join("skip.rs"), "fn skip() {}").unwrap();
        fs::write(tmp.path().join(".cxpakignore"), "skip.rs\n").unwrap();

        let scanner = Scanner::new(tmp.path()).unwrap();
        let files = scanner.scan().unwrap();
        let paths: Vec<&str> = files.iter().map(|f| f.relative_path.as_str()).collect();
        assert!(paths.contains(&"keep.rs"), "keep.rs should be present");
        assert!(
            !paths.contains(&"skip.rs"),
            "skip.rs should be excluded by .cxpakignore"
        );
    }

    // ── Scanner .gitignore regression (1cc621c fix 11) ──────────────────────
    //
    // Bug: WalkBuilder was built without `git_ignore(true)` and
    // `git_exclude(true)`, so files listed in `.gitignore` were still scanned.
    //
    // This test requires a real git repo (git2::Repository::init with a
    // committed file) because the `ignore` crate only respects `.gitignore`
    // when the directory is a valid git repository.
    //
    // The test would FAIL against the pre-fix code: `secret.log` would appear
    // in the scanned files even though `.gitignore` excludes `*.log`.

    fn make_real_git_repo(dir: &Path) {
        let repo = git2::Repository::init(dir).expect("git init");
        let sig = git2::Signature::now("Test", "test@test.com").expect("sig");
        let tree_oid = {
            let mut index = repo.index().expect("index");
            // Write a placeholder file and commit it so the repo is non-empty.
            let placeholder = dir.join("placeholder.rs");
            fs::write(&placeholder, "fn p() {}").expect("write placeholder");
            index
                .add_path(std::path::Path::new("placeholder.rs"))
                .expect("add");
            index.write().expect("write index");
            index.write_tree().expect("write tree")
        };
        let tree = repo.find_tree(tree_oid).expect("tree");
        repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
            .expect("commit");
    }

    #[test]
    fn test_scanner_respects_gitignore() {
        let tmp = tempfile::TempDir::new().unwrap();
        make_real_git_repo(tmp.path());

        // Create a `.gitignore` that excludes `*.log`.
        fs::write(tmp.path().join(".gitignore"), "*.log\n").unwrap();
        // Create a file that matches and one that doesn't.
        fs::write(tmp.path().join("keep.rs"), "fn keep() {}").unwrap();
        fs::write(tmp.path().join("secret.log"), "super secret").unwrap();

        let scanner = Scanner::new(tmp.path()).unwrap();
        let files = scanner.scan().unwrap();
        let paths: Vec<&str> = files.iter().map(|f| f.relative_path.as_str()).collect();

        assert!(paths.contains(&"keep.rs"), "keep.rs must be scanned");
        assert!(
            !paths.contains(&"secret.log"),
            "secret.log must be excluded by .gitignore; \
             if present, the 1cc621c gitignore fix has been reverted. \
             Scanned: {paths:?}"
        );
    }

    #[test]
    fn test_detect_language_existing_extensions() {
        let cases = vec![
            ("foo.rs", Some("rust")),
            ("foo.ts", Some("typescript")),
            ("foo.tsx", Some("typescript")),
            ("foo.js", Some("javascript")),
            ("foo.jsx", Some("javascript")),
            ("foo.mjs", Some("javascript")),
            ("foo.cjs", Some("javascript")),
            ("foo.java", Some("java")),
            ("foo.py", Some("python")),
            ("foo.go", Some("go")),
            ("foo.c", Some("c")),
            ("foo.h", Some("c")),
            ("foo.cpp", Some("cpp")),
            ("foo.hpp", Some("cpp")),
            ("foo.cc", Some("cpp")),
            ("foo.hh", Some("cpp")),
            ("foo.cxx", Some("cpp")),
            ("foo.rb", Some("ruby")),
            ("foo.cs", Some("csharp")),
            ("foo.swift", Some("swift")),
            ("foo.kt", Some("kotlin")),
            ("foo.kts", Some("kotlin")),
            ("foo.txt", None),
        ];
        for (filename, expected) in cases {
            let result = detect_language(Path::new(filename));
            assert_eq!(
                result.as_deref(),
                expected,
                "detect_language({filename}) = {:?}, expected {:?}",
                result,
                expected
            );
        }
    }

    #[test]
    fn test_detect_dockerfile() {
        assert_eq!(
            detect_language(Path::new("Dockerfile")),
            Some("dockerfile".to_string())
        );
        assert_eq!(
            detect_language(Path::new("Dockerfile.prod")),
            Some("dockerfile".to_string())
        );
        assert_eq!(
            detect_language(Path::new("src/Dockerfile")),
            Some("dockerfile".to_string())
        );
    }

    #[test]
    fn test_detect_makefile() {
        assert_eq!(
            detect_language(Path::new("Makefile")),
            Some("makefile".to_string())
        );
        assert_eq!(
            detect_language(Path::new("GNUmakefile")),
            Some("makefile".to_string())
        );
        assert_eq!(
            detect_language(Path::new("build/Makefile")),
            Some("makefile".to_string())
        );
        assert_eq!(
            detect_language(Path::new("rules.mk")),
            Some("makefile".to_string())
        );
    }

    #[test]
    fn test_detect_new_tier1_extensions() {
        let cases = vec![
            ("script.sh", "bash"),
            ("script.bash", "bash"),
            ("index.php", "php"),
            ("main.dart", "dart"),
            ("App.scala", "scala"),
            ("build.sc", "scala"),
            ("init.lua", "lua"),
            ("Logger.luau", "luau"),
            ("core.clj", "clojure"),
            ("app.cljs", "clojure"),
            ("shared.cljc", "clojure"),
            ("deps.edn", "clojure"),
            ("mix.ex", "elixir"),
            ("test.exs", "elixir"),
            ("main.zig", "zig"),
            ("Main.hs", "haskell"),
            ("build.groovy", "groovy"),
            ("build.gradle", "groovy"),
            // .m disambiguation is tested separately (requires file content sniffing)
            ("ViewController.mm", "objc"),
            ("analysis.r", "r"),
            ("analysis.R", "r"),
            ("solver.jl", "julia"),
            ("parser.ml", "ocaml"),
            ("parser.mli", "ocaml_interface"),
        ];
        for (filename, expected) in cases {
            let result = detect_language(Path::new(filename));
            assert_eq!(
                result.as_deref(),
                Some(expected),
                "detect_language({filename}) = {:?}, expected Some({expected:?})",
                result,
            );
        }
    }

    #[test]
    fn test_detect_new_tier2_extensions() {
        let cases = vec![
            ("style.css", "css"),
            ("style.scss", "scss"),
            ("README.md", "markdown"),
            ("page.mdx", "markdown"),
            ("config.json", "json"),
            ("config.yml", "yaml"),
            ("config.yaml", "yaml"),
            ("Cargo.toml", "toml"),
            ("main.tf", "hcl"),
            ("vars.tfvars", "hcl"),
            ("config.hcl", "hcl"),
            ("service.proto", "proto"),
            ("App.svelte", "svelte"),
            ("index.html", "html"),
            ("index.htm", "html"),
            ("schema.graphql", "graphql"),
            ("schema.gql", "graphql"),
            ("config.xml", "xml"),
            ("schema.xsd", "xml"),
            ("transform.xsl", "xml"),
            ("icon.svg", "xml"),
        ];
        for (filename, expected) in cases {
            let result = detect_language(Path::new(filename));
            assert_eq!(
                result.as_deref(),
                Some(expected),
                "detect_language({filename}) = {:?}, expected Some({expected:?})",
                result,
            );
        }
    }

    #[test]
    fn test_detect_sql_and_prisma_extensions() {
        assert_eq!(
            detect_language(Path::new("schema.sql")),
            Some("sql".to_string())
        );
        assert_eq!(
            detect_language(Path::new("schema.prisma")),
            Some("prisma".to_string())
        );
    }

    #[test]
    fn test_detect_m_extension_nonexistent_defaults_to_matlab() {
        // A nonexistent .m file cannot be sniffed → falls back to "matlab".
        assert_eq!(
            detect_language(Path::new("nonexistent_file_xyz.m")),
            Some("matlab".to_string())
        );
    }

    #[test]
    fn test_detect_m_extension_objc_sniffed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ViewController.m");
        fs::write(&path, "@interface Foo : NSObject\n@end\n").unwrap();
        assert_eq!(
            detect_language(&path),
            Some("objc".to_string()),
            "file starting with @interface should be detected as objc"
        );
    }

    #[test]
    fn test_detect_m_extension_matlab_sniffed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("solver.m");
        fs::write(&path, "function y = f(x)\n  y = x^2;\nend\n").unwrap();
        assert_eq!(
            detect_language(&path),
            Some("matlab".to_string()),
            "file starting with 'function' should be detected as matlab"
        );
    }

    #[test]
    fn test_detect_unknown_returns_none() {
        assert_eq!(detect_language(Path::new("foo.txt")), None);
        assert_eq!(detect_language(Path::new("foo.unknown")), None);
        assert_eq!(detect_language(Path::new("foo")), None);
    }

    // ---- path_starts_with_workspace ----

    #[test]
    fn test_workspace_prefix_matches_subpath() {
        assert!(
            path_starts_with_workspace("src/main.rs", "src"),
            "\"src\" should match \"src/main.rs\""
        );
    }

    #[test]
    fn test_workspace_prefix_does_not_match_lookalike_dir() {
        assert!(
            !path_starts_with_workspace("src_utils/x.rs", "src"),
            "\"src\" must NOT match \"src_utils/x.rs\""
        );
    }

    #[test]
    fn test_workspace_prefix_exact_match() {
        assert!(
            path_starts_with_workspace("src", "src"),
            "exact match \"src\" == \"src\" should return true"
        );
    }

    #[test]
    fn test_workspace_prefix_trailing_slash_still_works() {
        assert!(
            path_starts_with_workspace("src/lib.rs", "src/"),
            "prefix with trailing slash should still match \"src/lib.rs\""
        );
    }

    #[test]
    fn test_scan_error_display() {
        let not_repo = ScanError::NotARepository(PathBuf::from("/tmp/fake"));
        assert!(format!("{not_repo}").contains("not a git repository"));

        let walk_err = ScanError::Walk("bad entry".to_string());
        assert!(format!("{walk_err}").contains("directory walk error"));

        let override_err = ScanError::Override("bad pattern".to_string());
        assert!(format!("{override_err}").contains("override builder error"));
    }

    // ── #39 half 1: a dotfile is context, a tool cache is not ──────────────
    //
    // `hidden(true)` in the `ignore` crate SKIPS hidden entries; the comment
    // beside it said "visit hidden files". Code and comment disagreed, and the
    // code won, so every dotfile was silently absent from every bundle.
    //
    // The security half of #39 landed first, deliberately (see the issue): with
    // no denylist, walking dotfiles would have exposed `.env` on every repo.
    // `unhiding_dotfiles_does_not_unhide_credentials` is the test that pins that
    // ordering, and it must pass on BOTH sides of this change.

    fn scan_paths(dir: &Path) -> Vec<String> {
        let scanner = Scanner::new(dir).unwrap();
        scanner
            .scan()
            .unwrap()
            .iter()
            .map(|f| f.relative_path.clone())
            .collect()
    }

    #[test]
    fn a_dotfile_the_project_configures_itself_with_is_scanned() {
        let tmp = tempfile::tempdir().unwrap();
        setup_git_repo(tmp.path());
        fs::write(tmp.path().join("main.rs"), "fn main() {}").unwrap();
        fs::create_dir_all(tmp.path().join(".github/workflows")).unwrap();
        fs::write(
            tmp.path().join(".github/workflows/ci.yml"),
            "on: push\njobs:\n  test:\n    runs-on: ubuntu-latest\n",
        )
        .unwrap();
        fs::write(tmp.path().join(".editorconfig"), "root = true\n").unwrap();

        let paths = scan_paths(tmp.path());
        assert!(
            paths.iter().any(|p| p == ".github/workflows/ci.yml"),
            "how a project builds and tests itself is context, and it lives in a dotfile — got {paths:?}"
        );
        assert!(
            paths.iter().any(|p| p == ".editorconfig"),
            "convention files are the thing cxpak claims to surface — got {paths:?}"
        );
    }

    #[test]
    fn unhiding_dotfiles_does_not_unhide_credentials() {
        // The interaction the issue warns about: `.env` was excluded only
        // incidentally, by being hidden. Once hidden entries are walked, the
        // denylist is the only thing standing between a committed secret and a
        // context bundle. This test fails the moment that stops being true.
        let tmp = tempfile::tempdir().unwrap();
        setup_git_repo(tmp.path());
        fs::write(tmp.path().join("main.rs"), "fn main() {}").unwrap();
        fs::write(tmp.path().join(".env"), "API_TOKEN=not-a-real-value\n").unwrap();
        fs::write(tmp.path().join(".env.local"), "API_TOKEN=also-not-real\n").unwrap();
        fs::write(tmp.path().join("id_rsa"), "NOT-A-REAL-KEY\n").unwrap();
        fs::write(tmp.path().join("server.key"), "NOT-A-REAL-KEY\n").unwrap();

        let paths = scan_paths(tmp.path());
        for secret in [".env", ".env.local", "id_rsa", "server.key"] {
            assert!(
                !paths.iter().any(|p| p == secret),
                "{secret} reached the scan; the denylist is the only control here — got {paths:?}"
            );
        }
        assert!(
            paths.iter().any(|p| p == "main.rs"),
            "the control must not pass by scanning nothing — got {paths:?}"
        );
    }

    #[test]
    fn unhiding_dotfiles_does_not_walk_tool_caches() {
        // These directories are reachable only once hidden entries are walked,
        // and they are pure noise competing for the token budget. Excluding them
        // is part of this change, not a separate concern.
        let tmp = tempfile::tempdir().unwrap();
        setup_git_repo(tmp.path());
        fs::write(tmp.path().join("main.rs"), "fn main() {}").unwrap();
        for cache in [
            ".mypy_cache",
            ".pytest_cache",
            ".ruff_cache",
            ".tox",
            ".terraform",
            ".turbo",
        ] {
            fs::create_dir_all(tmp.path().join(cache)).unwrap();
            fs::write(tmp.path().join(cache).join("junk.py"), "x = 1\n").unwrap();
        }

        let paths = scan_paths(tmp.path());
        let leaked: Vec<&String> = paths.iter().filter(|p| p.starts_with('.')).collect();
        assert!(
            leaked.is_empty(),
            "tool caches became reachable when dotfiles were unhidden — got {leaked:?}"
        );
        assert!(
            paths.iter().any(|p| p == "main.rs"),
            "the control must not pass by scanning nothing — got {paths:?}"
        );
    }

    #[test]
    fn the_git_directory_stays_out_when_dotfiles_are_walked() {
        let tmp = tempfile::tempdir().unwrap();
        setup_git_repo(tmp.path());
        fs::write(tmp.path().join("main.rs"), "fn main() {}").unwrap();
        fs::write(tmp.path().join(".git/config"), "[core]\n").unwrap();
        fs::create_dir_all(tmp.path().join(".git/objects")).unwrap();
        fs::write(tmp.path().join(".git/objects/blob"), "binary-ish\n").unwrap();

        let paths = scan_paths(tmp.path());
        assert!(
            !paths.iter().any(|p| p.starts_with(".git/")),
            "the override that keeps .git out must survive unhiding — got {paths:?}"
        );
    }
}
