#[cfg(test)]
mod grammar_hash;
pub mod language;
pub mod languages;
#[cfg(any(feature = "lang-markdown", feature = "lang-scss"))]
mod vendored_grammars;

use language::LanguageSupport;
use std::collections::HashMap;

/// Returns `true` when `lang` (an `IndexedFile.language`/`detect_language()`
/// identifier, e.g. `"rust"`) names a Tier-1 programming language rather than
/// a Tier-2 structural/config/doc language or a DB DSL.
///
/// Allowlist by design (Tier-1 identifiers only) rather than a denylist of
/// non-code languages, so a future Tier-2 addition can't silently get
/// counted as code. Independent of which `lang-*` feature flags are
/// compiled in — a scanned file keeps its detected language even when the
/// corresponding parser feature is disabled, so this can't be derived from
/// `LanguageRegistry::supported_languages()`.
///
/// Used by `intelligence::health::score_test_coverage` to keep the
/// denominator restricted to files that could plausibly carry a test.
pub fn is_code_language(lang: &str) -> bool {
    matches!(
        lang,
        "rust"
            | "typescript"
            | "javascript"
            | "java"
            | "python"
            | "go"
            | "c"
            | "cpp"
            | "ruby"
            | "csharp"
            | "swift"
            | "kotlin"
            | "bash"
            | "php"
            | "dart"
            | "scala"
            | "lua"
            | "luau"
            | "clojure"
            | "elixir"
            | "zig"
            | "haskell"
            | "groovy"
            | "objc"
            | "r"
            | "julia"
            | "ocaml"
            | "ocaml_interface"
            | "matlab"
    )
}

pub struct LanguageRegistry {
    languages: HashMap<String, Box<dyn LanguageSupport>>,
}

impl Default for LanguageRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LanguageRegistry {
    pub fn new() -> Self {
        let mut registry = Self {
            languages: HashMap::new(),
        };
        registry.register_defaults();
        registry
    }

    fn register_defaults(&mut self) {
        #[cfg(feature = "lang-rust")]
        self.register(Box::new(languages::rust::RustLanguage));

        #[cfg(feature = "lang-typescript")]
        self.register(Box::new(languages::typescript::TypeScriptLanguage));

        #[cfg(feature = "lang-javascript")]
        self.register(Box::new(languages::javascript::JavaScriptLanguage));

        #[cfg(feature = "lang-python")]
        self.register(Box::new(languages::python::PythonLanguage));

        #[cfg(feature = "lang-java")]
        self.register(Box::new(languages::java::JavaLanguage));

        #[cfg(feature = "lang-go")]
        self.register(Box::new(languages::go::GoLanguage));

        #[cfg(feature = "lang-c")]
        self.register(Box::new(languages::c::CLanguage));

        #[cfg(feature = "lang-cpp")]
        self.register(Box::new(languages::cpp::CppLanguage));

        #[cfg(feature = "lang-ruby")]
        self.register(Box::new(languages::ruby::RubyLanguage));

        #[cfg(feature = "lang-csharp")]
        self.register(Box::new(languages::csharp::CSharpLanguage));

        #[cfg(feature = "lang-swift")]
        self.register(Box::new(languages::swift::SwiftLanguage));

        #[cfg(feature = "lang-kotlin")]
        self.register(Box::new(languages::kotlin::KotlinLanguage));

        // Tier 1 — new programming languages
        #[cfg(feature = "lang-bash")]
        self.register(Box::new(languages::bash::BashLanguage));

        #[cfg(feature = "lang-php")]
        self.register(Box::new(languages::php::PhpLanguage));

        #[cfg(feature = "lang-dart")]
        self.register(Box::new(languages::dart::DartLanguage));

        #[cfg(feature = "lang-scala")]
        self.register(Box::new(languages::scala::ScalaLanguage));

        #[cfg(feature = "lang-lua")]
        self.register(Box::new(languages::lua::LuaLanguage));

        #[cfg(feature = "lang-luau")]
        self.register(Box::new(languages::luau::LuauLanguage));

        #[cfg(feature = "lang-clojure")]
        self.register(Box::new(languages::clojure::ClojureLanguage));

        #[cfg(feature = "lang-elixir")]
        self.register(Box::new(languages::elixir::ElixirLanguage));

        #[cfg(feature = "lang-zig")]
        self.register(Box::new(languages::zig::ZigLanguage));

        #[cfg(feature = "lang-haskell")]
        self.register(Box::new(languages::haskell::HaskellLanguage));

        #[cfg(feature = "lang-groovy")]
        self.register(Box::new(languages::groovy::GroovyLanguage));

        #[cfg(feature = "lang-objc")]
        self.register(Box::new(languages::objc::ObjcLanguage));

        #[cfg(feature = "lang-r")]
        self.register(Box::new(languages::r::RLanguage));

        #[cfg(feature = "lang-julia")]
        self.register(Box::new(languages::julia::JuliaLanguage));

        #[cfg(feature = "lang-ocaml")]
        {
            self.register(Box::new(languages::ocaml::OcamlLanguage));
            self.register(Box::new(languages::ocaml::OcamlInterfaceLanguage));
        }

        #[cfg(feature = "lang-matlab")]
        self.register(Box::new(languages::matlab::MatlabLanguage));

        // Tier 2 — structural/config languages
        #[cfg(feature = "lang-css")]
        self.register(Box::new(languages::css::CssLanguage));

        #[cfg(feature = "lang-scss")]
        self.register(Box::new(languages::scss::ScssLanguage));

        #[cfg(feature = "lang-markdown")]
        self.register(Box::new(languages::markdown::MarkdownLanguage));

        #[cfg(feature = "lang-json")]
        self.register(Box::new(languages::json_lang::JsonLangLanguage));

        #[cfg(feature = "lang-yaml")]
        self.register(Box::new(languages::yaml::YamlLanguage));

        #[cfg(feature = "lang-toml")]
        self.register(Box::new(languages::toml_lang::TomlLangLanguage));

        #[cfg(feature = "lang-dockerfile")]
        self.register(Box::new(languages::dockerfile::DockerfileLanguage));

        #[cfg(feature = "lang-hcl")]
        self.register(Box::new(languages::hcl::HclLanguage));

        #[cfg(feature = "lang-proto")]
        self.register(Box::new(languages::proto::ProtoLanguage));

        #[cfg(feature = "lang-svelte")]
        self.register(Box::new(languages::svelte::SvelteLanguage));

        #[cfg(feature = "lang-makefile")]
        self.register(Box::new(languages::makefile::MakefileLanguage));

        #[cfg(feature = "lang-html")]
        self.register(Box::new(languages::html::HtmlLanguage));

        #[cfg(feature = "lang-graphql")]
        self.register(Box::new(languages::graphql::GraphqlLanguage));

        #[cfg(feature = "lang-xml")]
        self.register(Box::new(languages::xml::XmlLanguage));

        #[cfg(feature = "lang-sql")]
        self.register(Box::new(languages::sql::SqlLanguage));

        #[cfg(feature = "lang-prisma")]
        self.register(Box::new(languages::prisma::PrismaLanguage));
    }

