use super::{EditError, Result};
use serde::Deserialize;
use std::{
    ops::ControlFlow,
    path::Path,
    time::{Duration, Instant},
};
use tree_sitter::{Node, Parser, Tree};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub path: String,
    start_byte: usize,
    end_byte: usize,
    node_kind: String,
    operation: Operation,
    replacement: Option<String>,
    name: Option<String>,
    return_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    ReplaceNode,
    Extract,
}

#[derive(serde::Serialize)]
pub(super) struct Change {
    start_byte: usize,
    end_byte: usize,
    replacement: String,
}

pub(super) fn plan(request: &Request, source: &str) -> Result<(Vec<Change>, String)> {
    let path = Path::new(&request.path);
    let extension = path
        .extension()
        .and_then(|part| part.to_str())
        .unwrap_or("");
    if !matches!(extension, "rs" | "swift" | "py" | "go" | "ts" | "tsx") {
        return Err(EditError::invalid(
            "supported file extensions are rs, swift, py, go, ts, tsx",
        ));
    }
    let pack = cgrx_languages::pack_for_path(path)
        .ok_or_else(|| EditError::invalid("language grammar unavailable"))?;
    let mut parser = Parser::new();
    parser
        .set_language(&pack.language_for_path(path))
        .map_err(|error| EditError::invalid(error.to_string()))?;
    let tree = parse(&mut parser, source)?;
    let start = request.start_byte;
    let end = request.end_byte;
    let text = source
        .get(start..end)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| EditError::invalid("expected a nonempty UTF-8 byte range"))?;
    let node = exact_node(&tree, start, end, &request.node_kind).ok_or_else(|| {
        EditError::invalid("range and kind must match a complete named syntax node")
    })?;

    let (replacement, helper) = match request.operation {
        Operation::ReplaceNode => {
            if request.name.is_some() || request.return_type.is_some() {
                return Err(EditError::invalid(
                    "name and return_type are extract options",
                ));
            }
            let replacement = request
                .replacement
                .as_ref()
                .filter(|value| {
                    !value.is_empty() && value.len() <= 32 * 1024 && value.as_str() != text
                })
                .ok_or_else(|| {
                    EditError::invalid("replacement must change the node and be 1–32768 bytes")
                })?;
            (replacement.clone(), None)
        }
        Operation::Extract => extract(request, extension, source, node, text)?,
    };
    let mut updated = source.to_owned();
    updated.replace_range(start..end, &replacement);
    let mut result_start = start;
    if let Some((at, text)) = &helper {
        if *at <= start {
            updated.insert_str(*at, text);
            result_start += text.len();
        } else {
            updated.insert_str(at - (end - start) + replacement.len(), text);
        }
    }
    let after_tree = parse(&mut parser, &updated)?;
    let result_kind = match (&helper, extension, node.kind()) {
        (None, _, _) => request.node_kind.as_str(),
        (Some(_), "py", _) => "call",
        (Some(_), "tsx", "jsx_element" | "jsx_self_closing_element") => "jsx_self_closing_element",
        _ => "call_expression",
    };
    if exact_node(
        &after_tree,
        result_start,
        result_start + replacement.len(),
        result_kind,
    )
    .is_none()
    {
        return Err(EditError::invalid(
            "the edit must result in one complete syntax node of the expected kind",
        ));
    }
    let mut changes = vec![Change {
        start_byte: start,
        end_byte: end,
        replacement,
    }];
    if let Some((at, replacement)) = helper {
        changes.push(Change {
            start_byte: at,
            end_byte: at,
            replacement,
        });
        changes.sort_by_key(|change| change.start_byte);
    }
    Ok((changes, updated))
}

fn parse(parser: &mut Parser, source: &str) -> Result<Tree> {
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut progress = |_: &tree_sitter::ParseState| {
        if Instant::now() >= deadline {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let mut read = |offset, _| source.as_bytes().get(offset..).unwrap_or_default();
    let tree = parser
        .parse_with_options(
            &mut read,
            None,
            Some(tree_sitter::ParseOptions::new().progress_callback(&mut progress)),
        )
        .ok_or_else(|| EditError::invalid("syntax parse did not complete"))?;
    if tree.root_node().has_error() {
        return Err(EditError::invalid(
            "source or proposed result contains syntax errors",
        ));
    }
    Ok(tree)
}

fn exact_node<'tree>(
    tree: &'tree Tree,
    start: usize,
    end: usize,
    kind: &str,
) -> Option<Node<'tree>> {
    let mut node = tree
        .root_node()
        .named_descendant_for_byte_range(start, end)?;
    while node.start_byte() == start && node.end_byte() == end {
        if node.kind() == kind && node.is_named() && node.parent().is_some() && !node.is_extra() {
            return Some(node);
        }
        node = node.parent()?;
    }
    None
}

