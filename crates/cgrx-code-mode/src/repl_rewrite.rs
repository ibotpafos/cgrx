//! Deterministic top-level JavaScript REPL rewriter powered by Tree-sitter.
//!
//! Transforms a user JS snippet into an async executor that:
//! - preserves top-level `const`/`let`/`var`/`function`/`class` bindings across turns on `globalThis`,
//! - supports destructuring, re-declarations across turns, loop mutations, and early `return`,
//! - implicitly returns the final top-level `expression_statement` when no explicit `return` is there.

use std::cell::RefCell;
use std::collections::BTreeSet;
use tree_sitter::{Node, Parser};

thread_local! {
    static JS_PARSER: RefCell<Option<Parser>> = const { RefCell::new(None) };
}

const RESERVED_IDENTIFIERS: &[&str] = &[
    "cgrx",
    "api",
    "input",
    "console",
    "globalThis",
    "undefined",
    "NaN",
    "Infinity",
    "__cgrx_bridge",
    "__cgrx_log",
];

#[derive(Debug, Clone)]
pub struct RewrittenProgram {
    pub source: String,
    #[cfg(test)]
    pub declared_vars: Vec<String>,
}

/// Rewrite a REPL code block into an async function expression `(async (input) => { ... })`.
pub fn rewrite_repl_code(code: &str) -> Result<RewrittenProgram, String> {
    // Wrap inside an async function so top-level `await` and `return` always parse cleanly.
    let wrapped = format!("async function __repl__() {{\n{code}\n}}");
    let tree = JS_PARSER.with(|cell| -> Result<Option<tree_sitter::Tree>, String> {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let mut parser = Parser::new();
            parser
                .set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into())
                .map_err(|e| format!("failed to load JS/TS parser: {e}"))?;
            *slot = Some(parser);
        }
        Ok(slot.as_mut().unwrap().parse(&wrapped, None))
    })?;
    let Some(tree) = tree else {
        return Ok(fallback_wrap(code));
    };
    let root = tree.root_node();
    if root.has_error() {
        // Let QuickJS produce the exact runtime/syntax error message.
        return Ok(fallback_wrap(code));
    }
    let Some(body_node) = root
        .child(0)
        .and_then(|func| func.child_by_field_name("body"))
    else {
        return Ok(fallback_wrap(code));
    };

    let mut cursor = body_node.walk();
    let children: Vec<Node<'_>> = body_node
        .children(&mut cursor)
        .filter(|n| !n.is_extra() && !matches!(n.kind(), "comment" | ";" | "{" | "}"))
        .collect();
    let code = wrapped.as_str();

    if children.is_empty() {
        return Ok(RewrittenProgram {
            source: "(async (input) => { \"use strict\"; return undefined; })".to_owned(),
            #[cfg(test)]
            declared_vars: Vec::new(),
        });
    }

    let mut hoisted_vars: Vec<String> = Vec::new();
    let mut hoisted_set: BTreeSet<String> = BTreeSet::new();
    let mut fn_vars: Vec<String> = Vec::new();
    let mut fn_set: BTreeSet<String> = BTreeSet::new();
    let mut sync_groups: Vec<(usize, Vec<String>)> = Vec::new();
    let mut body_parts: Vec<String> = Vec::new();

    let last_idx = children.len() - 1;
    for (idx, node) in children.iter().enumerate() {
        let is_last = idx == last_idx;
        let text = &code[node.byte_range()];
        match node.kind() {
            "lexical_declaration" | "variable_declaration" => {
                let mut stmt_names = Vec::new();
                let mut assignments = Vec::new();
                let mut decl_cursor = node.walk();
                for child in node.children(&mut decl_cursor) {
                    if child.kind() != "variable_declarator" {
                        continue;
                    }
                    let Some(name_node) = child.child_by_field_name("name") else {
                        continue;
                    };
                    let mut bound = Vec::new();
                    collect_pattern_identifiers(name_node, code, &mut bound);
                    for ident in &bound {
                        if RESERVED_IDENTIFIERS.contains(&ident.as_str()) {
                            return Err(format!(
                                "cannot redeclare reserved REPL binding '{ident}'"
                            ));
                        }
                        if hoisted_set.insert(ident.clone()) {
                            hoisted_vars.push(ident.clone());
                        }
                        stmt_names.push(ident.clone());
                    }
                    let pattern_src = &code[name_node.byte_range()];
                    if let Some(value_node) = child.child_by_field_name("value") {
                        let value_src = &code[value_node.byte_range()];
                        if name_node.kind() == "identifier" {
                            assignments.push(format!("{pattern_src} = ({value_src});"));
                        } else {
                            assignments.push(format!("({pattern_src} = ({value_src}));"));
                        }
                    } else if name_node.kind() == "identifier" {
                        assignments.push(format!("{pattern_src} = undefined;"));
                    }
                }
                if stmt_names.is_empty() {
                    body_parts.push(text.to_owned());
                } else {
                    let group_id = sync_groups.len();
                    sync_groups.push((group_id, stmt_names));
                    body_parts.push(format!("{} __s{group_id} = 1;", assignments.join(" ")));
                }
            }
            "function_declaration" | "generator_function_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let ident = code[name_node.byte_range()].to_owned();
                    if RESERVED_IDENTIFIERS.contains(&ident.as_str()) {
                        return Err(format!("cannot redeclare reserved REPL binding '{ident}'"));
                    }
                    if fn_set.insert(ident.clone()) {
                        fn_vars.push(ident.clone());
                    }
                    let group_id = sync_groups.len();
                    sync_groups.push((group_id, vec![ident]));
                    body_parts.push(format!("{text}\n__s{group_id} = 1;"));
                } else {
                    body_parts.push(text.to_owned());
                }
            }
            "class_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let ident = code[name_node.byte_range()].to_owned();
                    if RESERVED_IDENTIFIERS.contains(&ident.as_str()) {
                        return Err(format!("cannot redeclare reserved REPL binding '{ident}'"));
                    }
                    if hoisted_set.insert(ident.clone()) {
                        hoisted_vars.push(ident.clone());
                    }
                    let group_id = sync_groups.len();
                    sync_groups.push((group_id, vec![ident.clone()]));
                    body_parts.push(format!("{ident} = ({text}); __s{group_id} = 1;"));
                } else {
                    body_parts.push(text.to_owned());
                }
            }
            "expression_statement" if is_last => {
                let expr = text.trim().trim_end_matches(';').trim();
                body_parts.push(format!("return ({expr});"));
            }
            _ => {
                body_parts.push(text.to_owned());
            }
        }
    }

    // Do not also emit `var foo = globalThis.foo` if a top-level `function foo()` is declared.
    hoisted_vars.retain(|name| !fn_set.contains(name));

    let mut out = String::from("(async (input) => {\n\"use strict\";\n");
    if !hoisted_vars.is_empty() {
        let init: Vec<String> = hoisted_vars
            .iter()
            .map(|name| format!("{name} = globalThis.{name}"))
            .collect();
        out.push_str("var ");
        out.push_str(&init.join(", "));
        out.push_str(";\n");
    }
    if !sync_groups.is_empty() {
        let flags: Vec<String> = (0..sync_groups.len())
            .map(|i| format!("__s{i} = 0"))
            .collect();
        out.push_str("var ");
        out.push_str(&flags.join(", "));
        out.push_str(";\n");
    }
    out.push_str("try {\n");
    for part in body_parts {
        out.push_str(&part);
        out.push('\n');
    }
    out.push_str("} finally {\n");
    for (group_id, names) in &sync_groups {
        out.push_str(&format!("if (__s{group_id}) {{ "));
        for name in names {
            out.push_str(&format!("globalThis.{name} = {name}; "));
        }
        out.push_str("}\n");
    }
    out.push_str("}\n})");

    #[cfg(test)]
    let declared_vars = {
        let mut vars = hoisted_vars;
        for name in fn_vars {
            if !vars.contains(&name) {
                vars.push(name);
            }
        }
        vars
    };

    Ok(RewrittenProgram {
        source: out,
        #[cfg(test)]
        declared_vars,
    })
}

