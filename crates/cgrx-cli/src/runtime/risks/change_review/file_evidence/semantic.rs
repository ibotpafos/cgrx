use serde_json::{Value, json};
use std::path::Path;

mod cmake;

pub(super) fn document(path: &Path, doc: &Value) -> Option<Value> {
    let (rule, code, review, count) = match path.file_name()?.to_str()? {
        "package.json" => (
            "npm_lifecycle",
            "npm_install_hook",
            "Review the declared install lifecycle scripts before installing dependencies.",
            ["preinstall", "install", "postinstall", "prepare"]
                .iter()
                .filter(|&&key| {
                    doc["scripts"][key]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty())
                })
                .count(),
        ),
        "Cargo.toml" => (
            "cargo_build_setting",
            "cargo_build_script",
            "Review the declared Cargo build script before building the package.",
            usize::from(
                doc["package"]["build"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty()),
            ),
        ),
        _ => return None,
    };
    Some(summary(rule, Some(vec![finding(code, review, count)])))
}

pub(super) fn text(path: &Path, format: &str, input: &str) -> Option<Value> {
    let (rule, findings) = match format {
        "shell" => (
            "shell_shebang",
            Some(vec![finding(
                "path_resolved_shell",
                "Verify that PATH resolves the intended interpreter in the execution environment.",
                usize::from(path_resolved_shell(input)),
            )]),
        ),
        "yaml" if matches!(path.parent(), Some(parent) if parent == Path::new(".github/workflows")) => (
            "workflow_header_permissions",
            workflow_write_all(input).map(|present| vec![finding(
                "workflow_write_all",
                "Review whether the workflow-wide token needs write access to every available scope.",
                usize::from(present),
            )]),
        ),
        "systemd" if path.extension().is_some_and(|ext| ext == "service") => (
            "service_user_setting",
            service_explicit_root(input).map(|present| vec![finding(
                "service_explicit_root",
                "Verify that the service needs an explicitly configured root user.",
                usize::from(present),
            )]),
        ),
        "cmake" => ("cmake_command_calls", cmake::calls(input).map(|(process, external)| vec![
            finding(
                "cmake_process_call",
                "Review the arguments and conditions on local process calls before configuring.",
                process,
            ),
            finding(
                "cmake_external_input_call",
                "Review the declarations that can load other CMake inputs before configuring.",
                external,
            ),
        ])),
        "swift_sources" => {
            let mut seen = std::collections::HashSet::new();
            let (mut duplicate, mut nonlocal) = (0, 0);
            for entry in input.lines().filter_map(super::source_entry) {
                duplicate += usize::from(!seen.insert(entry));
                nonlocal += usize::from(
                    entry.starts_with('/')
                        || entry.contains(['\\', ':'])
                        || entry.split('/').any(|part| part == ".."),
                );
            }
            ("swift_sources_entries", Some(vec![
                finding("swift_sources_duplicate_entry", "Review repeated entries in the Swift source list.", duplicate),
                finding("swift_sources_nonlocal_entry", "Review entries that are not plain repository-relative paths.", nonlocal),
            ]))
        }
        _ => return None,
    };
    Some(summary(rule, findings))
}

fn finding(code: &str, review: &str, count: usize) -> Value {
    json!({"code":code,"review":review,"count":count})
}

fn summary(rule: &str, findings: Option<Vec<Value>>) -> Value {
    let status = if findings.is_some() {
        "checked"
    } else {
        "limited"
    };
    let observations: Vec<_> = findings
        .into_iter()
        .flatten()
        .filter(|row| row["count"].as_u64().unwrap_or(0) > 0)
        .collect();
    json!({"scope":"local_only","rule":rule,"status":status,"observations":observations})
}

fn path_resolved_shell(input: &str) -> bool {
    let Some(header) = input
        .split('\n')
        .next()
        .and_then(|line| line.strip_prefix("#!"))
    else {
        return false;
    };
    let mut fields = header
        .trim_matches([' ', '\t'])
        .split([' ', '\t'])
        .filter(|s| !s.is_empty());
    fields.next() == Some("/usr/bin/env")
        && matches!(fields.next(), Some("sh" | "bash" | "dash" | "zsh" | "ksh"))
        && fields.next().is_none()
}

fn workflow_write_all(input: &str) -> Option<bool> {
    // shortcut: inspect the flat workflow header before any complex YAML, upgrade with a YAML parser.
    let mut lines = input
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && !trimmed.starts_with('#')
        })
        .peekable();
    while let Some(line) = lines.next() {
        let (key, value) = line.split_once(':')?;
        if !value.starts_with([' ', '\t']) {
            return None;
        }
        let value = value
            .trim_start()
            .split_once(" #")
            .map_or(value.trim(), |(text, _)| text.trim_end());
        if lines
            .peek()
            .is_some_and(|line| line.starts_with([' ', '\t']))
        {
            return None;
        }
        match key {
            "permissions" if value == "write-all" => return Some(true),
            "permissions" if value == "read-all" => return Some(false),
            "name" | "run-name" | "on"
                if !value.is_empty()
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'_' | b'-')) => {}
            _ => return None,
        }
    }
    Some(false)
}

fn service_explicit_root(input: &str) -> Option<bool> {
    let mut service = false;
    let mut root = false;
    for line in input.lines().map(str::trim_ascii) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.ends_with('\\') {
            return None;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            service = section == "Service";
        } else if service
            && let Some((key, value)) = line.split_once('=')
            && key.trim_ascii_end() == "User"
        {
            root = value.trim_ascii() == "root";
        }
    }
    Some(root)
}
