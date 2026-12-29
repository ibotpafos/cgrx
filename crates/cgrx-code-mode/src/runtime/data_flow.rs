use serde_json::{Value, json};
use tree_sitter::{Node, Parser};

pub(super) fn parse(source: String) -> String {
    parse_function(&source).unwrap_or(Value::Null).to_string()
}

fn children(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|child| !child.is_extra())
        .collect::<Vec<_>>()
        .into_iter()
}

fn parse_function(source: &str) -> Option<Value> {
    if source.len() > 8192 {
        return None;
    }
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
        .ok()?;
    let tree = parser.parse(source, None)?;
    let root = tree.root_node();
    let mut declarations = children(root);
    let mut function = declarations.next()?;
    if root.has_error() || declarations.next().is_some() {
        return None;
    }
    if function.kind() == "export_statement" {
        function = function.child_by_field_name("declaration")?;
    }
    if function.kind() != "function_declaration" {
        return None;
    }
    let parameters = function.child_by_field_name("parameters")?;
    let mut bindings = std::collections::BTreeSet::new();
    let mut params = Vec::new();
    for parameter in children(parameters) {
        let pattern = parameter.child_by_field_name("pattern")?;
        if parameter.kind() != "required_parameter"
            || parameter.child_by_field_name("value").is_some()
        {
            return None;
        }
        let name = identifier_text(pattern, source)?;
        if !bindings.insert(name) || name == "this" || params.len() == 16 {
            return None;
        }
        params.push(name);
    }

    let body = function.child_by_field_name("body")?;
    // shortcut: complex declarations can shadow calls or tracked bindings, upgrade with lexical binding analysis.
    let statements = if has_unsupported_bindings(body, source, 0) {
        vec![unsupported(body)]
    } else {
        block(body, source, 0)
    };
    Some(json!({"params":params,"async":has_token(function, "async"),"statements":statements}))
}

fn has_unsupported_bindings(node: Node<'_>, source: &str, depth: usize) -> bool {
    if depth == 32 {
        return true;
    }
    match node.kind() {
        "variable_declaration"
        | "function_declaration"
        | "generator_function_declaration"
        | "class_declaration"
        | "abstract_class_declaration"
        | "enum_declaration"
        | "internal_module"
        | "import_alias" => return true,
        "variable_declarator"
            if node
                .child_by_field_name("name")
                .and_then(|name| identifier_text(name, source))
                .is_none() =>
        {
            return true;
        }
        _ => {}
    }
    children(node).any(|child| has_unsupported_bindings(child, source, depth + 1))
}

fn span(node: Node<'_>) -> Value {
    json!({"start":node.start_byte(),"end":node.end_byte()})
}

fn unsupported(node: Node<'_>) -> Value {
    json!({"kind":"unsupported","span":span(node)})
}

fn block(node: Node<'_>, source: &str, depth: usize) -> Vec<Value> {
    let nodes = if matches!(node.kind(), "statement_block" | "else_clause") {
        children(node).collect::<Vec<_>>()
    } else {
        vec![node]
    };
    nodes
        .into_iter()
        .map(|node| {
            let mut statement = statement(node, source, depth).unwrap_or_else(|| unsupported(node));
            statement["span"] = span(node);
            statement
        })
        .collect()
}

fn statement(node: Node<'_>, source: &str, depth: usize) -> Option<Value> {
    if depth == 8 {
        return None;
    }
    let field = |name| node.child_by_field_name(name);
    let branch = |node| block(node, source, depth + 1);
    let expr = |node| expression(node, source, 0);
    match node.kind() {
        "lexical_declaration" => {
            // Reserve every name in the block, even when its initializer is unsupported.
            let locals = children(node)
                .map(|local| {
                    let name = identifier_text(local.child_by_field_name("name")?, source)?;
                    let value = has_token(node, "const")
                        .then(|| expr(local.child_by_field_name("value")?))
                        .flatten();
                    Some(json!({"name":name,"value":value}))
                })
                .collect::<Option<Vec<_>>>()?;
            Some(json!({"kind":"locals","locals":locals}))
        }
        "return_statement" => {
            let value = children(node)
                .next()
                .map(|value| expr(value).ok_or(()))
                .transpose()
                .ok()?;
            Some(json!({"kind":"return","value":value}))
        }
        "expression_statement" => {
            Some(json!({"kind":"expression","value":expr(children(node).next()?)?}))
        }
        "statement_block" => Some(json!({"kind":"block","body":branch(node)})),
        "if_statement" => Some(json!({
            "kind":"if","value":expr(field("condition")?)?,
            "body":branch(field("consequence")?),
            "otherwise":field("alternative").map(branch).unwrap_or_default()
        })),
        "while_statement" => Some(json!({
            "kind":"while","value":expr(field("condition")?)?,"body":branch(field("body")?)
        })),
        "empty_statement" => Some(json!({"kind":"block","body":[]})),
        _ => None,
    }
}

fn has_token(node: Node<'_>, token: &str) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .any(|child| child.kind() == token)
}

fn identifier_text<'a>(node: Node<'_>, source: &'a str) -> Option<&'a str> {
    let name = node.utf8_text(source.as_bytes()).ok()?;
    (node.kind() == "identifier" && !name.contains('\\')).then_some(name)
}

fn expression(node: Node<'_>, source: &str, depth: usize) -> Option<Value> {
    if depth == 8 {
        return None;
    }
    let span = span(node);
    match node.kind() {
        "identifier" => Some(json!({"read":identifier_text(node, source)?,"span":span})),
        "parenthesized_expression" => expression(children(node).next()?, source, depth + 1),
        "true" | "false" | "null" => Some(json!({
            "literal":true,"truth":node.kind() == "true","span":span
        })),
        "number" | "string" => Some(json!({"literal":true,"span":span})),
        "await_expression" => Some(
            json!({"awaited":expression(children(node).next()?, source, depth + 1)?,"span":span}),
        ),
        "unary_expression" if has_token(node, "!") => Some(json!({
            "test":expression(node.child_by_field_name("argument")?, source, depth + 1)?,"span":span
        })),
        "call_expression" => {
            let function = node.child_by_field_name("function")?;
            if has_token(node, "?.") || node.child_by_field_name("optional_chain").is_some() {
                return None;
            }
            let name = identifier_text(function, source)?;
            if name == "eval" {
                return None;
            }
            let arguments = node.child_by_field_name("arguments")?;
            let args = children(arguments)
                .take(17)
                .map(|child| expression(child, source, depth + 1))
                .collect::<Option<Vec<_>>>()?;
            if args.len() > 16 {
                return None;
            }
            Some(json!({"call":name,"args":args,"span":span}))
        }
        _ => None,
    }
}
