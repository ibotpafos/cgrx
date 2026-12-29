//! Deterministic C, C++, Go, Java, Kotlin, Swift, TypeScript, Python, and Rust packs.

mod c;
mod call_targets;
mod cpp;
mod go;
mod java;
pub mod javascript;
mod kotlin;
mod pack;
mod python;
mod rust;
mod swift;
pub use swift::swift_module_dependencies;
mod typescript;

// The PHP prototype has not met the production evidence contract either; it
// stays buildable behind its feature without exposing unvalidated
// relationships at runtime.
#[cfg(any(test, feature = "experimental-php"))]
mod php;

pub use pack::{
    Edge, ExtractError, Extraction, LanguagePack, Provenance, RelationKind, RepoPath, Span, Symbol,
    Unresolved, UnresolvedKind, pack_for_path, pack_for_source,
};

/// Effective registry policy, including Cargo dependency feature unification.
pub const EXPERIMENTAL_PHP_ENABLED: bool = cfg!(feature = "experimental-php");
// Compatibility policy name: Swift is part of the default registry. The old
// experimental-swift feature remains accepted but no longer changes coverage.
pub const EXPERIMENTAL_SWIFT_ENABLED: bool = true;
pub const EXPERIMENTAL_JAVASCRIPT_ENABLED: bool = cfg!(feature = "experimental-javascript");

pub use call_targets::{SwiftCompilerSites, call_target_spans, swift_compiler_sites};
pub use cpp::CppMemberCall;
pub use go::{GoCallableKind, GoCallableType, go_callable_type};
pub use python::{PythonFileFacts, PythonImportBinding};
pub use rust::RustFileFacts;

// Exact import facts and conservative site classification for runtime integration.
pub use typescript::ts_declarations;
pub use typescript::ts_imports;

/// Comparison operators in actual expressions, excluding comments and strings.
pub fn comparison_sites(
    path: &RepoPath,
    source: &str,
    range: std::ops::Range<usize>,
) -> Option<Vec<(usize, usize, &'static str)>> {
    let pack = pack_for_path(path)?;
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&pack.language_for_path(path)).ok()?;
    let tree = parser.parse(source, None)?;
    if tree.root_node().has_error() {
        return None;
    }
    let mut sites = Vec::new();
    pack::visit(tree.root_node(), &mut |node| {
        if node.start_byte() < range.start
            || node.end_byte() > range.end
            || !matches!(
                node.kind(),
                "binary_expression" | "binary_operator" | "comparison_operator"
            )
        {
            return;
        }
        let mut cursor = node.walk();
        for token in node.children(&mut cursor) {
            let replacement = match token.kind() {
                "==" => "!=",
                "!=" => "==",
                "===" => "!==",
                "!==" => "===",
                "<" => "<=",
                ">" => ">=",
                "<=" => "<",
                ">=" => ">",
                _ => continue,
            };
            sites.push((token.start_byte(), token.end_byte(), replacement));
        }
    });
    sites.sort_unstable();
    Some(sites)
}

