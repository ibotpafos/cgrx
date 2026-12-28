#[path = "ts_declarations.rs"]
pub mod ts_declarations;
#[path = "ts_imports.rs"]
pub mod ts_imports;

use crate::pack::{
    Edge, ExtractError, Extraction, LanguagePack, Provenance, RelationKind, Span, UnresolvedKind,
    evidence_span, has_ancestor, normalize_extraction, symbol, text, unresolved, visit, walk_with,
};
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::{Language, Node, Parser, Tree};

pub(crate) static TYPESCRIPT: TypeScript = TypeScript;

pub(crate) struct TypeScript;

#[test]
fn shared_ts_tree_preserves_symbols_imports_and_errors() {
    for (path, source) in [
        (
            "main.ts",
            r#"import { f } from "./dep"; export function run() { return f() }"#,
        ),
        ("ui.tsx", r#"export const App = () => <div>Hello</div>"#),
        ("bad.ts", "function broken( {"),
        ("type.ts", r#"const mod = load<typeof import("./foo")>();"#),
    ] {
        let bytes = source.as_bytes();
        let (extraction, facts) = ts_imports::extract_with_facts(path, bytes).unwrap();
        assert_eq!(
            extraction,
            TYPESCRIPT
                .extract(std::path::Path::new(path), bytes)
                .unwrap()
        );
        assert_eq!(facts, ts_imports::TsFileFacts::parse(path, bytes));
    }
}

#[test]
fn import_type_arguments_keep_the_runtime_call() {
    let source =
        br#"async function run() { const actual = await load<typeof import("./module")>(); }"#;
    let mut parser = Parser::new();
    parser.set_language(&TYPESCRIPT.language()).unwrap();
    let tree = parse_typescript(&mut parser, source).unwrap();
    let root = tree.root_node();
    assert!(!root.has_error(), "{}", root.to_sexp());
    let start = source.windows(4).position(|w| w == b"load").unwrap();
    let name = root.descendant_for_byte_range(start, start + 4).unwrap();
    assert_eq!(name.parent().unwrap().kind(), "call_expression");
    for bad in [
        r#"load<typeof import(value)>()"#,
        r#"load<typeof import("m")>(); const = ;"#,
    ] {
        assert!(
            parse_typescript(&mut parser, bad.as_bytes())
                .unwrap()
                .root_node()
                .has_error()
        );
    }
}

fn parse_typescript(parser: &mut Parser, source: &[u8]) -> Option<Tree> {
    let tree = parser.parse(source, None)?;
    if !tree.root_node().has_error() {
        return Some(tree);
    }

    // Type arguments are erased at runtime. Blank only recognized grammar
    // errors for a second parse while preserving byte offsets.
    let mut ranges = Vec::new();
    let mut pending = vec![tree.root_node()];
    while let Some(node) = pending.pop() {
        if node.is_error() {
            let Some(range) = import_type_arguments(node, source) else {
                return Some(tree);
            };
            ranges.push(range);
            continue;
        }
        if node.is_missing() {
            let Some(types) = tagged_template_type_arguments(node) else {
                return Some(tree);
            };
            ranges.push(types.byte_range());
            continue;
        }
        let mut cursor = node.walk();
        pending.extend(node.children(&mut cursor).filter(|child| child.has_error()));
    }
    if ranges.is_empty() {
        return Some(tree);
    }
    let mut normalized = source.to_vec();
    for range in ranges {
        for byte in &mut normalized[range] {
            if !matches!(*byte, b'\n' | b'\r') {
                *byte = b' ';
            }
        }
    }
    parser
        .parse(normalized, None)
        .filter(|reparsed| !reparsed.root_node().has_error())
        .or(Some(tree))
}

// The grammar can read load<typeof import("m")>() as a comparison followed
// by an unexpected >(). Only recover a single literal module type.
fn import_type_arguments(error: Node<'_>, source: &[u8]) -> Option<std::ops::Range<usize>> {
    if source.get(error.byte_range())? != b">()" {
        return None;
    }
    let prev = error.prev_named_sibling()?;
    let binary = prev.child_by_field_name("value").unwrap_or(prev);
    let op = binary.child_by_field_name("operator")?;
    let right = binary.child_by_field_name("right")?;
    let import = right.child_by_field_name("argument")?;
    let args = import.child_by_field_name("arguments")?;
    (binary.kind() == "binary_expression"
        && op.kind() == "<"
        && right.child_by_field_name("operator")?.kind() == "typeof"
        && import.child_by_field_name("function")?.kind() == "import"
        && args.named_child_count() == 1
        && args.named_child(0)?.kind() == "string"
        && !binary.has_error()
        && binary.end_byte() == error.start_byte())
    .then_some(op.start_byte()..error.start_byte() + 1)
}

fn tagged_template_type_arguments(missing: Node<'_>) -> Option<Node<'_>> {
    let assertion = missing.parent()?;
    let call = assertion.parent()?;
    let tag = assertion.named_child(0)?;
    let types = tag.child_by_field_name("type_arguments")?;
    let template = call.child_by_field_name("arguments")?;
    (missing.kind() == "!"
        && assertion.kind() == "non_null_expression"
        && tag.kind() == "instantiation_expression"
        && !tag.has_error()
        && types.end_byte() == missing.start_byte()
        && call.kind() == "call_expression"
        && call.child_by_field_name("function") == Some(assertion)
        && template.kind() == "template_string")
        .then_some(types)
}

impl TypeScript {
    fn parse_tree(&self, path: &std::path::Path, source: &[u8]) -> Result<Tree, ExtractError> {
        if path.is_absolute() {
            return Err(ExtractError::AbsolutePath);
        }
        let mut parser = Parser::new();
        parser
            .set_language(&self.language_for_path(path))
            .map_err(|_| ExtractError::ParserLanguage)?;
        parse_typescript(&mut parser, source).ok_or(ExtractError::ParseFailed)
    }

    fn extract_tree(&self, tree: &Tree, source: &[u8]) -> Extraction {
        let context = LexicalContext::new(tree.root_node(), source);
        let reference_imports = type_reference_imports(tree.root_node(), source);
        let classes = class_declaration_spans(tree.root_node(), source);
        let mut extraction = Extraction::default();
        walk_with(
            tree.root_node(),
            source,
            &mut extraction,
            false,
            &mut |node, source, extraction| {
                if node.kind() == "type_identifier"
                    && !has_ancestor(node, "import_statement")
                    && let Some(module) = reference_imports.get(&text(node, source))
                {
                    extraction.edges.push(Edge {
                        relation: RelationKind::References,
                        target: module.clone(),
                        span: Span::from(node),
                        context_span: evidence_span(
                            node,
                            &[
                                "type_alias_declaration",
                                "required_parameter",
                                "optional_parameter",
                                "function_declaration",
                            ],
                        ),
                        provenance: Provenance::Syntax,
                    });
                }
                if const_arrow(node, source).is_some() && !node.has_error() {
                    symbol(node, source, extraction);
                    extraction
                        .lexical_arrows
                        .push(Span::from(node.child_by_field_name("name").unwrap()));
                }
                if node.kind() == "new_expression"
                    && !has_ancestor(node, "decorator")
                    && let Some(constructor) = node
                        .child_by_field_name("constructor")
                        .filter(|constructor| constructor.kind() == "identifier")
                    && !constructor_shadowed(node, &text(constructor, source), source)
                    && let Some([target_span]) = classes
                        .get(text(constructor, source).as_str())
                        .map(Vec::as_slice)
                    && let Some(caller_span) = enclosing_named_function_span(node)
                {
                    extraction.edges.push(Edge {
                        relation: RelationKind::Calls,
                        target: text(constructor, source),
                        span: Span::from(node),
                        context_span: evidence_span(
                            node,
                            &[
                                "lexical_declaration",
                                "expression_statement",
                                "return_statement",
                            ],
                        ),
                        provenance: Provenance::TsConstructor {
                            target: *target_span,
                            caller: caller_span,
                        },
                    });
                    return;
                }
                if node.kind() == "call_expression"
                    && !has_ancestor(node, "decorator")
                    && let Some(function) = node
                        .child_by_field_name("function")
                        .filter(|f| f.kind() == "identifier")
                {
                    match context.resolve_call(node, function, source) {
                        CallBinding::Gap => {
                            unresolved(UnresolvedKind::Dispatch, node, source, extraction);
                            return;
                        }
                        CallBinding::Exact(provenance) => {
                            extraction.edges.push(Edge {
                                relation: RelationKind::Calls,
                                target: text(function, source),
                                span: Span::from(node),
                                context_span: evidence_span(
                                    node,
                                    &[
                                        "lexical_declaration",
                                        "expression_statement",
                                        "return_statement",
                                    ],
                                ),
                                provenance,
                            });
                            return;
                        }
                        CallBinding::Syntax => {}
                    }
                }
                self.classify(node, source, extraction);
            },
        );
        normalize_extraction(&mut extraction);
        extraction
    }
}

impl LanguagePack for TypeScript {
    fn id(&self) -> &'static str {
        "typescript"
    }

    fn extensions(&self) -> &'static [&'static str] {
        &["ts", "tsx"]
    }

    fn language(&self) -> Language {
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
    }

    fn language_for_path(&self, path: &std::path::Path) -> Language {
        if path.extension().and_then(|extension| extension.to_str()) == Some("tsx") {
            tree_sitter_typescript::LANGUAGE_TSX.into()
        } else {
            self.language()
        }
    }

    fn extract(&self, path: &std::path::Path, source: &[u8]) -> Result<Extraction, ExtractError> {
        Ok(self.extract_tree(&self.parse_tree(path, source)?, source))
    }

    fn classify(&self, node: Node<'_>, source: &[u8], extraction: &mut Extraction) {
        match node.kind() {
            "function_declaration"
            | "method_definition"
            | "class_declaration"
            | "interface_declaration" => symbol(node, source, extraction),
            "import_statement" => extraction.edges.push(Edge {
                relation: RelationKind::Imports,
                target: text(node, source),
                span: Span::from(node),
                context_span: Span::from(node),
                provenance: Provenance::Syntax,
            }),
            "call_expression" => {
                if has_ancestor(node, "decorator") {
                    return;
                }
                let Some(function) = node.child_by_field_name("function") else {
                    return;
                };
                if function.kind() == "identifier" {
                    extraction.edges.push(Edge {
                        relation: RelationKind::Calls,
                        target: text(function, source),
                        span: Span::from(node),
                        context_span: evidence_span(
                            node,
                            &[
                                "lexical_declaration",
                                "expression_statement",
                                "return_statement",
                            ],
                        ),
                        provenance: Provenance::Syntax,
                    });
                } else {
                    if function.kind() == "subscript_expression" {
                        unresolved(UnresolvedKind::DynamicProperty, node, source, extraction);
                    }
                    unresolved(UnresolvedKind::Dispatch, node, source, extraction);
                }
            }
            "decorator" => unresolved(UnresolvedKind::Decorator, node, source, extraction),
            "function_signature" | "method_signature" => {
                unresolved(UnresolvedKind::Overload, node, source, extraction)
            }
            _ => {}
        }
    }
}

/// Spans of plain same-file class declaration names keyed by class name.
/// Error subtrees are skipped, mirroring walk_with classification bounds.
/// Multiple declarations of one name keep every span so callers can treat
/// the name as ambiguous instead of guessing a constructor target.
fn class_declaration_spans(root: Node<'_>, source: &[u8]) -> BTreeMap<String, Vec<Span>> {
    let mut classes = BTreeMap::<String, Vec<Span>>::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.has_error() {
            continue;
        }
        if node.kind() == "class_declaration"
            && let Some(name) = node.child_by_field_name("name")
        {
            classes
                .entry(text(name, source))
                .or_default()
                .push(Span::from(name));
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
    classes
}

/// Span of the nearest enclosing named function-like declaration. The span is
/// the declaration's name node, matching the SYNTAX document identity used by
/// runtime arc resolution.
/// A `new X()` site proves a constructor call only when X is not bound by a
/// parameter, a prior local declaration, or an import at this point.
fn constructor_shadowed(node: Node<'_>, name: &str, source: &[u8]) -> bool {
    let mut root = node;
    while let Some(parent) = root.parent() {
        root = parent;
    }
    let mut cursor = root.walk();
    for item in root.named_children(&mut cursor) {
        if item.kind() != "import_statement" {
            continue;
        }
        let mut found = false;
        visit(item, &mut |n| {
            if n.kind() == "identifier" && text(n, source) == name {
                found = true;
            }
        });
        if found {
            return true;
        }
    }
    let mut current = node.parent();
    while let Some(parent) = current {
        if parent.kind() == "source_file" {
            break;
        }
        if let Some(parameters) = parent.child_by_field_name("parameters") {
            let mut pcursor = parameters.walk();
            for parameter in parameters.named_children(&mut pcursor) {
                let binding = parameter
                    .child_by_field_name("name")
                    .filter(|n| n.kind() == "identifier")
                    .or_else(|| (parameter.kind() == "identifier").then_some(parameter));
                let Some(binding) = binding else { continue };
                let mut shadowed = false;
                visit(binding, &mut |n| {
                    if n.kind() == "identifier" && text(n, source) == name {
                        shadowed = true;
                    }
                });
                if shadowed {
                    return true;
                }
            }
        }
        let mut ccursor = parent.walk();
        for child in parent.named_children(&mut ccursor) {
            if !matches!(child.kind(), "lexical_declaration" | "variable_declaration") {
                continue;
            }
            let mut dcursor = child.walk();
            for declarator in child.named_children(&mut dcursor) {
                if declarator.kind() != "variable_declarator"
                    || declarator.start_byte() >= node.start_byte()
                {
                    continue;
                }
                if let Some(id) = declarator.child_by_field_name("name") {
                    let mut shadowed = false;
                    visit(id, &mut |n| {
                        if n.kind() == "identifier" && text(n, source) == name {
                            shadowed = true;
                        }
                    });
                    if shadowed {
                        return true;
                    }
                }
            }
        }
        current = parent.parent();
    }
    false
}

fn enclosing_named_function_span(mut node: Node<'_>) -> Option<Span> {
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "function_declaration" | "method_definition" | "generator_function_declaration" => {
                return parent.child_by_field_name("name").map(Span::from);
            }
            _ => node = parent,
        }
    }
    None
}

