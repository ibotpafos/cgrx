use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

const MAX_MANIFEST_BYTES: u64 = 512 * 1024;
const MAX_SKILL_BYTES: u64 = 64 * 1024;
const MAX_MATCHES: usize = 3;
const MAX_REQUESTS: usize = 8;
const MAX_BATCH_TEXT_BYTES: usize = 128 * 1024;
const MIN_RESOLVE_SCORE: usize = 4;
const MIN_RESOLVE_MARGIN: usize = 3;

pub(super) fn embed(query: bool) -> Result<(), String> {
    if !cgrx_store::code_model_available() {
        println!("{}", json!({"status":"unavailable"}));
        return Ok(());
    }
    let mut bytes = Vec::new();
    std::io::stdin()
        .take(8_388_609)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > 8_388_608 {
        return Err("skill embedding input too large".to_owned());
    }
    let texts: Vec<String> = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if texts.len() > 4096 || texts.iter().any(|text| text.len() > 8192) {
        return Err("skill embedding batch exceeds limits".to_owned());
    }
    let mut vectors = Vec::new();
    for batch in texts.chunks(128) {
        vectors.extend(cgrx_store::code_embeddings(batch, query).map_err(|e| e.to_string())?);
    }
    let model = cgrx_store::code_model_key().ok_or("missing E5 model revision")?;
    println!("{}", json!({"model":model.to_string(),"vectors":vectors}));
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    skills: Vec<Skill>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Skill {
    id: String,
    description: String,
    root: PathBuf,
    repo: Option<PathBuf>,
    #[serde(default)]
    aliases: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolveRequest {
    key: String,
    repo: PathBuf,
    query: String,
    sections: Option<Vec<String>>,
}

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let (command, args) = (&args[0], &args[1..]);
    let flags: &[&str] = match command.as_str() {
        "search" => &["--catalog", "--repo", "--query"],
        "load" => &[
            "--catalog",
            "--repo",
            "--id",
            "--version",
            "--file",
            "--sections",
        ],
        "resolve" => &["--catalog", "--requests"],
        _ => return Err("unknown skill catalog command".to_owned()),
    };
    crate::validate_flags(args, flags)?;
    let manifest = Path::new(crate::flag(args, "--catalog")?);
    if !manifest.is_absolute() {
        return Err("catalog must be an absolute path".to_owned());
    }
    let manifest: Manifest = serde_json::from_str(&read_text(manifest, MAX_MANIFEST_BYTES)?)
        .map_err(|error| format!("invalid skill catalog: {error}"))?;
    if command == "resolve" {
        println!("{}", resolve(&manifest, crate::flag(args, "--requests")?)?);
        return Ok(());
    }
    let repo = canonical_repo(Path::new(crate::flag(args, "--repo")?))?;
    let visible = visible_skills(&manifest.skills, &repo)?;
    let reply = if command == "search" {
        search(&visible, crate::flag(args, "--query")?)?
    } else {
        let id = crate::flag(args, "--id")?;
        let skill = visible.get(id).ok_or("skill is unavailable in this repo")?;
        let sections: Option<Vec<String>> = crate::optional_flag(args, "--sections")
            .map(serde_json::from_str)
            .transpose()
            .map_err(|error| format!("invalid sections: {error}"))?;
        load(
            skill,
            crate::flag(args, "--version")?,
            crate::optional_flag(args, "--file").unwrap_or("SKILL.md"),
            sections.as_deref(),
        )?
    };
    println!("{reply}");
    Ok(())
}

fn canonical_repo(repo: &Path) -> Result<PathBuf, String> {
    if !repo.is_absolute() {
        return Err("repo must be an absolute path".to_owned());
    }
    let repo = repo.canonicalize().map_err(|error| error.to_string())?;
    if !repo.is_dir() {
        return Err("repo must be a directory".to_owned());
    }
    Ok(repo)
}

fn visible_skills<'a>(
    skills: &'a [Skill],
    repo: &Path,
) -> Result<BTreeMap<&'a str, &'a Skill>, String> {
    let mut seen = BTreeSet::new();
    let mut visible: BTreeMap<&str, &Skill> = BTreeMap::new();
    for skill in skills {
        if skill.id.is_empty()
            || skill.id.len() > 160
            || !skill
                .id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b':' | b'_' | b'.'))
            || skill.description.trim().is_empty()
            || skill.description.len() > 512
            || !skill.root.is_absolute()
            || skill.repo.as_ref().is_some_and(|path| !path.is_absolute())
            || skill.aliases.len() > 20
            || skill.aliases.iter().any(|alias| alias.len() > 256)
        {
            return Err("invalid skill catalog entry".to_owned());
        }
        if !seen.insert((&skill.id, &skill.repo)) {
            return Err(format!("duplicate skill in the same scope: {}", skill.id));
        }
        if skill.repo.as_deref().is_none_or(|path| path == repo)
            && (skill.repo.is_some() || !visible.contains_key(skill.id.as_str()))
        {
            visible.insert(&skill.id, skill);
        }
    }
    Ok(visible)
}

fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn rank<'a>(
    skills: &BTreeMap<&str, &'a Skill>,
    query: &str,
) -> Result<Vec<(usize, &'a Skill)>, String> {
    if query.len() > 1024 {
        return Err("skill query is too long".to_owned());
    }
    let terms = words(query);
    if terms.is_empty() {
        return Err("skill query needs a word".to_owned());
    }
    let mut ranked = Vec::new();
    for skill in skills.values() {
        let name = words(&skill.id);
        let aliases: BTreeSet<_> = skill
            .aliases
            .iter()
            .flat_map(|alias| words(alias))
            .collect();
        let description = words(&skill.description);
        let score = usize::from(query.trim().eq_ignore_ascii_case(&skill.id)) * 100
            + name.intersection(&terms).count() * 6
            + aliases.intersection(&terms).count() * 4
            + description.intersection(&terms).count();
        if score > 0 {
            ranked.push((score, *skill));
        }
    }
    ranked.sort_by(|(a, x), (b, y)| {
        b.cmp(a)
            .then_with(|| y.repo.is_some().cmp(&x.repo.is_some()))
            .then_with(|| x.id.cmp(&y.id))
    });
    Ok(ranked)
}

fn search(skills: &BTreeMap<&str, &Skill>, query: &str) -> Result<Value, String> {
    let ranked = rank(skills, query)?;
    let truncated = ranked.len() > MAX_MATCHES;
    let matches = candidates(&ranked)?;
    Ok(json!({"matches": matches, "truncated": truncated}))
}

fn candidates(ranked: &[(usize, &Skill)]) -> Result<Vec<Value>, String> {
    ranked
        .iter()
        .take(MAX_MATCHES)
        .map(|(_, skill)| {
            let (_, _, version) = read_skill(skill)?;
            Ok(json!({
                "id": skill.id, "description": skill.description,
                "scope": if skill.repo.is_some() { "project" } else { "global" },
                "version": version,
            }))
        })
        .collect()
}

