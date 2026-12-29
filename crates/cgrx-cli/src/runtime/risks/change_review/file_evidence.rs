use serde_json::{Value, json};
use std::path::Path;

#[cfg(unix)]
use {
    rustix::fs::{self, AtFlags, FileType, Mode, OFlags},
    std::{fs::File, io::Read, os::fd::OwnedFd, path::Component},
};

mod semantic;

const FILE_BYTES: usize = 256 * 1024;

pub(super) struct Reader {
    #[cfg(unix)]
    root: Option<OwnedFd>,
}

impl Reader {
    pub(super) fn new(_root: &Path) -> Self {
        Self {
            #[cfg(unix)]
            root: fs::open(_root, DIRECTORY, Mode::empty()).ok(),
        }
    }

    pub(super) fn observe(&self, path: &str, budget: &mut usize) -> Value {
        let path = Path::new(path);
        let format = format(path);
        let (mut row, status) = self.read(path, budget);
        if row["structure"].is_null() {
            row["structure"] = json!({"format":format,"status":status});
        }
        row
    }

    #[cfg(not(unix))]
    fn read(&self, _path: &Path, _budget: &mut usize) -> (Value, &'static str) {
        (json!({"basis":"path_only"}), "unavailable")
    }

    #[cfg(unix)]
    fn read(&self, path: &Path, budget: &mut usize) -> (Value, &'static str) {
        let unavailable = || (json!({"basis":"path_only"}), "unavailable");
        let Some(root) = &self.root else {
            return unavailable();
        };
        let mut components = path.components().peekable();
        let mut directory = None;
        let (parent, name) = loop {
            let Some(Component::Normal(name)) = components.next() else {
                return unavailable();
            };
            let parent = directory.as_ref().unwrap_or(root);
            if components.peek().is_none() {
                break (parent, name);
            }
            let Ok(child) = fs::openat(parent, name, DIRECTORY, Mode::empty()) else {
                return unavailable();
            };
            directory = Some(child);
        };

        let Ok(stat) = fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) else {
            return unavailable();
        };
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::Symlink => {
                return (json!({"basis":"symlink","bytes":stat.st_size}), "symlink");
            }
            FileType::RegularFile => {}
            _ => return unavailable(),
        }
        let mut row = json!({"basis":"worktree_file","bytes":stat.st_size});
        let cap = (*budget).min(FILE_BYTES);
        if stat.st_size as u64 > cap as u64 || cap == 0 {
            return (row, "byte_limit");
        }
        // Open relative to pinned directories, rejecting a symlink swapped in after stat.
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let Ok(fd) = fs::openat(parent, name, flags, Mode::empty()) else {
            return (row, "unavailable");
        };
        let file = File::from(fd);
        let Ok(before) = file.metadata() else {
            return (row, "unavailable");
        };
        if !before.is_file() || before.len() != stat.st_size as u64 {
            return (row, "unavailable");
        }
        let mut data = Vec::new();
        let mut reader = file.take(cap as u64);
        let result = reader.read_to_end(&mut data);
        *budget -= data.len();
        if result.is_err()
            || data.len() as u64 != before.len()
            || reader.get_ref().metadata().map_or(true, |after| {
                after.len() != before.len() || after.modified().ok() != before.modified().ok()
            })
        {
            return (row, "unavailable");
        }
        let binary = data.contains(&0);
        row["binary"] = json!(binary);
        if binary {
            return (row, "binary");
        }
        row["lines"] = json!(data.split_inclusive(|byte| *byte == b'\n').count());
        let Ok(input) = std::str::from_utf8(&data) else {
            return (row, "non_utf8");
        };
        row["structure"] = structure(path, input);
        (row, "unsupported")
    }
}

#[cfg(unix)]
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

