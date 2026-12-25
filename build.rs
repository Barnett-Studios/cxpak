#[path = "src/parser/grammar_hash.rs"]
mod grammar_hash;

use std::io;
use std::path::{Path, PathBuf};

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-changed=Cargo.lock");
    println!("cargo:rerun-if-changed=src/parser/grammar_hash.rs");
    println!("cargo:rerun-if-env-changed=TREE_SITTER_MARKDOWN_REPORT_SIZE");

    let report_size = std::env::var_os("TREE_SITTER_MARKDOWN_REPORT_SIZE").is_some();
    let units = grammar_hash::units(report_size);

    let mut dirs: Vec<&str> = units.iter().map(|unit| unit.src_dir).collect();
    dirs.dedup();
    let mut sources: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        sources.extend(grammar_hash::source_files(Path::new(dir))?);
    }
    for path in &sources {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let lock = std::fs::read_to_string("Cargo.lock").unwrap_or_default();
    let hash = grammar_hash::grammar_hash(&lock, &units, &sources)?;
    println!("cargo:rustc-env=CXPAK_GRAMMAR_HASH={hash}");

    for unit in &units {
        if std::env::var_os(unit.feature).is_some() {
            compile(unit);
        }
    }
    Ok(())
}

fn compile(unit: &grammar_hash::Unit) {
    let src_dir = Path::new(unit.src_dir);
    let mut build = cc::Build::new();
    build.cpp(unit.cpp).include(src_dir);
    if let Some(std) = unit.std {
        build.std(std);
    }
    for define in &unit.defines {
        build.define(define, None);
    }
    for flag in unit.flags {
        build.flag_if_supported(flag);
    }
    for file in unit.files {
        build.file(src_dir.join(file));
    }
    build.compile(unit.library);
}