fn resolve(manifest: &Manifest, input: &str) -> Result<Value, String> {
    if input.len() > 32 * 1024 {
        return Err("resolve request exceeds its byte limit".to_owned());
    }
    let requests: Vec<ResolveRequest> = serde_json::from_str(input)
        .map_err(|error| format!("invalid resolve requests: {error}"))?;
    if requests.is_empty() || requests.len() > MAX_REQUESTS {
        return Err(format!("resolve requires one to {MAX_REQUESTS} requests"));
    }
    let mut keys = BTreeSet::new();
    for request in &requests {
        if request.key.trim().is_empty() || request.key.len() > 64 || !keys.insert(&request.key) {
            return Err("resolve requests require unique non-empty keys up to 64 bytes".to_owned());
        }
    }

    let mut results = Vec::new();
    let mut documents = Vec::new();
    let mut loaded = BTreeMap::new();
    let mut total_bytes = 0;
    for request in &requests {
        let result = (|| -> Result<Value, String> {
            let repo = canonical_repo(&request.repo)?;
            let visible = visible_skills(&manifest.skills, &repo)?;
            let ranked = rank(&visible, &request.query)?;
            let Some(&(score, skill)) = ranked.first() else {
                return Ok(json!({"key": request.key, "status": "no_match"}));
            };
            let next_score = ranked.get(1).map_or(0, |row| row.0);
            if score < MIN_RESOLVE_SCORE || score - next_score < MIN_RESOLVE_MARGIN {
                return Ok(json!({
                    "key": request.key, "status": "needs_selection",
                    "candidates": candidates(&ranked)?,
                }));
            }
            let sections = request.sections.as_deref().map(section_names).transpose()?;
            let identity = (skill.id.as_str(), skill.repo.as_deref(), sections.clone());
            let document = if let Some(&document) = loaded.get(&identity) {
                document
            } else {
                let (_, text, version) = read_skill(skill)?;
                let mut payload = skill_text(text, sections.as_ref())?;
                let size = payload.to_string().len();
                if total_bytes + size > MAX_BATCH_TEXT_BYTES {
                    return Err("resolve text budget exhausted".to_owned());
                }
                total_bytes += size;
                let document = documents.len();
                payload["id"] = json!(skill.id);
                payload["version"] = json!(version);
                documents.push(payload);
                loaded.insert(identity, document);
                document
            };
            Ok(json!({"key": request.key, "status": "resolved", "document": document}))
        })();
        results.push(result.unwrap_or_else(
            |error| json!({"key": request.key, "status": "error", "error": error}),
        ));
    }
    Ok(json!({"results": results, "documents": documents}))
}

fn load(
    skill: &Skill,
    expected: &str,
    file: &str,
    sections: Option<&[String]>,
) -> Result<Value, String> {
    let (root, content, version) = read_skill(skill)?;
    if version != expected {
        return Err("skill changed or is outside its original scope; search again".to_owned());
    }
    let text = if file == "SKILL.md" {
        content
    } else {
        if sections.is_some() {
            return Err("sections can only be selected from SKILL.md".to_owned());
        }
        let path = Path::new(file);
        if !file.starts_with("references/")
            || path.extension().and_then(|ext| ext.to_str()) != Some("md")
            || !path
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
            || file.contains('\\')
        {
            return Err("only Markdown files beneath references/ can be loaded".to_owned());
        }
        read_package_file(&root, path)?
    };
    let digest = blake3::hash(text.as_bytes()).to_hex().to_string();
    let sections = sections.map(section_names).transpose()?;
    let mut payload = skill_text(text, sections.as_ref())?;
    payload["id"] = json!(skill.id);
    payload["file"] = json!(file);
    payload["version"] = json!(version);
    payload["file_digest"] = json!(digest);
    Ok(payload)
}

fn section_names(sections: &[String]) -> Result<BTreeSet<&str>, String> {
    if sections.len() > 8
        || sections
            .iter()
            .any(|name| name.trim().is_empty() || name.len() > 256)
    {
        return Err("sections requires up to eight non-empty heading titles".to_owned());
    }
    Ok(sections.iter().map(|name| name.trim()).collect())
}

