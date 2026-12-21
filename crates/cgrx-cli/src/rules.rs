use crate::skill::{markdown_headings, read_text};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

const MAX_BYTES: u64 = 128 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    projects: Vec<Project>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    repo: PathBuf,
    sha256: String,
    routes: Vec<Route>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Route {
    id: String,
    heading: String,
    before: String,
}

pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let Some((command, args)) = args.split_first() else {
        return Err("rules requires startup or read".to_owned());
    };
    let flags: &[&str] = match command.as_str() {
        "startup" => &["--manifest", "--repo"],
        "read" => &["--manifest", "--repo", "--id"],
        _ => return Err("rules requires startup or read".to_owned()),
    };
    crate::validate_flags(args, flags)?;
    let manifest = Path::new(crate::flag(args, "--manifest")?);
    let requested = crate::flag(args, "--repo")?;
    let global_home = std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".codex"));
    let repo = if requested == "@global" {
        global_home.as_deref().ok_or("global rules require HOME")?
    } else {
        Path::new(requested)
    };
    if !manifest.is_absolute() || !repo.is_absolute() {
        return Err("manifest and repo must be absolute paths".to_owned());
    }
    let repo = repo.canonicalize().map_err(|error| error.to_string())?;
    let manifest: Manifest = serde_json::from_str(&read_text(manifest, MAX_BYTES)?)
        .map_err(|error| format!("invalid rules manifest: {error}"))?;
    let matching: Vec<_> = manifest
        .projects
        .iter()
        .filter(|project| {
            if requested == "@global" {
                project.repo == Path::new("@global")
            } else {
                project.repo == repo
            }
        })
        .collect();
    let [project] = matching.as_slice() else {
        return Err("rules require exactly one manifest entry for this worktree".to_owned());
    };
    let override_path = repo.join("AGENTS.override.md");
    match override_path.symlink_metadata() {
        Ok(_) => {
            return Err(
                "AGENTS.override.md is present; use normal project instructions".to_owned(),
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    let source = repo.join("AGENTS.md");
    if requested != "@global" && source.canonicalize().map_err(|error| error.to_string())? != source
    {
        return Err("AGENTS.md must be a regular file in this worktree".to_owned());
    }
    let content = read_text(&source, MAX_BYTES)?;
    let digest = format!("{:x}", Sha256::digest(content.as_bytes()));
    if digest != project.sha256 {
        return Err(
            "AGENTS.md has changed; read the full file and review the routes again".to_owned(),
        );
    }
    let sections = sections(&content, &project.routes)?;
    if command == "read" {
        let id = crate::flag(args, "--id")?;
        let (_, range) = sections
            .iter()
            .find(|(route, _)| route.id == id)
            .ok_or("unknown rules route; read the full AGENTS.md")?;
        println!(
            "{}",
            json!({"id": id, "sha256": digest, "text": &content[range.clone()]})
        );
    } else {
        let mut text = String::new();
        if requested == "@global" && !sections.is_empty() {
            text.push_str(
                "Before each routed task, read its full instructions with `cgrx rules read --repo @global --manifest <trusted-rules-manifest> --id <route>`. If unavailable, read ~/.codex/AGENTS.md before proceeding.\n\n",
            );
        }
        let mut offset = 0;
        for (route, range) in &sections {
            text.push_str(&content[offset..range.start]);
            text.push_str(&format!(
                "## {}\n\n{} CGRX route: `{}`.\n\n",
                route.heading, route.before, route.id
            ));
            offset = range.end;
        }
        text.push_str(&content[offset..]);
        println!("{}", json!({"sha256": digest, "text": text}));
    }
    Ok(())
}

fn sections<'a>(
    content: &str,
    routes: &'a [Route],
) -> Result<Vec<(&'a Route, Range<usize>)>, String> {
    let headings = markdown_headings(content);
    let mut ids = BTreeSet::new();
    let mut sections = Vec::new();
    for route in routes {
        if route.id.is_empty()
            || !route
                .id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
            || !ids.insert(&route.id)
            || route.before.trim().is_empty()
            || route.before.contains(['\n', '\r'])
        {
            return Err("invalid or duplicate rules route".to_owned());
        }
        let matches: Vec<_> = headings
            .iter()
            .copied()
            .enumerate()
            .filter(|&(_, (_, _, title))| title == route.heading)
            .collect();
        let &[(index, (start, level, _))] = matches.as_slice() else {
            return Err(format!(
                "missing or ambiguous rules heading: {}",
                route.heading
            ));
        };
        if level < 2 {
            return Err("a top-level project title cannot be deferred".to_owned());
        }
        let end = headings[index + 1..]
            .iter()
            .find(|&&(_, next_level, _)| next_level <= level)
            .map_or(content.len(), |&(offset, _, _)| offset);
        sections.push((route, start..end));
    }
    sections.sort_unstable_by_key(|(_, range)| range.start);
    if sections
        .windows(2)
        .any(|pair| pair[0].1.end > pair[1].1.start)
    {
        return Err("rules route sections cannot overlap".to_owned());
    }
    Ok(sections)
}
