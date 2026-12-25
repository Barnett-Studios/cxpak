//! Identity of the grammar code in a build, shared by `build.rs` and its tests.
//! A parse cache written under a different identity is not reused.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};

/// One static library of vendored grammar code and the settings it is compiled with.
#[derive(Clone, Hash)]
pub struct Unit {
    pub library: &'static str,
    /// Cargo's environment variable for the feature that links the library.
    pub feature: &'static str,
    pub src_dir: &'static str,
    pub files: &'static [&'static str],
    pub cpp: bool,
    pub std: Option<&'static str>,
    pub defines: Vec<&'static str>,
    /// Each is passed only to a compiler that accepts it.
    pub flags: &'static [&'static str],
}

/// Every vendored compile, in link order: a parser precedes the scanner that
/// defines the symbols it references.
pub fn units(report_size: bool) -> Vec<Unit> {
    let markdown = Unit {
        library: "tree-sitter-markdown-parser",
        feature: "CARGO_FEATURE_LANG_MARKDOWN",
        src_dir: "vendor/tree-sitter-markdown-updated/src",
        files: &["parser.c"],
        cpp: false,
        std: None,
        defines: Vec::new(),
        flags: &[
            "-Wno-unused-parameter",
            "-Wno-unused-but-set-variable",
            "-Wno-trigraphs",
        ],
    };
    let mut scanner_defines = vec!["TREE_SITTER_MARKDOWN_AVOID_CRASH"];
    // Prints the serialized state size per external token.
    if report_size {
        scanner_defines.push("TREE_SITTER_MARKDOWN_REPORT_SIZE");
    }
    let markdown_scanner = Unit {
        library: "tree-sitter-markdown-scanner",
        files: &["scanner.cc"],
        cpp: true,
        defines: scanner_defines,
        flags: &["-Wno-unused-parameter", "-Wno-unused-but-set-variable"],
        ..markdown.clone()
    };
    let scss = Unit {
        library: "tree-sitter-scss",
        feature: "CARGO_FEATURE_LANG_SCSS",
        src_dir: "vendor/tree-sitter-scss/src",
        files: &["parser.c", "scanner.c"],
        cpp: false,
        std: Some("c11"),
        defines: Vec::new(),
        flags: &["-Wno-unused-parameter"],
    };
    vec![markdown, markdown_scanner, scss]
}

/// Every C and C++ source or header under `dir`, in path order.
pub fn source_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        for entry in std::fs::read_dir(current)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
            } else if path
                .extension()
                .is_some_and(|ext| ext == "c" || ext == "cc" || ext == "h")
            {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

/// Hashes the `tree-sitter*` packages of a `Cargo.lock`, the compile `units` and
/// the contents of the vendored grammar `sources`.
pub fn grammar_hash(lock: &str, units: &[Unit], sources: &[PathBuf]) -> io::Result<u64> {
    let mut packages: Vec<(&str, &str)> = Vec::new();
    let mut name = None;
    for line in lock.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("name = ") {
            name = Some(rest.trim_matches('"'));
        } else if let Some(rest) = line.strip_prefix("version = ") {
            if let Some(name) = name.take().filter(|n| n.starts_with("tree-sitter")) {
                packages.push((name, rest.trim_matches('"')));
            }
        }
    }
    packages.sort_unstable();

    let mut hasher = DefaultHasher::new();
    packages.hash(&mut hasher);
    units.hash(&mut hasher);
    for path in sources {
        std::fs::read(path)?.hash(&mut hasher);
    }
    Ok(hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = "[[package]]\nname = \"tree-sitter\"\nversion = \"0.25.0\"\n";

    fn hash(lock: &str, dir: &Path) -> u64 {
        let sources = source_files(dir).expect("list sources");
        grammar_hash(lock, &units(false), &sources).expect("hash sources")
    }

    fn write(dir: &Path, name: &str, text: &str) {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create dir");
        std::fs::write(path, text).expect("write source");
    }

    #[test]
    fn a_changed_vendored_source_changes_the_hash() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(dir.path(), "parser.c", "int a;");
        write(dir.path(), "nested/limit.h", "#define LIMIT 1");
        let before = hash(LOCK, dir.path());

        write(dir.path(), "nested/limit.h", "#define LIMIT 2");

        assert_ne!(before, hash(LOCK, dir.path()));
    }

    #[test]
    fn a_changed_grammar_package_changes_the_hash() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(dir.path(), "parser.c", "int a;");

        let upgraded = LOCK.replace("0.25.0", "0.26.0");

        assert_ne!(hash(LOCK, dir.path()), hash(&upgraded, dir.path()));
    }

    #[test]
    fn a_changed_compile_setting_changes_the_hash() {
        let base = units(false);
        let hash = |units: &[Unit]| grammar_hash(LOCK, units, &[]).expect("hash");
        let changed = |change: fn(&mut Unit)| {
            let mut units = base.clone();
            change(&mut units[0]);
            hash(&units)
        };

        assert_ne!(hash(&base), changed(|unit| unit.defines.push("LIMIT")));
        assert_ne!(
            hash(&base),
            changed(|unit| unit.flags = &["-funsigned-char"])
        );
        assert_ne!(hash(&base), changed(|unit| unit.std = Some("c99")));
        assert_ne!(hash(&base), hash(&units(true)));
    }

    #[test]
    fn the_hash_ignores_files_the_compiler_does_not_read() {
        let dir = tempfile::tempdir().expect("tempdir");
        write(dir.path(), "parser.c", "int a;");
        let before = hash(LOCK, dir.path());

        write(dir.path(), "node-types.json", "[]");

        assert_eq!(before, hash(LOCK, dir.path()));
    }

    #[test]
    fn every_vendored_grammar_has_sources_to_hash() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        for unit in units(false) {
            let sources = source_files(&root.join(unit.src_dir)).expect("list sources");
            for file in unit.files {
                assert!(sources.iter().any(|path| path.ends_with(file)));
            }
        }
    }
}