fn skill_text(content: String, sections: Option<&BTreeSet<&str>>) -> Result<Value, String> {
    let Some(sections) = sections else {
        return Ok(json!({"text": content}));
    };
    let headings = markdown_headings(&content);
    if sections.is_empty() {
        let outline: Vec<_> = headings.iter().map(|&(_, _, title)| title).collect();
        return Ok(json!({"outline": outline}));
    }

    let mut selected = Vec::new();
    for &section in sections {
        let mut matches = headings
            .iter()
            .enumerate()
            .filter(|&(_, &(_, _, title))| title == section);
        let Some((index, &(start, level, _))) = matches.next() else {
            return Err(format!(
                "unknown SKILL.md heading: {section}; load with --sections '[]' to list headings"
            ));
        };
        if matches.next().is_some() {
            return Err(format!("ambiguous SKILL.md heading: {section}"));
        }
        let end = headings[index + 1..]
            .iter()
            .find(|&&(_, next_level, _)| next_level <= level)
            .map_or(content.len(), |&(offset, _, _)| offset);
        selected.push((start, end, section));
    }
    selected.sort_unstable_by_key(|&(start, _, _)| start);
    // Keep frontmatter and introductory instructions. A leading title is
    // included with its introduction, up to the following heading.
    let intro = if headings.first().is_some_and(|&(_, level, _)| level == 1) {
        headings
            .get(1)
            .map_or(content.len(), |&(offset, _, _)| offset)
    } else {
        headings[0].0
    };
    let mut text = content[..intro].to_owned();
    let mut written_end = intro;
    for &(start, end, _) in &selected {
        let start = start.max(written_end);
        if start < end {
            text.push_str(&content[start..end]);
            written_end = end;
        }
    }
    let titles: Vec<_> = selected.iter().map(|&(_, _, title)| title).collect();
    Ok(json!({"sections": titles, "text": text}))
}

pub(crate) fn markdown_headings(content: &str) -> Vec<(usize, usize, &str)> {
    let mut headings = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    let mut frontmatter = false;
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        let line = line.trim_end_matches(['\r', '\n']);
        if start == 0 && line == "---" {
            frontmatter = true;
            continue;
        }
        if frontmatter {
            frontmatter = !matches!(line, "---" | "...");
            continue;
        }
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() > 3 {
            continue;
        }
        let marker = trimmed.as_bytes().first().copied();
        if let Some(marker @ (b'`' | b'~')) = marker {
            let count = trimmed.bytes().take_while(|&byte| byte == marker).count();
            if count >= 3 {
                let tail = &trimmed[count..];
                if let Some((delimiter, width)) = fence {
                    if marker == delimiter && count >= width && tail.trim().is_empty() {
                        fence = None;
                    }
                } else if marker == b'~' || !tail.contains('`') {
                    fence = Some((marker, count));
                }
                continue;
            }
        }
        if fence.is_some() {
            continue;
        }
        let level = trimmed.bytes().take_while(|&byte| byte == b'#').count();
        if !(1..=6).contains(&level) || !trimmed[level..].starts_with([' ', '\t']) {
            continue;
        }
        let title = trimmed[level..].trim();
        let without_hashes = title.trim_end_matches('#');
        let title = if without_hashes.ends_with([' ', '\t']) {
            without_hashes.trim_end()
        } else {
            title
        };
        if !title.is_empty() {
            headings.push((start, level, title));
        }
    }
    headings
}

fn read_skill(skill: &Skill) -> Result<(PathBuf, String, String), String> {
    let root = skill
        .root
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let contents = read_package_file(&root, Path::new("SKILL.md"))?;
    let identity = serde_json::to_vec(&(&skill.id, &skill.repo, &root, &contents))
        .map_err(|error| error.to_string())?;
    let version = blake3::hash(&identity).to_hex().to_string();
    Ok((root, contents, version))
}

fn read_package_file(root: &Path, relative: &Path) -> Result<String, String> {
    let path = root.join(relative);
    if path.canonicalize().map_err(|error| error.to_string())? != path {
        return Err("skill files cannot resolve through links".to_owned());
    }
    read_text(&path, MAX_SKILL_BYTES)
}

pub(crate) fn read_text(path: &Path, limit: u64) -> Result<String, String> {
    let metadata = path.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err("skill catalog input must be a bounded regular file".to_owned());
    }
    let file = File::open(path).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > limit {
        return Err("skill catalog input exceeds its byte limit".to_owned());
    }
    String::from_utf8(bytes).map_err(|_| "skill catalog input must be UTF-8".to_owned())
}
