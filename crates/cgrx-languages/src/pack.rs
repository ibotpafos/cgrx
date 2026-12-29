use std::fmt;
use std::path::Path;
use tree_sitter::{Language, Node, Parser};

pub type RepoPath = Path;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl From<Node<'_>> for Span {
    fn from(node: Node<'_>) -> Self {
        Self {
            start: node.start_byte(),
            end: node.end_byte(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum RelationKind {
    Calls,
    Imports,
    References,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Provenance {
    Syntax,
    /// Same-file class-like type usage, optionally bound through an exact use clause.
    PhpType {
        owner: Span,
        target: Span,
        import: Option<Span>,
    },
    /// Exact names of a PHP caller and its unconditional same-file global target.
    PhpFunction {
        caller: Span,
        target: Span,
    },
    /// Exact same-file self/super module path to a free function.
    RustModule {
        caller: Span,
        target: Span,
    },
    /// Unique, zero-argument top-level Swift free functions in a declaration-only file.
    SwiftDirect {
        caller: Span,
        target: Span,
    },
    /// Proven same-file Swift call or type dependency; both spans are Symbol.span.
    SwiftExact {
        owner: Span,
        target: Span,
    },
    /// Direct own method across plain same-module inherent impls; exact spans.
    RustSelf {
        owner: Span,
        implementation: Span,
        target_implementation: Span,
        caller: Span,
        target: Span,
    },
    /// A named, explicitly typed parameter whose receiver type exactly matches
    /// the first Rust method-lookup candidate of a same-module inherent method.
    RustParameter {
        owner: Span,
        caller: Span,
        parameter: Span,
        binding: Span,
        receiver_type: Span,
        receiver: Span,
        target_implementation: Span,
        target: Span,
    },
    /// Same-file own receiver -> direct concrete field -> declared method.
    /// Type spans identify declarations, not guessed names; field is its name.
    GoFieldReceiver {
        package: Span,
        caller: Span,
        receiver_type: Span,
        field: Span,
        field_type: Span,
        target: Span,
    },
    /// Single local binding to the address of a concrete array/slice field element.
    /// Every span belongs to the same source file; no promotion or type inference.
    GoIndexedFieldReceiver {
        package: Span,
        caller: Span,
        receiver_type: Span,
        field: Span,
        field_type: Span,
        target: Span,
        collection: Span,
        statement: Span,
        binding: Span,
        initializer: Span,
        receiver: Span,
    },
    /// Local binding assigned exactly once from a direct constructor call.
    /// Runtime resolution proves the constructor result and method receiver
    /// types match before this becomes a graph edge.
    GoLocalConstructor {
        package: Span,
        caller: Span,
        binding: Span,
        constructor: Span,
        target: Span,
    },
    /// Same-file lexical binding, with exact target and enclosing caller names.
    TsLexical {
        target: Span,
        caller: Span,
    },
    /// Actual import path and whether its local name was explicitly declared.
    GoImport {
        import_path: Span,
        explicit_alias: bool,
    },
    /// Same-source package/type identifiers and exact target method name span.
    GoSelfReceiver {
        package: Span,
        receiver_type: Span,
        target: Span,
    },
    /// Same-file construction site with exact target class and enclosing
    /// caller name spans. Runtime resolution revalidates class uniqueness
    /// before this becomes a graph edge.
    TsConstructor {
        target: Span,
        caller: Span,
    },
    /// Same-file struct literal / `Foo::new()` constructor call with exact
    /// target struct/enum name span and enclosing caller name span.
    /// Runtime revalidates that the target struct/enum has exactly one constructor
    /// declaration (or an implicit default) in this file before this becomes a graph edge.
    RustConstructor {
        target: Span,
        caller: Span,
    },
    /// Same-file construction site with exact caller and constructor (or
    /// defaulted class) name spans. Runtime resolution revalidates class and
    /// constructor uniqueness before this becomes a graph edge.
    JavaConstructor {
        caller: Span,
        target: Span,
    },
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Symbol {
    pub name: String,
    pub span: Span,
    pub search_span: Span,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Edge {
    pub relation: RelationKind,
    pub target: String,
    pub span: Span,
    pub context_span: Span,
    pub provenance: Provenance,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum UnresolvedKind {
    DynamicProperty,
    Dispatch,
    Decorator,
    Overload,
    ParserError,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Unresolved {
    pub kind: UnresolvedKind,
    pub span: Span,
    pub text: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Extraction {
    pub rust_file: Option<crate::rust::RustFileFacts>,
    pub python_file: Option<crate::python::PythonFileFacts>,
    /// Ancillary source identity; consumers bind this span to the full source
    /// hash. The existing structural digest/goldens remain symbol/edge based.
    pub package_span: Option<Span>,
    /// Const arrows are discoverable but never eligible for name-only resolution.
    pub lexical_arrows: Vec<Span>,
    pub swift_free_functions: Vec<Span>,
    /// Unresolved type syntax is a reference gap, never an invocation.
    pub swift_type_references: Vec<Span>,
    pub cpp_member_calls: Vec<crate::cpp::CppMemberCall>,
    pub symbols: Vec<Symbol>,
    pub edges: Vec<Edge>,
    pub parser_error_ranges: Vec<Span>,
    pub unresolved: Vec<Unresolved>,
}

impl Extraction {
    pub fn stable_hash(&self) -> [u8; 32] {
        let mut hasher = blake3::Hasher::new();
        for symbol in &self.symbols {
            update(&mut hasher, b"symbol", &symbol.name, symbol.span);
            update(
                &mut hasher,
                b"symbol_search",
                &symbol.name,
                symbol.search_span,
            );
        }
        for edge in &self.edges {
            update(
                &mut hasher,
                match edge.relation {
                    RelationKind::Calls => b"calls",
                    RelationKind::Imports => b"imports",
                    RelationKind::References => b"references",
                },
                &edge.target,
                edge.span,
            );
            update(&mut hasher, b"context", &edge.target, edge.context_span);
            if let Provenance::GoFieldReceiver {
                package,
                caller,
                receiver_type,
                field,
                field_type,
                target,
            }
            | Provenance::GoIndexedFieldReceiver {
                package,
                caller,
                receiver_type,
                field,
                field_type,
                target,
                ..
            } = edge.provenance
            {
                for (kind, span) in [
                    (b"go_field_package".as_slice(), package),
                    (b"go_field_caller", caller),
                    (b"go_field_receiver_type", receiver_type),
                    (b"go_field_name", field),
                    (b"go_field_type", field_type),
                    (b"go_field_target", target),
                ] {
                    update(&mut hasher, kind, "", span);
                }
            }
            if let Provenance::GoIndexedFieldReceiver {
                collection,
                statement,
                binding,
                initializer,
                receiver,
                ..
            } = edge.provenance
            {
                for (kind, span) in [
                    (b"go_indexed_collection".as_slice(), collection),
                    (b"go_indexed_statement", statement),
                    (b"go_indexed_binding", binding),
                    (b"go_indexed_initializer", initializer),
                    (b"go_indexed_receiver", receiver),
                ] {
                    update(&mut hasher, kind, "", span);
                }
            }
            if let Provenance::GoLocalConstructor {
                package,
                caller,
                binding,
                constructor,
                target,
            } = edge.provenance
            {
                for (kind, span) in [
                    (b"go_local_package".as_slice(), package),
                    (b"go_local_caller", caller),
                    (b"go_local_binding", binding),
                    (b"go_local_constructor", constructor),
                    (b"go_local_target", target),
                ] {
                    update(&mut hasher, kind, "", span);
                }
            }
            if let Provenance::RustSelf {
                owner,
                implementation,
                target_implementation,
                caller,
                target,
            } = edge.provenance
            {
                for (kind, span) in [
                    (b"rust_self_owner".as_slice(), owner),
                    (b"rust_self_impl", implementation),
                    (b"rust_self_target_impl", target_implementation),
                    (b"rust_self_caller", caller),
                    (b"rust_self_target", target),
                ] {
                    update(&mut hasher, kind, "", span);
                }
            }
            if let Provenance::RustParameter {
                owner,
                caller,
                parameter,
                binding,
                receiver_type,
                receiver,
                target_implementation,
                target,
            } = edge.provenance
            {
                for (kind, span) in [
                    (b"rust_parameter_owner".as_slice(), owner),
                    (b"rust_parameter_caller", caller),
                    (b"rust_parameter_declaration", parameter),
                    (b"rust_parameter_binding", binding),
                    (b"rust_parameter_type", receiver_type),
                    (b"rust_parameter_receiver", receiver),
                    (b"rust_parameter_impl", target_implementation),
                    (b"rust_parameter_target", target),
                ] {
                    update(&mut hasher, kind, "", span);
                }
            }
            if let Provenance::PhpType {
                owner,
                target,
                import,
            } = edge.provenance
            {
                update(&mut hasher, b"php_type_owner", "", owner);
                update(&mut hasher, b"php_type_target", "", target);
                if let Some(span) = import {
                    update(&mut hasher, b"php_type_import", "", span);
                }
            }
            if let Provenance::PhpFunction { caller, target } = edge.provenance {
                update(&mut hasher, b"php_function_caller", "", caller);
                update(&mut hasher, b"php_function_target", "", target);
            }
            if let Provenance::RustModule { caller, target } = edge.provenance {
                update(&mut hasher, b"rust_module_caller", "", caller);
                update(&mut hasher, b"rust_module_target", "", target);
            }
            if let Provenance::SwiftDirect { caller, target } = edge.provenance {
                update(&mut hasher, b"swift_direct_caller", "", caller);
                update(&mut hasher, b"swift_direct_target", "", target);
            }
            if let Provenance::SwiftExact { owner, target } = edge.provenance {
                update(&mut hasher, b"swift_exact_owner", "", owner);
                update(&mut hasher, b"swift_exact_target", "", target);
            }
            if let Provenance::TsLexical { target, caller } = edge.provenance {
                update(&mut hasher, b"ts_lexical_target", "", target);
                update(&mut hasher, b"ts_lexical_caller", "", caller);
            }
            if let Provenance::TsConstructor { target, caller } = edge.provenance {
                update(&mut hasher, b"ts_constructor_target", "", target);
                update(&mut hasher, b"ts_constructor_caller", "", caller);
            }
            if let Provenance::RustConstructor { target, caller } = edge.provenance {
                update(&mut hasher, b"rust_constructor_target", "", target);
                update(&mut hasher, b"rust_constructor_caller", "", caller);
            }
            if let Provenance::GoImport {
                import_path,
                explicit_alias,
            } = edge.provenance
            {
                update(
                    &mut hasher,
                    b"go_import_path",
                    if explicit_alias {
                        "explicit"
                    } else {
                        "implicit"
                    },
                    import_path,
                );
            }
            if let Provenance::GoSelfReceiver {
                package,
                receiver_type,
                target,
            } = edge.provenance
            {
                update(&mut hasher, b"go_self_package", "", package);
                update(&mut hasher, b"go_self_type", "", receiver_type);
                update(&mut hasher, b"go_self_target", "", target);
            }
            if let Provenance::JavaConstructor { caller, target } = edge.provenance {
                update(&mut hasher, b"java_ctor_caller", "", caller);
                update(&mut hasher, b"java_ctor_target", "", target);
            }
        }
        for span in &self.lexical_arrows {
            update(&mut hasher, b"lexical_arrow", "", *span);
        }
        for span in &self.swift_free_functions {
            update(&mut hasher, b"swift_free_function", "", *span);
        }
        for span in &self.swift_type_references {
            update(&mut hasher, b"swift_type_reference", "", *span);
        }
        for span in &self.parser_error_ranges {
            update(&mut hasher, b"parser_error", "", *span);
        }
        for candidate in &self.unresolved {
            let kind: &[u8] = match candidate.kind {
                UnresolvedKind::DynamicProperty => b"dynamic_property",
                UnresolvedKind::Dispatch => b"dispatch",
                UnresolvedKind::Decorator => b"decorator",
                UnresolvedKind::Overload => b"overload",
                UnresolvedKind::ParserError => b"parser_error",
            };
            update(&mut hasher, kind, &candidate.text, candidate.span);
        }
        *hasher.finalize().as_bytes()
    }
}

fn update(hasher: &mut blake3::Hasher, kind: &[u8], text: &str, span: Span) {
    hasher.update(&(kind.len() as u64).to_le_bytes());
    hasher.update(kind);
    hasher.update(&(text.len() as u64).to_le_bytes());
    hasher.update(text.as_bytes());
    hasher.update(&(span.start as u64).to_le_bytes());
    hasher.update(&(span.end as u64).to_le_bytes());
}

#[derive(Debug, Eq, PartialEq)]
pub enum ExtractError {
    AbsolutePath,
    ParserLanguage,
    ParseFailed,
}

impl fmt::Display for ExtractError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::AbsolutePath => "repository path must be relative",
            Self::ParserLanguage => "parser language initialization failed",
            Self::ParseFailed => "parser returned no syntax tree",
        })
    }
}

impl std::error::Error for ExtractError {}

pub trait LanguagePack: Send + Sync {
    fn id(&self) -> &'static str;
    fn extensions(&self) -> &'static [&'static str];
    fn language(&self) -> Language;
    fn language_for_path(&self, _path: &RepoPath) -> Language {
        self.language()
    }
    fn classify(&self, node: Node<'_>, source: &[u8], extraction: &mut Extraction);

    /// Validate a temporary syntax-only retry without extracting any graph edges.
    fn syntax_clean(&self, path: &RepoPath, source: &[u8]) -> bool {
        let mut parser = Parser::new();
        parser.set_language(&self.language_for_path(path)).is_ok()
            && parser
                .parse(source, None)
                .is_some_and(|tree| !tree.root_node().has_error())
    }

    fn extract(&self, path: &RepoPath, source: &[u8]) -> Result<Extraction, ExtractError> {
        if path.is_absolute() {
            return Err(ExtractError::AbsolutePath);
        }
        let mut parser = Parser::new();
        parser
            .set_language(&self.language_for_path(path))
            .map_err(|_| ExtractError::ParserLanguage)?;
        let tree = parser
            .parse(source, None)
            .ok_or(ExtractError::ParseFailed)?;
        let mut extraction = Extraction::default();
        walk_with(
            tree.root_node(),
            source,
            &mut extraction,
            false,
            &mut |node, source, extraction| self.classify(node, source, extraction),
        );
        normalize_extraction(&mut extraction);
        Ok(extraction)
    }
}

pub(crate) fn normalize_extraction(extraction: &mut Extraction) {
    extraction.lexical_arrows.sort();
    extraction.lexical_arrows.dedup();
    extraction.swift_free_functions.sort();
    extraction.swift_free_functions.dedup();
    extraction.swift_type_references.sort();
    extraction.swift_type_references.dedup();
    extraction.symbols.sort();
    extraction.symbols.dedup();
    extraction.edges.sort();
    extraction.edges.dedup();
    extraction.parser_error_ranges.sort();
    extraction.parser_error_ranges.dedup();
    extraction.unresolved.sort();
    extraction.unresolved.dedup();
}

thread_local! {
    static RECURSION_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// RAII recursion bound for pack helper functions that descend tree-sitter
/// trees: past the cap the helper abstains (its callers already treat
/// missing/false as unresolved) instead of overflowing the stack.
pub(crate) struct DepthGuard;

impl DepthGuard {
    pub(crate) fn enter() -> Self {
        RECURSION_DEPTH.with(|depth| depth.set(depth.get() + 1));
        DepthGuard
    }

    pub(crate) fn exceeded(&self) -> bool {
        RECURSION_DEPTH.with(|depth| depth.get() > 512)
    }
}

impl Drop for DepthGuard {
    fn drop(&mut self) {
        RECURSION_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

#[test]
fn cursor_walk_preserves_order_and_error_boundaries() {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
        .unwrap();
    let source = b"const a = 1; } const b = f(2);";
    let tree = parser.parse(source, None).unwrap();
    let root = tree.root_node();
    assert!(root.has_error());
    let mut expected = Vec::new();
    let mut pending = vec![(root, 0)];
    while let Some((node, depth)) = pending.pop() {
        expected.push((node, depth));
        let mut cursor = node.walk();
        let children: Vec<_> = node.children(&mut cursor).collect();
        pending.extend(children.into_iter().rev().map(|n| (n, depth + 1)));
    }
    let mut actual = Vec::new();
    preorder(root, |n, d| {
        actual.push((n, d));
        true
    });
    assert_eq!(actual, expected);
    let mut named = Vec::new();
    visit(root, &mut |node| named.push(node));
    assert_eq!(
        named,
        expected
            .iter()
            .filter_map(|(n, _)| n.is_named().then_some(*n))
            .collect::<Vec<_>>()
    );
    let mut out = Extraction::default();
    let mut classified = Vec::new();
    walk_with(root, source, &mut out, false, &mut |n, _, _| {
        classified.push(n)
    });
    assert!(!out.parser_error_ranges.is_empty());
    assert_eq!(
        classified,
        expected
            .into_iter()
            .map(|(n, _)| n)
            .filter(|n| !std::iter::successors(Some(*n), |node| node.parent())
                .any(|p| p.is_error() || p.is_missing()))
            .collect::<Vec<_>>()
    );
}

/// Reuse one cursor even for deeply nested trees. Return false to skip a subtree.
fn preorder<'tree>(root: Node<'tree>, mut enter: impl FnMut(Node<'tree>, usize) -> bool) {
    let mut cursor = root.walk();
    let mut depth = 0;
    loop {
        if enter(cursor.node(), depth) && cursor.goto_first_child() {
            depth += 1;
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
            depth -= 1;
        }
    }
}

pub(crate) fn walk_with<'tree>(
    root: Node<'tree>,
    source: &[u8],
    extraction: &mut Extraction,
    inside_error: bool,
    classify: &mut impl FnMut(Node<'tree>, &[u8], &mut Extraction),
) {
    let mut error_depth = None;
    preorder(root, |node, depth| {
        if error_depth.is_some_and(|start| depth <= start) {
            error_depth = None;
        }
        if node.is_error() || node.is_missing() {
            error_depth.get_or_insert(depth);
            let span = Span::from(node);
            extraction.parser_error_ranges.push(span);
            extraction.unresolved.push(Unresolved {
                kind: UnresolvedKind::ParserError,
                span,
                text: text(node, source),
            });
        }
        if !inside_error && error_depth.is_none() {
            classify(node, source, extraction);
        }
        true
    });
}

/// Iterative pre-order visit over named children (shared by all packs).
pub(crate) fn visit<'tree>(root: Node<'tree>, apply: &mut impl FnMut(Node<'tree>)) {
    preorder(root, |node, depth| {
        if depth != 0 && !node.is_named() {
            return false;
        }
        apply(node);
        true
    });
}

pub(crate) fn has_ancestor(mut node: Node<'_>, kind: &str) -> bool {
    while let Some(parent) = node.parent() {
        if parent.kind() == kind {
            return true;
        }
        node = parent;
    }
    false
}

pub(crate) fn text(node: Node<'_>, source: &[u8]) -> String {
    node.utf8_text(source).unwrap_or_default().to_owned()
}

pub(crate) fn symbol(node: Node<'_>, source: &[u8], extraction: &mut Extraction) {
    if let Some(name) = node.child_by_field_name("name") {
        extraction.symbols.push(Symbol {
            name: text(name, source),
            span: Span::from(name),
            search_span: Span::from(node),
        });
    }
}

pub(crate) fn unresolved(
    kind: UnresolvedKind,
    node: Node<'_>,
    source: &[u8],
    extraction: &mut Extraction,
) {
    extraction.unresolved.push(Unresolved {
        kind,
        span: Span::from(node),
        text: text(node, source),
    });
}

pub(crate) fn evidence_span(mut node: Node<'_>, statement_kinds: &[&str]) -> Span {
    while let Some(parent) = node.parent() {
        if statement_kinds.contains(&parent.kind()) {
            return Span::from(parent);
        }
        node = parent;
    }
    Span::from(node)
}

pub fn pack_for_path(path: &RepoPath) -> Option<&'static dyn LanguagePack> {
    let extension = path.extension()?.to_str()?;
    let pack = [
        &crate::c::C_PACK as &dyn LanguagePack,
        &crate::cpp::CPP_PACK,
        &crate::typescript::TYPESCRIPT as &dyn LanguagePack,
        &crate::go::GO,
        &crate::java::JAVA,
        &crate::kotlin::KOTLIN,
        &crate::python::PYTHON,
        &crate::rust::RUST,
        &crate::swift::SWIFT_PACK,
    ]
    .into_iter()
    .find(|pack| pack.extensions().contains(&extension));
    // Separate validation policy: not part of the reviewed default registry.
    #[cfg(feature = "experimental-php")]
    if pack.is_none() && crate::php::PHP_PACK.extensions().contains(&extension) {
        return Some(&crate::php::PHP_PACK);
    }
    #[cfg(feature = "experimental-javascript")]
    if pack.is_none()
        && crate::javascript::JAVASCRIPT
            .extensions()
            .contains(&extension)
    {
        return Some(&crate::javascript::JAVASCRIPT);
    }
    pack
}

/// Select the dialect of ambiguous `.h` files from syntax, preserving valid C.
/// C++ constructs and fewer parser errors are required before changing dialect.
pub fn pack_for_source(path: &RepoPath, source: &[u8]) -> Option<&'static dyn LanguagePack> {
    let pack = pack_for_path(path)?;
    if path.extension().and_then(|ext| ext.to_str()) != Some("h") {
        return Some(pack);
    }
    let mut parser = Parser::new();
    parser.set_language(&crate::c::C_PACK.language()).ok()?;
    let c_tree = parser.parse(source, None)?;
    parser.set_language(&crate::cpp::CPP_PACK.language()).ok()?;
    let cpp_tree = parser.parse(source, None)?;
    let mut stack = vec![cpp_tree.root_node()];
    let mut cpp_syntax = false;
    let mut cpp_keyword = false;
    while let Some(node) = stack.pop() {
        cpp_keyword |= matches!(
            node.kind(),
            "constexpr"
                | "consteval"
                | "constinit"
                | "decltype"
                | "noexcept"
                | "template"
                | "namespace"
                | "class"
                | "using"
                | "typename"
                | "nullptr"
                | "requires"
                | "concept"
        );
        cpp_syntax |= matches!(
            node.kind(),
            "class_specifier"
                | "namespace_definition"
                | "template_declaration"
                | "access_specifier"
                | "reference_declarator"
                | "rvalue_reference_declarator"
                | "qualified_identifier"
                | "alias_declaration"
                | "using_declaration"
                | "linkage_specification"
                | "enum_specifier"
                | "trailing_return_type"
        );
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
    }
    // C's permissive typedef-name syntax can also parse `constexpr int f()`.
    // Require actual C++ keyword tokens in a valid C++ tree, not text matches
    // in comments or strings, before overriding an otherwise valid C parse.
    if !cpp_tree.root_node().has_error() && cpp_keyword {
        return Some(&crate::cpp::CPP_PACK);
    }
    if (!cpp_tree.root_node().has_error() || cpp_syntax)
        && error_weight(cpp_tree.root_node()) < error_weight(c_tree.root_node())
    {
        Some(&crate::cpp::CPP_PACK)
    } else {
        Some(pack)
    }
}

fn error_weight(root: Node<'_>) -> usize {
    let mut total = 0usize;
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.is_error() || node.is_missing() {
            total = total.saturating_add(node.end_byte().saturating_sub(node.start_byte()).max(1));
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    total
}