fn type_reference_imports(root: Node<'_>, source: &[u8]) -> BTreeMap<String, String> {
    let mut imports = BTreeMap::<String, Vec<String>>::new();
    let mut cursor = root.walk();
    for item in root.named_children(&mut cursor) {
        if item.kind() != "import_statement" {
            continue;
        }
        let Some(module) = item
            .child_by_field_name("source")
            .and_then(|node| string_literal(node, source))
        else {
            continue;
        };
        visit(item, &mut |node| {
            if node.kind() != "import_specifier" {
                return;
            }
            let Some(local) = node
                .child_by_field_name("alias")
                .or_else(|| node.child_by_field_name("name"))
            else {
                return;
            };
            imports
                .entry(text(local, source))
                .or_default()
                .push(module.clone());
        });
    }

    let mut shadows = BTreeSet::new();
    visit(root, &mut |node| {
        if matches!(
            node.kind(),
            "class_declaration"
                | "interface_declaration"
                | "type_alias_declaration"
                | "enum_declaration"
                | "type_parameter"
        ) && let Some(name) = node.child_by_field_name("name")
        {
            shadows.insert(text(name, source));
        }
    });
    imports
        .into_iter()
        .filter_map(|(local, modules)| {
            (!shadows.contains(&local) && modules.len() == 1)
                .then(|| (local, modules.into_iter().next().unwrap()))
        })
        .collect()
}