fn fallback_wrap(code: &str) -> RewrittenProgram {
    RewrittenProgram {
        source: format!("(async (input) => {{\n\"use strict\";\n{code}\n}})"),
        #[cfg(test)]
        declared_vars: Vec::new(),
    }
}

fn collect_pattern_identifiers(node: Node<'_>, code: &str, out: &mut Vec<String>) {
    match node.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => {
            let name = code[node.byte_range()].to_owned();
            if !out.contains(&name) {
                out.push(name);
            }
        }
        "pair_pattern" => {
            if let Some(value) = node.child_by_field_name("value") {
                collect_pattern_identifiers(value, code, out);
            }
        }
        "assignment_pattern" | "object_assignment_pattern" => {
            if let Some(left) = node.child_by_field_name("left") {
                collect_pattern_identifiers(left, code, out);
            }
        }
        "rest_pattern" | "object_pattern" | "array_pattern" => {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                collect_pattern_identifiers(child, code, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_const_and_implicit_return() {
        let res = rewrite_repl_code("const x = 1 + 2;\nx * 10").unwrap();
        assert_eq!(res.declared_vars, vec!["x"]);
        assert!(res.source.contains("var x = globalThis.x;"));
        assert!(res.source.contains("x = (1 + 2); __s0 = 1;"));
        assert!(res.source.contains("return (x * 10);"));
        assert!(res.source.contains("if (__s0) { globalThis.x = x; }"));
    }

    #[test]
    fn rewrites_destructuring_and_rest() {
        let res = rewrite_repl_code(
            "const { matches: [first, ...rest] = [], total = 0 } = await cgrx.search_graph({ query: 'foo' });\n({ first, total })",
        )
        .unwrap();
        assert_eq!(res.declared_vars, vec!["first", "rest", "total"]);
        assert!(res.source.contains("globalThis.first = first;"));
        assert!(res.source.contains("globalThis.rest = rest;"));
        assert!(res.source.contains("globalThis.total = total;"));
        assert!(res.source.contains("return (({ first, total }));"));
    }

    #[test]
    fn preserves_explicit_return() {
        let res = rewrite_repl_code("return await cgrx.status({ brief: true });").unwrap();
        assert!(res.declared_vars.is_empty());
        assert!(
            res.source
                .contains("return await cgrx.status({ brief: true });")
        );
    }

    #[test]
    fn rejects_reserved_binding_shadowing() {
        let err = rewrite_repl_code("const cgrx = 123;").unwrap_err();
        assert!(err.contains("reserved"));
    }

    #[test]
    fn handles_function_and_class_declarations() {
        let res =
            rewrite_repl_code("function add(a, b) { return a + b; }\nclass Box {}\nadd(2, 3)")
                .unwrap();
        assert_eq!(res.declared_vars, vec!["Box", "add"]);
        assert!(res.source.contains("globalThis.add = add;"));
        assert!(res.source.contains("globalThis.Box = Box;"));
    }
}