    pub fn register(&mut self, lang: Box<dyn LanguageSupport>) {
        self.languages.insert(lang.name().to_string(), lang);
    }

    pub fn get(&self, name: &str) -> Option<&dyn LanguageSupport> {
        self.languages.get(name).map(|l| l.as_ref())
    }

    pub fn supported_languages(&self) -> Vec<&str> {
        self.languages.keys().map(|k| k.as_str()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_creates_registry() {
        let registry = LanguageRegistry::default();
        assert!(registry.get("rust").is_some());
    }

    #[test]
    fn test_supported_languages_returns_all() {
        let registry = LanguageRegistry::new();
        let langs = registry.supported_languages();
        // Unconditional floor: fires even under --no-default-features so a
        // miscounted feature flag cannot silently hollow out the registry.
        assert!(
            langs.len() >= 44,
            "expected at least 44 languages, got {}",
            langs.len()
        );
        assert!(langs.contains(&"rust"));
        assert!(langs.contains(&"python"));
    }

    #[test]
    fn test_ts_language_all_registered() {
        // Exercises ts_language() on every registered language, which is otherwise
        // uncovered because unit tests use make_parser() directly.
        let registry = LanguageRegistry::new();
        for lang_name in registry.supported_languages() {
            let lang = registry
                .get(lang_name)
                .expect("registered language missing");
            let ts_lang = lang.ts_language();
            let mut parser = tree_sitter::Parser::new();
            parser
                .set_language(&ts_lang)
                .unwrap_or_else(|e| panic!("failed to set language for {}: {}", lang_name, e));
        }
    }

    #[test]
    fn test_get_nonexistent_language() {
        let registry = LanguageRegistry::new();
        assert!(registry.get("brainfuck").is_none());
    }

    #[test]
    fn test_is_code_language_tier1() {
        assert!(is_code_language("rust"));
        assert!(is_code_language("python"));
        assert!(is_code_language("java"));
    }

    #[test]
    fn test_is_code_language_excludes_tier2() {
        assert!(!is_code_language("markdown"));
        assert!(!is_code_language("yaml"));
        assert!(!is_code_language("toml"));
        assert!(!is_code_language("json"));
        assert!(!is_code_language("sql"));
        assert!(!is_code_language("prisma"));
    }

    #[test]
    fn test_is_code_language_unknown_is_not_code() {
        assert!(!is_code_language("brainfuck"));
        assert!(!is_code_language(""));
    }
}