fn string_literal(node: Node<'_>, source: &[u8]) -> Option<String> {
    let value = text(node, source);
    let value = value.get(1..value.len().checked_sub(1)?)?;
    (!value.is_empty() && !value.contains(['\\', '?', '#'])).then(|| value.to_owned())
}

// Two file passes: collect lexical environments (including declarations after a
// call), then classify. Lookup walks scope parents, never the AST/file. Captures
// Parameter initializers and anonymous captures deliberately receive no lexical
// call proof. A named function/arrow may capture a stable outer const arrow:
// both caller and target then have exact syntax identity.
#[derive(Clone, Copy)]
struct Binding {
    target: Option<Span>,
    initialized: usize,
    syntax_function: bool,
    #[cfg(feature = "experimental-javascript")]
    identity: Option<Span>,
}
#[derive(Default)]
struct LexicalScope {
    parent: Option<usize>,
    function: usize,
    owner: Option<Span>,
    import_owner: Option<Span>,
    bindings: BTreeMap<String, Binding>,
}
struct CallScope {
    scope: usize,
    unsupported: bool,
}
pub(crate) struct LexicalContext {
    import_proof: bool,
    javascript: bool,
    scopes: Vec<LexicalScope>,
    calls: BTreeMap<usize, CallScope>,
    writes: Vec<(usize, String)>,
    import_aliases: BTreeSet<(usize, String)>,
    has_error: bool,
    #[cfg(feature = "experimental-javascript")]
    identifiers: BTreeMap<usize, CallScope>,
}
enum CallBinding {
    Syntax,
    Exact(Provenance),
    Gap,
}

