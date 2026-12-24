//! Grammars that `build.rs` compiles from `vendor/`.

use tree_sitter::Language;

extern "C" {
    #[cfg(feature = "lang-markdown")]
    fn tree_sitter_markdown() -> Language;
    #[cfg(feature = "lang-scss")]
    fn tree_sitter_scss() -> Language;
}

#[cfg(feature = "lang-markdown")]
pub fn markdown() -> Language {
    // SAFETY: the generated parser returns a pointer to its static language table.
    unsafe { tree_sitter_markdown() }
}

#[cfg(feature = "lang-scss")]
pub fn scss() -> Language {
    // SAFETY: the generated parser returns a pointer to its static language table.
    unsafe { tree_sitter_scss() }
}
