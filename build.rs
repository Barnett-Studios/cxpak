#[path = "src/parser/grammar_hash.rs"]
mod grammar_hash;

use std::io;
use std::path::{Path, PathBuf};

const MARKDOWN_SRC: &str = "vendor/tree-sitter-markdown-updated/src";
const SCSS_SRC: &str = "vendor/tree-sitter-scss/src";

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=Cargo.lock");
    println!("cargo:rerun-if-changed=src/parser/grammar_hash.rs");

    let mut sources: Vec<PathBuf> = Vec::new();
    for dir in [MARKDOWN_SRC, SCSS_SRC] {
        sources.extend(grammar_hash::source_files(Path::new(dir))?);
    }
    for path in &sources {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let lock = std::fs::read_to_string("Cargo.lock").unwrap_or_default();
    let hash = grammar_hash::grammar_hash(&lock, &sources)?;
    println!("cargo:rustc-env=CXPAK_GRAMMAR_HASH={hash}");

    if std::env::var_os("CARGO_FEATURE_LANG_MARKDOWN").is_some() {
        build_markdown(Path::new(MARKDOWN_SRC));
    }
    if std::env::var_os("CARGO_FEATURE_LANG_SCSS").is_some() {
        build_scss(Path::new(SCSS_SRC));
    }
    Ok(())
}

/// The parser is compiled first: it references symbols the scanner defines.
fn build_markdown(src_dir: &Path) {
    cc::Build::new()
        .include(src_dir)
        .flag_if_supported("-Wno-unused-parameter")
        .flag_if_supported("-Wno-unused-but-set-variable")
        .flag_if_supported("-Wno-trigraphs")
        .file(src_dir.join("parser.c"))
        .compile("tree-sitter-markdown-parser");

    let mut scanner = cc::Build::new();
    scanner
        .cpp(true)
        .include(src_dir)
        .define("TREE_SITTER_MARKDOWN_AVOID_CRASH", None)
        .flag_if_supported("-Wno-unused-parameter")
        .flag_if_supported("-Wno-unused-but-set-variable");
    // Prints the serialized state size per external token.
    if std::env::var_os("TREE_SITTER_MARKDOWN_REPORT_SIZE").is_some() {
        scanner.define("TREE_SITTER_MARKDOWN_REPORT_SIZE", None);
    }
    println!("cargo:rerun-if-env-changed=TREE_SITTER_MARKDOWN_REPORT_SIZE");
    scanner
        .file(src_dir.join("scanner.cc"))
        .compile("tree-sitter-markdown-scanner");
}

fn build_scss(src_dir: &Path) {
    cc::Build::new()
        .flag_if_supported("-Wno-unused-parameter")
        .std("c11")
        .include(src_dir)
        .file(src_dir.join("parser.c"))
        .file(src_dir.join("scanner.c"))
        .compile("tree-sitter-scss");
}