fn const_arrow<'t>(node: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
    if node.kind() != "variable_declarator" {
        return None;
    }
    let parent = node.parent()?;
    if parent.kind() != "lexical_declaration" || parent.child(0)?.utf8_text(source).ok()? != "const"
    {
        return None;
    }
    let name = node.child_by_field_name("name")?;
    let value = node.child_by_field_name("value")?;
    (name.kind() == "identifier" && value.kind() == "arrow_function").then_some(value)
}
fn function_boundary(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "generator_function"
            | "arrow_function"
            | "method_definition"
    )
}
// Only binding positions: property keys, annotations and default RHS expressions
// are not bindings. Selector/index assignment bases are not direct writes.
fn binding_names(root: Node<'_>, source: &[u8], out: &mut Vec<String>) {
    // Iterative descent (order preserved): patterns can nest arbitrarily deep.
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => out.push(text(node, source)),
            "assignment_pattern" | "object_assignment_pattern" => {
                if let Some(left) = node.child_by_field_name("left") {
                    stack.push(left);
                }
            }
            "pair_pattern" => {
                if let Some(value) = node.child_by_field_name("value") {
                    stack.push(value);
                }
            }
            "required_parameter" | "optional_parameter" => {
                if let Some(pattern) = node
                    .child_by_field_name("pattern")
                    .or_else(|| node.child_by_field_name("name"))
                {
                    stack.push(pattern);
                }
            }
            "object_pattern" | "array_pattern" | "rest_pattern" | "formal_parameters" => {
                let mut cursor = node.walk();
                let children: Vec<_> = node.named_children(&mut cursor).collect();
                for child in children.into_iter().rev() {
                    stack.push(child);
                }
            }
            _ => {}
        }
    }
}
impl LexicalContext {
    fn new(root: Node<'_>, source: &[u8]) -> Self {
        Self::with_import_proof(root, source, false)
    }
    fn with_import_proof(root: Node<'_>, source: &[u8], import_proof: bool) -> Self {
        Self::with_policy(root, source, import_proof, false)
    }
    #[cfg(feature = "experimental-javascript")]
    pub(crate) fn for_javascript(root: Node<'_>, source: &[u8]) -> Self {
        Self::with_policy(root, source, false, true)
    }
    fn with_policy(root: Node<'_>, source: &[u8], import_proof: bool, javascript: bool) -> Self {
        let mut context = Self {
            import_proof,
            javascript,
            scopes: vec![LexicalScope::default()],
            calls: BTreeMap::new(),
            writes: Vec::new(),
            import_aliases: BTreeSet::new(),
            has_error: root.has_error(),
            #[cfg(feature = "experimental-javascript")]
            identifiers: BTreeMap::new(),
        };
        context.collect(root, source, 0, false);
        for (scope, name) in context.writes.clone() {
            if let Some(owner) = context.binding_scope(scope, &name)
                && let Some(binding) = context.scopes[owner].bindings.get_mut(&name)
            {
                binding.target = None;
                binding.syntax_function = false;
                #[cfg(feature = "experimental-javascript")]
                {
                    binding.identity = None;
                }
            }
        }
        context
    }
    fn bind(&mut self, scope: usize, name: String, binding: Binding) {
        self.scopes[scope]
            .bindings
            .entry(name)
            .and_modify(|old| {
                // Duplicate declarations/parameters cannot establish unique identity.
                old.target = None;
                old.syntax_function = false;
                #[cfg(feature = "experimental-javascript")]
                {
                    old.identity = None;
                }
            })
            .or_insert(binding);
    }
    fn block_pattern(&mut self, scope: usize, pattern: Node<'_>, source: &[u8]) {
        let mut names = Vec::new();
        binding_names(pattern, source, &mut names);
        for name in names {
            self.bind(
                scope,
                name,
                Binding {
                    target: None,
                    initialized: if self.javascript && has_ancestor(pattern, "import_statement") {
                        0
                    } else {
                        usize::MAX
                    },
                    syntax_function: false,
                    #[cfg(feature = "experimental-javascript")]
                    identity: Some(Span::from(pattern)),
                },
            );
        }
    }
    fn collect(&mut self, node: Node<'_>, source: &[u8], scope: usize, unsupported: bool) {
        self.collect_depth(node, source, scope, unsupported, 0);
    }

