use super::*;
use crate::runtime::ast_search;
use std::path::Path;

// Only parse location tokens. Never use an arbitrary log path for I/O.
fn location(token: &str) -> Option<(&str, usize)> {
    let token = token.trim_start_matches('(').trim_start_matches("file://");
    let (path, rest) = token.split_once([':', '('])?;
    let digits = rest.split([':', ',', ')']).next()?;
    let line = digits.parse().ok()?;
    (line > 0).then_some((path, line))
}

fn code(line: &str) -> Option<&str> {
    line.split(|c: char| !c.is_ascii_alphanumeric()).find(|s| {
        s.strip_prefix("TS")
            .or_else(|| s.strip_prefix('E'))
            .is_some_and(|n| (4..=5).contains(&n.len()) && n.bytes().all(|c| c.is_ascii_digit()))
    })
}

impl Runtime {
    pub fn edit_evidence(
        &self,
        root: &Path,
        input: &str,
        scope: &Scope,
        diagnose: bool,
    ) -> Result<Value, RuntimeError> {
        let mut bytes = 0;
        let mut files = std::collections::BTreeMap::<String, String>::new();
        let mut failure = json!({"status":"unresolved"});
        let mut target = None;
        if diagnose {
            let mut last_code = None;
            'lines: for line in input.lines() {
                let current_code = code(line).or(last_code.take());
                if line.trim_start().starts_with("error[") {
                    last_code = current_code;
                }
                for (raw, number) in line.split_whitespace().filter_map(location) {
                    let path = Path::new(raw).strip_prefix(root).unwrap_or(Path::new(raw));
                    let Some(path) = path.to_str().map(|p| p.strip_prefix("./").unwrap_or(p))
                    else {
                        continue;
                    };
                    let Some(&hash) = self.stored.path_hashes.get(path) else {
                        continue;
                    };
                    let Some(source) = ast_search::source(root, path, hash, &mut bytes)? else {
                        continue;
                    };
                    let Some(start) = std::iter::once(0)
                        .chain(source.match_indices('\n').map(|(i, _)| i + 1))
                        .nth(number - 1)
                    else {
                        continue;
                    };
                    let Some(text) = source[start..].split_inclusive('\n').next() else {
                        continue;
                    };
                    target = Some((path, start, start + text.len()));
                    failure = json!({"status":"located","path":path,"line":number,"code":current_code,
                    "excerpt":text.trim().chars().take(240).collect::<String>(),
                    "hint":match current_code {
                        Some("TS2322"|"E0308")=>"Compare the expression type with the declared type.",
                        Some("TS2345")=>"Compare argument and parameter types.",
                        Some("TS2304"|"E0425")=>"Check declaration scope and imports.",
                        _=>"Inspect this frame and its callers. The cause is unconfirmed."
                    }});
                    files.insert(path.to_owned(), source);
                    break 'lines;
                }
            }
            if target.is_none() {
                return Ok(
                    json!({"snapshot":self.snapshot(),"failure":failure,"definitions":[],"callers":[],"tests":[],"test_hints":[],"dependencies":[],"truncated":false}),
                );
            }
        }
        let mut packet = if let Some((path, start, end)) = target {
            self.collect_task("", scope, Packet::Failure(path, start, end))?
        } else {
            self.mcp_packet(input, scope, Packet::Edit)?
        };
        if diagnose {
            packet["failure"] = failure;
        }
        let changed = self.git_changed_paths();
        for def in packet["definitions"].as_array_mut().unwrap() {
            let path = def["path"].as_str().unwrap().to_owned();
            let hash = self.stored.path_hashes[path.as_str()];
            if !files.contains_key(&path) {
                let Some(source) = ast_search::source(root, &path, hash, &mut bytes)? else {
                    def["verified"] = json!(false);
                    continue;
                };
                files.insert(path.clone(), source);
            }
            let file = &files[&path];
            let start = def["start"].as_u64().unwrap() as usize;
            let source = def["source"].as_str().unwrap();
            let end = start + source.len();
            if source.is_empty() || file.get(start..end) != Some(source) {
                def["verified"] = json!(false);
                continue;
            }
            let source = &file[start..end];
            def["verified"] = json!(true);
            def["end"] = json!(end);
            def["line"] = json!(1 + file[..start].bytes().filter(|b| *b == b'\n').count());
            def["file_blake3"] = json!(hash);
            def["changed"] = json!(changed.contains(&path));
            def["declarations"] = json!(
                file.lines()
                    .map(str::trim)
                    .filter(|line| [
                        "import ",
                        "use ",
                        "from ",
                        "type ",
                        "interface ",
                        "export type ",
                        "export interface ",
                        "export {"
                    ]
                    .iter()
                    .any(|prefix| line.starts_with(prefix)))
                    .take(5)
                    .map(|l| l.chars().take(160).collect::<String>())
                    .collect::<Vec<_>>()
            );
            def["examples"] = json!(
                file.lines()
                    .map(str::trim)
                    .filter(|l| l.contains("function ")
                        || l.contains("fn ")
                        || l.starts_with("def "))
                    .filter(|l| !source.contains(l))
                    .take(2)
                    .map(|l| l.chars().take(128).collect::<String>())
                    .collect::<Vec<_>>()
            );
        }
        Ok(packet)
    }
}