fn identifier(value: &str) -> bool {
    let mut chars = value.bytes();
    chars.next().is_some_and(|byte| byte.is_ascii_alphabetic())
        && chars.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn uses_name(source: &str, name: &str) -> bool {
    source
        .split(|character: char| !(character.is_alphanumeric() || matches!(character, '_' | '$')))
        .any(|word| word == name)
}

fn extract(
    request: &Request,
    extension: &str,
    source: &str,
    node: Node<'_>,
    text: &str,
) -> Result<(String, Option<(usize, String)>)> {
    let name = request
        .name
        .as_deref()
        .filter(|name| identifier(name) && !uses_name(source, name))
        .ok_or_else(|| EditError::invalid("extract needs a fresh ASCII helper name"))?;
    if request.replacement.is_some() {
        return Err(EditError::invalid("replacement is a replace_node option"));
    }
    let kind = node.kind();
    let jsx = extension == "tsx" && matches!(kind, "jsx_element" | "jsx_self_closing_element");
    if jsx {
        if !name.as_bytes()[0].is_ascii_uppercase() || !static_jsx(node, source) {
            return Err(EditError::invalid(
                "JSX extraction requires static intrinsic tags and an uppercase component name",
            ));
        }
    } else if !matches!(
        kind,
        "integer_literal"
            | "integer"
            | "float_literal"
            | "real_literal"
            | "hex_literal"
            | "oct_literal"
            | "bin_literal"
            | "float"
            | "int_literal"
            | "number"
            | "boolean_literal"
            | "true"
            | "false"
    ) {
        return Err(EditError::invalid(
            "extract supports numeric/boolean literals and static JSX",
        ));
    }
    let helper_at = if extension == "py" {
        python_helper_position(node).ok_or_else(|| {
            EditError::invalid("Python extraction requires a function body expression")
        })?
    } else {
        source.len()
    };
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let return_type = request.return_type.as_deref();
    let helper = match extension {
        "rs" | "swift" | "go" => {
            let return_type = return_type
                .filter(|value| identifier(value))
                .ok_or_else(|| {
                    EditError::invalid(
                        "extract requires a simple explicit return_type for Rust, Swift, and Go",
                    )
                })?;
            match extension {
                "rs" => format!("fn {name}() -> {return_type} {{ {text} }}"),
                "swift" => format!("func {name}() -> {return_type} {{ {text} }}"),
                _ => format!("func {name}() {return_type} {{ return {text} }}"),
            }
        }
        _ => {
            if return_type.is_some() {
                return Err(EditError::invalid(
                    "return_type is for Rust, Swift, and Go extraction",
                ));
            }
            if extension == "py" {
                format!("def {name}():{newline}    return {text}{newline}{newline}")
            } else {
                format!("function {name}() {{ return ({text}); }}")
            }
        }
    };
    let reference = if jsx {
        format!("<{name} />")
    } else {
        format!("{name}()")
    };
    let helper = if extension == "py" {
        helper
    } else {
        format!("{newline}{newline}{helper}{newline}")
    };
    Ok((reference, Some((helper_at, helper))))
}

fn python_helper_position(mut node: Node<'_>) -> Option<usize> {
    let mut inside_function_body = false;
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "function_definition" if !inside_function_body => {
                inside_function_body = parent.child_by_field_name("body") == Some(node);
                if !inside_function_body {
                    return None;
                }
            }
            "class_definition" | "decorator" if !inside_function_body => return None,
            "module" => return inside_function_body.then_some(node.start_byte()),
            _ => (),
        }
        node = parent;
    }
    None
}

fn static_jsx(root: Node<'_>, source: &str) -> bool {
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        let mut cursor = node.walk();
        match node.kind() {
            "jsx_element" => {
                let name = |field| {
                    node.child_by_field_name(field)
                        .and_then(|tag| tag.child_by_field_name("name"))
                        .map(|name| &source[name.byte_range()])
                };
                if name("open_tag") != name("close_tag") {
                    return false;
                }
                pending.extend(node.named_children(&mut cursor));
            }
            "jsx_opening_element" | "jsx_closing_element" | "jsx_self_closing_element" => {
                let name = node.child_by_field_name("name");
                if !name.is_some_and(|name| {
                    name.kind() == "identifier"
                        && source[name.byte_range()].starts_with(|ch: char| ch.is_ascii_lowercase())
                }) {
                    return false;
                }
                pending.extend(
                    node.named_children(&mut cursor)
                        .filter(|child| Some(*child) != name),
                );
            }
            "jsx_attribute" => {
                let mut children = node.named_children(&mut cursor);
                if children.next().is_none_or(|name| {
                    name.kind() != "property_identifier"
                        || matches!(&source[name.byte_range()], "key" | "ref")
                }) || !children.all(|child| child.kind() == "string")
                {
                    return false;
                }
            }
            "jsx_text" | "html_character_reference" => (),
            _ => return false,
        }
    }
    true
}