pub(super) fn format(path: &Path) -> Option<&'static str> {
    if path
        .file_name()
        .is_some_and(|name| name == "CMakeLists.txt")
    {
        return Some("cmake");
    }
    match path.extension()?.to_str()? {
        "json" => Some("json"),
        "toml" => Some("toml"),
        "yml" | "yaml" => Some("yaml"),
        "sh" | "bash" | "zsh" | "ksh" => Some("shell"),
        "cmake" => Some("cmake"),
        "service" | "socket" | "timer" | "target" | "mount" | "automount" | "path" | "slice"
        | "scope" | "swap" => Some("systemd"),
        "ini" => Some("ini"),
        _ => None,
    }
}

fn structure(path: &Path, input: &str) -> Value {
    let Some(format) = format(path).or_else(|| match path.extension()?.to_str()? {
        "css" => Some("css"),
        "md" => Some("markdown"),
        "txt" if path.ends_with("apps/macos/sources.txt") => Some("swift_sources"),
        _ => None,
    }) else {
        return json!({"status":"unsupported"});
    };
    if matches!(format, "json" | "toml") {
        let document = if format == "json" {
            serde_json::from_str::<Value>(input).ok()
        } else {
            toml::from_str::<Value>(input).ok()
        };
        let Some(document) = document else {
            return json!({"format":format,"status":"invalid"});
        };
        let (mut objects, mut keys, mut arrays) = (0, 0, 0);
        let mut pending = vec![&document];
        while let Some(value) = pending.pop() {
            match value {
                Value::Object(object) => {
                    objects += 1;
                    keys += object.len();
                    pending.extend(object.values());
                }
                Value::Array(array) => {
                    arrays += 1;
                    pending.extend(array);
                }
                _ => {}
            }
        }
        let mut row = json!({"format":format,"status":"parsed",
            "counts":{"objects":objects,"object_keys":keys,"arrays":arrays}});
        if let Some(check) = semantic::document(path, &document) {
            row["semantic"] = check;
        }
        return row;
    }

    // shortcut: lexical line markers omit syntax context, upgrade when a format parser is available.
    let mut counts = std::collections::BTreeMap::new();
    if matches!(format, "css" | "markdown" | "swift_sources") {
        for marker in supplemental_markers(format, input) {
            *counts.entry(marker).or_insert(0) += 1;
        }
    } else {
        for line in input.lines().map(str::trim) {
            if line.is_empty() || line.starts_with(['#', ';']) {
                continue;
            }
            let marker = match format {
                "yaml" if line.starts_with("- ") => "sequence_lines",
                "yaml"
                    if line.split_once(':').is_some_and(|(key, rest)| {
                        !key.is_empty()
                            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
                    }) =>
                {
                    "mapping_lines"
                }
                "shell"
                    if line.starts_with("function ")
                        || line.split_once("()").is_some_and(|(name, tail)| {
                            identifier(name.trim())
                                && (tail.trim().is_empty() || tail.trim_start().starts_with('{'))
                        }) =>
                {
                    "function_lines"
                }
                "shell" if assignment(line) => "assignment_lines",
                "cmake"
                    if line
                        .split_once('(')
                        .is_some_and(|(name, _)| identifier(name.trim_end())) =>
                {
                    "command_lines"
                }
                "systemd" | "ini" if line.starts_with('[') && line.ends_with(']') => {
                    "section_lines"
                }
                "systemd" | "ini" if assignment(line) => "assignment_lines",
                _ => continue,
            };
            *counts.entry(marker).or_insert(0) += 1;
        }
    }
    let status = if counts.is_empty() {
        "no_markers"
    } else {
        "observed"
    };
    let mut row = json!({"format":format,"status":status,"counts":counts});
    if let Some(check) = semantic::text(path, format, input) {
        row["semantic"] = check;
    }
    row
}