    fn collect_depth(
        &mut self,
        node: Node<'_>,
        source: &[u8],
        mut scope: usize,
        unsupported: bool,
        depth: usize,
    ) {
        if depth > 512 {
            return; // unresolved subtree: bindings stay gaps, never overflow
        }
        if node.kind() == "import_statement" {
            if self.import_proof {
                return;
            }
            let mut cursor = node.walk();
            let module = node.child_by_field_name("source").or_else(|| {
                node.named_children(&mut cursor)
                    .find(|child| child.kind() == "import_require_clause")
                    .and_then(|clause| clause.child_by_field_name("source"))
            });
            if !self.javascript
                && module.is_some_and(|module| {
                    let specifier = text(module, source);
                    let specifier = specifier.trim_matches(['\'', '"']);
                    specifier.starts_with("./") || specifier.starts_with("../")
                })
            {
                // Preserve legacy relative-import recall. This is not module/
                // export identity proof; exact relative resolution is separate.
                // Skip binding collection only; classify still emits the import.
                return;
            }
        }
        // Non-relative imports establish local identity, not a repository target.
        // Until module/export identity is proven, block syntax fallback for the
        // local binding only (never the exported name of an aliased specifier).
        match node.kind() {
            "import_specifier" => {
                if let Some(local) = node
                    .child_by_field_name("alias")
                    .or_else(|| node.child_by_field_name("name"))
                {
                    self.block_pattern(scope, local, source);
                }
            }
            "import_clause" | "namespace_import" | "import_require_clause" => {
                let mut cursor = node.walk();
                for local in node.named_children(&mut cursor) {
                    if local.kind() == "identifier" {
                        self.block_pattern(scope, local, source);
                    }
                }
            }
            _ => {}
        }
        if matches!(
            node.kind(),
            "function_declaration"
                | "generator_function_declaration"
                | "class_declaration"
                | "enum_declaration"
        ) && let Some(name) = node.child_by_field_name("name")
        {
            self.bind(
                scope,
                text(name, source),
                Binding {
                    target: (self.javascript && node.kind() == "function_declaration")
                        .then(|| Span::from(name)),
                    initialized: 0,
                    syntax_function: !self.javascript && node.kind() == "function_declaration",
                    #[cfg(feature = "experimental-javascript")]
                    identity: Some(Span::from(name)),
                },
            );
        }
        // Function parameters and the immediate body share declaration identity:
        // a same-name body const is an invalid collision, not a fresh proof.
        let function_body =
            node.kind() == "statement_block" && node.parent().is_some_and(function_boundary);
        // A class definition is not its enclosing callable's execution body.
        // Keep a distinct environment for its inner name and deferred fields;
        // methods create their own callable environments below as before.
        let class_boundary = matches!(node.kind(), "class" | "class_declaration");
        if function_boundary(node)
            || class_boundary
            || (!function_body
                && matches!(
                    node.kind(),
                    "statement_block"
                        | "for_statement"
                        | "for_in_statement"
                        | "switch_body"
                        | "catch_clause"
                        | "class_body"
                ))
        {
            let function = if function_boundary(node) || class_boundary {
                self.scopes.len()
            } else {
                self.scopes[scope].function
            };
            #[cfg(feature = "experimental-javascript")]
            let javascript_owner = (self.javascript && function_boundary(node))
                .then(|| crate::javascript::callable_name(node, source).map(Span::from))
                .flatten();
            #[cfg(not(feature = "experimental-javascript"))]
            let javascript_owner: Option<Span> = None;
            let owner = if class_boundary {
                None
            } else if javascript_owner.is_some() {
                javascript_owner
            } else if function_boundary(node) {
                match node.kind() {
                    "function_declaration" | "method_definition" => {
                        node.child_by_field_name("name").map(Span::from)
                    }
                    "arrow_function" => node
                        .parent()
                        .filter(|p| const_arrow(*p, source).is_some())
                        .and_then(|p| p.child_by_field_name("name"))
                        .map(Span::from),
                    _ => None,
                }
            } else {
                self.scopes[scope].owner
            };
            // Group an exact imported call in an inline arrow by its enclosing
            // named function. Its own scope still decides shadowing and writes.
            let import_owner = if !self.import_proof || class_boundary {
                None
            } else if !function_boundary(node)
                || (node.kind() == "arrow_function"
                    && node.parent().is_some_and(|args| {
                        args.kind() == "arguments"
                            && args
                                .parent()
                                .is_some_and(|call| call.kind() == "call_expression")
                    }))
            {
                owner.or(self.scopes[scope].import_owner)
            } else {
                owner
            };
            let parent = scope;
            scope = self.scopes.len();
            self.scopes.push(LexicalScope {
                parent: Some(parent),
                function,
                owner,
                import_owner,
                bindings: BTreeMap::new(),
            });
        }
        if class_boundary && let Some(name) = node.child_by_field_name("name") {
            self.block_pattern(scope, name, source);
        }
        if function_boundary(node) {
            if let Some(params) = node
                .child_by_field_name("parameters")
                .or_else(|| node.child_by_field_name("parameter"))
            {
                self.block_pattern(scope, params, source);
            }
            if matches!(node.kind(), "function_expression" | "generator_function")
                && let Some(name) = node.child_by_field_name("name")
            {
                self.block_pattern(scope, name, source);
            }
        }
        if node.kind() == "import_alias" {
            let mut cursor = node.walk();
            if let Some(name) = node
                .named_children(&mut cursor)
                .find(|n| n.kind() == "identifier")
            {
                self.import_aliases.insert((scope, text(name, source)));
                self.block_pattern(scope, name, source);
            }
        }
        if node.kind() == "catch_clause"
            && let Some(param) = node.child_by_field_name("parameter")
        {
            self.block_pattern(scope, param, source);
        }
        if node.kind() == "for_in_statement"
            && let Some(left) = node.child_by_field_name("left")
        {
            // No declaration keyword means assignment to an existing binding,
            // including destructuring; it must not create a loop-local shadow.
            if let Some(kind) = node.child_by_field_name("kind") {
                self.block_pattern(scope, left, source);
                if kind.utf8_text(source).ok() == Some("var") {
                    self.block_pattern(self.scopes[scope].function, left, source);
                }
            } else {
                let mut names = Vec::new();
                binding_names(left, source, &mut names);
                self.writes
                    .extend(names.into_iter().map(|name| (scope, name)));
            }
        }
        if node.kind() == "variable_declarator"
            && let Some(name) = node.child_by_field_name("name")
        {
            let scope = if node
                .parent()
                .is_some_and(|p| p.kind() == "variable_declaration")
            {
                self.scopes[scope].function
            } else {
                scope
            };
            let javascript_callable = self.javascript
                && name.kind() == "identifier"
                && node.child_by_field_name("value").is_some_and(|value| {
                    matches!(value.kind(), "function_expression" | "arrow_function")
                });
            if const_arrow(node, source).is_some() || javascript_callable {
                self.bind(
                    scope,
                    text(name, source),
                    Binding {
                        target: Some(Span::from(name)),
                        initialized: node.end_byte(),
                        syntax_function: false,
                        #[cfg(feature = "experimental-javascript")]
                        identity: Some(Span::from(name)),
                    },
                );
            } else {
                self.block_pattern(scope, name, source);
                if self.javascript
                    && name.kind() == "identifier"
                    && let Some(binding) = self.scopes[scope].bindings.get_mut(&text(name, source))
                {
                    binding.initialized = node.end_byte();
                }
            }
        }
        if matches!(
            node.kind(),
            "assignment_expression" | "augmented_assignment_expression" | "update_expression"
        ) && let Some(left) = node
            .child_by_field_name("left")
            .or_else(|| node.child_by_field_name("argument"))
        {
            let mut names = Vec::new();
            binding_names(left, source, &mut names);
            self.writes
                .extend(names.into_iter().map(|name| (scope, name)));
        }
        // Class fields/static initializers need execution-context proof beyond
        // this slice. Do not attribute them (or nested bodies) to an outer owner.
        // Lexical source order also does not prove switch-case execution order.
        let unsupported = unsupported
            || matches!(
                node.kind(),
                "with_statement" | "switch_body" | "public_field_definition" | "class_static_block"
            );
        if node.kind() == "call_expression" {
            self.calls
                .insert(node.id(), CallScope { scope, unsupported });
        }
        #[cfg(feature = "experimental-javascript")]
        if self.javascript && node.kind() == "identifier" {
            self.identifiers
                .insert(node.id(), CallScope { scope, unsupported });
        }
        let params = if function_boundary(node) {
            node.child_by_field_name("parameters")
                .or_else(|| node.child_by_field_name("parameter"))
                .map(|p| p.id())
        } else {
            None
        };
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            self.collect_depth(
                child,
                source,
                scope,
                unsupported || params == Some(child.id()),
                depth + 1,
            );
        }
    }
    fn binding_scope(&self, mut scope: usize, name: &str) -> Option<usize> {
        loop {
            if self.scopes[scope].bindings.contains_key(name) {
                return Some(scope);
            }
            scope = self.scopes[scope].parent?;
        }
    }
    /// JavaScript uses exact lexical identity even for ordinary functions;
    /// this deliberately bypasses TypeScript's legacy name-based syntax path.
    #[cfg(feature = "experimental-javascript")]
    pub(crate) fn javascript_binding(
        &self,
        node: Node<'_>,
        source: &[u8],
    ) -> Option<(Span, Option<Span>, Option<Span>)> {
        self.javascript_identity(node, source, true)
    }
    #[cfg(feature = "experimental-javascript")]
    pub(crate) fn javascript_declaration(&self, node: Node<'_>, source: &[u8]) -> Option<Span> {
        self.javascript_identity(node, source, false)
            .and_then(|(_, _, target)| target)
    }
    #[cfg(feature = "experimental-javascript")]
    fn javascript_identity(
        &self,
        node: Node<'_>,
        source: &[u8],
        initialized: bool,
    ) -> Option<(Span, Option<Span>, Option<Span>)> {
        let site = self.identifiers.get(&node.id())?;
        let scope = &self.scopes[site.scope];
        if self.has_error || site.unsupported || (scope.function != 0 && scope.owner.is_none()) {
            return None;
        }
        let owner = self.binding_scope(site.scope, &text(node, source))?;
        let binding = &self.scopes[owner].bindings[&text(node, source)];
        if initialized && node.start_byte() < binding.initialized {
            return None;
        }
        Some((binding.identity?, scope.owner, binding.target))
    }
    #[cfg(feature = "experimental-javascript")]
    pub(crate) fn javascript_unbound(&self, node: Node<'_>, source: &[u8]) -> bool {
        self.identifiers.get(&node.id()).is_some_and(|site| {
            !self.has_error
                && !site.unsupported
                && self
                    .binding_scope(site.scope, &text(node, source))
                    .is_none()
                && !self
                    .writes
                    .iter()
                    .any(|(_, name)| name == &text(node, source))
        })
    }
    fn resolve_call(&self, call: Node<'_>, function: Node<'_>, source: &[u8]) -> CallBinding {
        let Some(site) = self.calls.get(&call.id()) else {
            return CallBinding::Gap;
        };
        let scope = &self.scopes[site.scope];
        if site.unsupported || (scope.function != 0 && scope.owner.is_none()) {
            return CallBinding::Gap;
        }
        let name = text(function, source);
        let Some(binding_scope) = self.binding_scope(site.scope, &name) else {
            return CallBinding::Syntax;
        };
        let binding = &self.scopes[binding_scope].bindings[&name];
        if binding.syntax_function {
            return CallBinding::Syntax;
        }
        if self.has_error || call.start_byte() < binding.initialized {
            return CallBinding::Gap;
        }
        match (binding.target, scope.owner) {
            (Some(target), Some(caller)) => {
                CallBinding::Exact(Provenance::TsLexical { target, caller })
            }
            _ => CallBinding::Gap,
        }
    }
}