#[cfg(test)]
mod experimental_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn javascript_registry_requires_explicit_policy() {
        for extension in ["js", "mjs", "cjs"] {
            assert_eq!(
                pack_for_path(Path::new(&format!("main.{extension}"))).is_some(),
                EXPERIMENTAL_JAVASCRIPT_ENABLED
            );
        }
        assert!(pack_for_path(Path::new("main.jsx")).is_none());
    }

    #[test]
    fn experimental_grammars_follow_the_explicit_build_policy() {
        let pack = &php::PHP_PACK;
        assert!(!pack.id().is_empty());
        for extension in pack.extensions() {
            let path = format!("example.{extension}");
            assert_eq!(
                pack_for_path(Path::new(&path)).is_some(),
                EXPERIMENTAL_PHP_ENABLED,
                "{path}"
            );
            // Parser initialization is not evidence of semantic support.
            pack.extract(Path::new(&path), b"").unwrap();
        }
        // Retired prototype languages stay unregistered entirely.
        for extension in ["cs", "ex", "exs", "rb", "rake", "gemspec", "scala", "sc"] {
            assert!(
                pack_for_path(Path::new(&format!("example.{extension}"))).is_none(),
                "{extension}"
            );
        }
    }

    #[test]
    fn swift_registry_is_enabled_without_an_experimental_feature() {
        assert_eq!(
            pack_for_path(Path::new("Sources/App.swift")).is_some(),
            EXPERIMENTAL_SWIFT_ENABLED
        );
        assert_eq!(
            pack_for_path(Path::new("Sources/App.swift")).unwrap().id(),
            "swift"
        );
    }

    #[test]
    fn cpp_project_fit_shadow_respects_parameters_and_block_boundaries() {
        let source = br#"
namespace daw {
bool supportedRate(unsigned rate) { return rate == 48000; }
void sibling() {
    { auto supportedRate = [](unsigned) { return false; }; supportedRate(48000); }
    supportedRate(48000);
}
void parameter(bool (*supportedRate)(unsigned)) { supportedRate(48000); }
void later() {
    supportedRate(48000);
    auto supportedRate = [](unsigned) { return false; };
}
}
"#;
        let extraction = cpp::CPP_PACK
            .extract(Path::new("project-fit-shadow-scopes.cpp"), source)
            .unwrap();
        let calls: Vec<&str> = extraction
            .edges
            .iter()
            .filter(|edge| edge.relation == RelationKind::Calls)
            .map(|edge| edge.target.as_str())
            .collect();
        assert_eq!(calls, ["supportedRate", "supportedRate"]);
        assert_eq!(
            extraction
                .unresolved
                .iter()
                .filter(|site| site.kind == UnresolvedKind::Dispatch)
                .count(),
            2
        );
        assert!(extraction.parser_error_ranges.is_empty());
    }

    #[test]
    fn cpp_project_fit_local_shadow_does_not_prove_free_function_call() {
        let source = br#"
namespace daw {
bool supportedRate(unsigned rate) { return rate == 48000; }
void direct() { supportedRate(48000); }
void shadowed() {
    auto supportedRate = [](unsigned) { return false; };
    supportedRate(48000);
}
}
"#;
        let extraction = cpp::CPP_PACK
            .extract(Path::new("project-fit-shadow.cpp"), source)
            .unwrap();
        let calls: Vec<&str> = extraction
            .edges
            .iter()
            .filter(|edge| edge.relation == RelationKind::Calls)
            .map(|edge| edge.target.as_str())
            .collect();
        assert_eq!(calls, ["supportedRate"]);
        assert!(extraction.unresolved.iter().any(
            |site| site.kind == UnresolvedKind::Dispatch && site.text == "supportedRate(48000)"
        ));
    }

    #[test]
    fn cpp_project_fit_calls_do_not_promote_unknown_receivers() {
        // DAW uses direct helper calls; VocalClean uses receiver calls such as
        // wola_.prepare(). The latter must not become a proven CALLS edge.
        let source = br#"
namespace daw {
bool supportedRate(unsigned rate) { return rate == 48000; }
void process() { supportedRate(48000); engine.prepare(); }
}
"#;
        let extraction = cpp::CPP_PACK
            .extract(Path::new("project-fit-calls.cpp"), source)
            .unwrap();
        let calls: Vec<&str> = extraction
            .edges
            .iter()
            .filter(|edge| edge.relation == RelationKind::Calls)
            .map(|edge| edge.target.as_str())
            .collect();
        assert_eq!(calls, ["supportedRate"]);
        let dispatch_gaps: Vec<&str> = extraction
            .unresolved
            .iter()
            .filter(|site| site.kind == UnresolvedKind::Dispatch)
            .map(|site| site.text.as_str())
            .collect();
        assert_eq!(dispatch_gaps, ["engine.prepare()"]);
    }

    #[test]
    fn cpp_project_fit_definitions_from_daw_and_vocal_patterns() {
        // Reduced from the definition shapes in My DAW/engine/audio/clip.cpp and
        // VocalCleanLive/Source/DSP/LiveCleanEngine.cpp. This is an extractor
        // canary, not evidence that C++ call resolution is production-ready.
        let source = br#"
namespace daw {
namespace {
bool supportedRate(unsigned rate) { return rate == 48000; }
}
Clip::Clip(int count) : count_(count) {}
const float* Clip::samples() const { return data_; }
}
namespace clarity::clean {
float clampUnit(float value) noexcept { return value; }
void LiveCleanEngine::prepare(double sampleRate) noexcept { reset(); }
}
"#;
        let extraction = cpp::CPP_PACK
            .extract(Path::new("project-fit.cpp"), source)
            .unwrap();
        let names: Vec<&str> = extraction
            .symbols
            .iter()
            .map(|symbol| symbol.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "Clip",
                "clampUnit",
                "clarity::clean",
                "daw",
                "prepare",
                "samples",
                "supportedRate"
            ]
        );
        for symbol in &extraction.symbols {
            assert_eq!(
                &source[symbol.span.start..symbol.span.end],
                symbol.name.as_bytes()
            );
            assert!(symbol.search_span.start <= symbol.span.start);
            assert!(symbol.span.end <= symbol.search_span.end);
        }
        assert!(
            extraction.parser_error_ranges.is_empty(),
            "parser errors: {:?}",
            extraction.parser_error_ranges
        );
    }
}

mod quality;
pub use quality::{HardcodeSite, QualityCheck, QualityFinding, check_quality, hardcode_sites};