fn supplemental_markers(format: &str, input: &str) -> impl Iterator<Item = &'static str> {
    let mut css_comment = false;
    let mut fence = None;
    input.lines().filter_map(move |line| match format {
        "css" => {
            let mut line = line.trim_start();
            // Count leading directives only, including after a leading block comment.
            while css_comment || line.starts_with("/*") {
                if !css_comment {
                    line = &line[2..];
                }
                css_comment = true;
                let (_, tail) = line.split_once("*/")?;
                css_comment = false;
                line = tail.trim_start();
            }
            line.strip_prefix('@')
                .filter(|tail| tail.starts_with(|c: char| c.is_ascii_alphabetic() || c == '-'))
                .map(|_| "at_rule_lines")
        }
        "markdown" => {
            let trimmed = line.trim_start_matches(' ');
            if line.len() - trimmed.len() > 3 {
                return None;
            }
            let line = trimmed;
            let marker = line.chars().next()?;
            let width = line
                .bytes()
                .take_while(|byte| *byte == marker as u8)
                .count();
            if matches!(marker, '`' | '~') && width >= 3 {
                match fence {
                    Some((opening, minimum))
                        if opening == marker
                            && width >= minimum
                            && line[width..].trim().is_empty() =>
                    {
                        fence = None;
                    }
                    None => {
                        fence = Some((marker, width));
                        return Some("fenced_blocks");
                    }
                    _ => {}
                }
            }
            (fence.is_none()
                && marker == '#'
                && width <= 6
                && (line[width..].is_empty() || line[width..].starts_with([' ', '\t'])))
            .then_some("heading_lines")
        }
        "swift_sources" => source_entry(line).map(|_| "source_entry_lines"),
        _ => None,
    })
}

fn source_entry(line: &str) -> Option<&str> {
    let line = line.trim();
    (!line.is_empty() && !line.starts_with('#')).then_some(line)
}

fn identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn assignment(line: &str) -> bool {
    line.split_once('=')
        .is_some_and(|(name, _)| identifier(name.trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, path::Path};

    #[test]
    fn structure_reports_counts_without_source() {
        for (path, input, metric, expected) in [
            (
                "settings.json",
                r#"{"private_marker":[{"other":1}]}"#,
                "object_keys",
                2,
            ),
            (
                ".github/workflows/test.yml",
                "name: private_marker\non: push\njobs:\n  build:\n    steps: []\n",
                "mapping_lines",
                5,
            ),
            (
                "script.sh",
                "#!/bin/sh\n# private_marker\nrun() {\n  echo hello\n}\n",
                "function_lines",
                1,
            ),
            (
                "CMakeLists.txt",
                "# private_marker\nproject(example)\nadd_library(lib a.c)\n",
                "command_lines",
                2,
            ),
            (
                "app.service",
                "# private_marker\n[Service]\nExecStart=/bin/true\n",
                "assignment_lines",
                1,
            ),
            ("config.toml", "private_marker = 1\n", "object_keys", 1),
        ] {
            let evidence = structure(Path::new(path), input);
            assert_eq!(evidence["counts"][metric], json!(expected), "{path}");
            assert!(!evidence.to_string().contains("private_marker"));
        }
        assert_eq!(structure(Path::new("x.json"), "{bad")["status"], "invalid");
        assert_eq!(
            structure(Path::new("x.yml"), "plain scalar")["status"],
            "no_markers"
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_refuses_links_in_every_component_and_limits_bytes() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("x.json"), "{}").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("dir")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("x.json"), root.path().join("x.json"))
            .unwrap();
        fs::write(root.path().join("big.json"), " ".repeat(128)).unwrap();
        let reader = Reader::new(root.path());
        let mut budget = 32;
        assert_eq!(reader.observe("x.json", &mut budget)["basis"], "symlink");
        assert_eq!(
            reader.observe("dir/x.json", &mut budget)["structure"]["status"],
            "unavailable"
        );
        assert_eq!(
            reader.observe("../x.json", &mut budget)["structure"]["status"],
            "unavailable"
        );
        assert_eq!(
            reader.observe("big.json", &mut budget)["structure"]["status"],
            "byte_limit"
        );
        assert_eq!(budget, 32);
    }
}

#[cfg(test)]
mod semantic_tests;
