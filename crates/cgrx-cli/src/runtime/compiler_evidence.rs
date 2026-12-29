use std::io::{Read, Write};
use std::path::{Component, Path};
use std::process::{Command, Stdio};
use std::{env, fs};

use serde_json::{Value, json};

use super::{Hash32, IndexReport, Runtime, StoredArc, StoredIndex};
use scip::types::{Document, Index, Occurrence, PositionEncoding, SymbolRole};
use std::collections::BTreeMap;

const MAX_SOURCE: u64 = 2 * 1024 * 1024;
const SCRIPT: &str = include_str!("../../../../scripts/compiler_evidence.py");

fn read_source(root: &Path, path: &str) -> Result<Vec<u8>, String> {
    let relative = Path::new(path);
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("expected a repository-relative source path".into());
    }

    let source = root.join(relative);
    if source.canonicalize().map_err(|error| error.to_string())? != source || !source.is_file() {
        return Err("expected a regular source file under root without symlinks".into());
    }
    let mut raw = Vec::new();
    fs::File::open(source)
        .and_then(|file| file.take(MAX_SOURCE + 1).read_to_end(&mut raw))
        .map_err(|error| error.to_string())?;
    if raw.len() as u64 > MAX_SOURCE {
        return Err("source file exceeds 2 MiB".into());
    }

    Ok(raw)
}

fn python_outside_root(root: &Path) -> Option<std::path::PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .filter(|dir| {
            dir.is_absolute() && dir.canonicalize().is_ok_and(|dir| !dir.starts_with(root))
        })
        .map(|dir| dir.join("python3"))
        .find(|file| {
            file.is_file()
                && file
                    .canonicalize()
                    .is_ok_and(|file| !file.starts_with(root))
        })
}

fn run_helper(python: &Path, root: &Path, args: &[&str], input: &[u8]) -> Result<Value, String> {
    let mut child = Command::new(python)
        .args(["-I", "-B", "-c", SCRIPT, "--root"])
        .arg(root)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| error.to_string())?;
    let written = child.stdin.take().expect("piped stdin").write_all(input);
    let output = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    written.map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "compiler evidence helper exited with {}",
            output.status
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())
}

fn probe(root: &Path, path: &str, raw: &[u8], query: &str) -> Value {
    let gap = |status: &str, reason: &str| {
        json!({
            "path": path, "query": query, "scope": "standalone-file",
            "status": status, "reason": reason, "items": [], "truncated": false,
        })
    };
    let Some(python) = python_outside_root(root) else {
        return gap(
            "unavailable",
            "python3 is not available on PATH outside root",
        );
    };
    run_helper(
        &python,
        root,
        &["--index-stdin", "--query", query, "--", path],
        raw,
    )
    .unwrap_or_else(|reason| gap("inconclusive", &reason))
}

pub(super) fn clean_typescript_syntax(root: &Path, path: &str, source: &[u8]) -> bool {
    let report = probe(root, path, source, "syntax");
    report["status"] == "observed"
        && report["truncated"] == false
        && report["items"].as_array().is_some_and(Vec::is_empty)
}

impl IndexReport {
    pub fn compiler_evidence(&self, root: &Path, state: &Path, path: &str) -> Value {
        let collect = || -> Result<Value, String> {
            let root = root.canonicalize().map_err(|error| error.to_string())?;
            let stored =
                Runtime::read_verified_index(state, true).map_err(|error| error.to_string())?;
            if stored.snapshot != self.snapshot {
                return Err(
                    "the published index changed before compiler evidence collection".into(),
                );
            }
            let expected = stored
                .path_hashes
                .get(path)
                .ok_or("source path is absent from the published index")?;

            let raw = read_source(&root, path)?;
            if blake3::hash(&raw).as_bytes() != &expected.0 {
                return Err("source changed since indexing".into());
            }

            Ok(probe(&root, path, &raw, "symbols"))
        };
        collect().unwrap_or_else(|reason| json!({"status":"inconclusive","reason":reason,"items":[],"path":path,"query":"symbols","scope":"standalone-file","truncated":false}))
    }
}

fn call_index(root: &Path, path: &str, raw: Vec<u8>) -> Result<Index, String> {
    let report = probe(root, path, &raw, "calls");
    if report["status"] != "observed" || report["truncated"] != false {
        return Err(report["reason"]
            .as_str()
            .unwrap_or("compiler calls exceeded the evidence limit")
            .into());
    }
    let mut doc = call_document(path);
    doc.text = String::from_utf8(raw).map_err(|e| e.to_string())?;
    for item in report["items"].as_array().ok_or("missing compiler calls")? {
        let symbol = format!(
            "cgrx typescript file . method{}_{}().",
            item["definition"]["start"]["line"], item["definition"]["start"]["character"]
        );
        for key in ["definition", "range"] {
            doc.occurrences
                .push(call_occurrence(&symbol, &item[key], key == "definition")?);
        }
    }
    let mut index = Index::new();
    index.documents.push(doc);
    Ok(index)
}

fn call_document(path: &str) -> Document {
    let mut doc = Document::new();
    doc.language = "typescript".into();
    doc.relative_path = path.into();
    doc.position_encoding = PositionEncoding::UTF16CodeUnitOffsetFromLineStart.into();
    doc
}

fn call_occurrence(symbol: &str, range: &Value, definition: bool) -> Result<Occurrence, String> {
    let mut occurrence = Occurrence::new();
    occurrence.symbol = symbol.into();
    for point in ["start", "end"] {
        for axis in ["line", "character"] {
            occurrence.range.push(
                range[point][axis]
                    .as_u64()
                    .and_then(|n| i32::try_from(n).ok())
                    .ok_or("invalid compiler position")?,
            );
        }
    }
    if definition {
        occurrence.symbol_roles = SymbolRole::Definition as i32;
    }
    Ok(occurrence)
}

#[derive(Default)]
struct BatchCalls {
    edges: Vec<StoredArc>,
    dependencies: BTreeMap<String, Hash32>,
    failed: usize,
}

fn resolve_batch(
    mut report: Value,
    stored: &StoredIndex,
    queries: &[&str],
) -> Result<BatchCalls, String> {
    let source_report = report["sources"]
        .as_object_mut()
        .ok_or("missing compiler inputs")?;
    let mut sources = Vec::with_capacity(source_report.len());
    let mut dependencies = BTreeMap::new();
    for (path, source) in std::mem::take(source_report) {
        let Value::String(source) = source else {
            return Err("invalid compiler input".into());
        };
        let raw = source.into_bytes();
        let hash = Hash32(*blake3::hash(&raw).as_bytes());
        if stored.path_hashes.get(&path) != Some(&hash) {
            return Err(format!("compiler input changed since indexing: {path}"));
        }
        dependencies.insert(path.clone(), hash);
        sources.push((path, raw));
    }
    let mut documents: BTreeMap<_, _> = sources
        .iter()
        .enumerate()
        .map(|(ordinal, (path, _))| (path.as_str(), (ordinal, call_document(path))))
        .collect();
    for item in report["items"].as_array().ok_or("missing compiler calls")? {
        let path = item["path"].as_str().ok_or("missing compiler call path")?;
        if !queries.contains(&path) {
            return Err("unrequested compiler call path".into());
        }
        let target = item["definition_path"]
            .as_str()
            .ok_or("missing compiler definition path")?;
        let (ordinal, definition) = documents
            .get_mut(target)
            .ok_or("unverified compiler definition")?;
        let symbol = format!(
            "cgrx typescript file . method{}_{}_{}().",
            ordinal, item["definition"]["start"]["line"], item["definition"]["start"]["character"]
        );
        definition
            .occurrences
            .push(call_occurrence(&symbol, &item["definition"], true)?);
        documents
            .get_mut(path)
            .ok_or("unverified compiler call")?
            .1
            .occurrences
            .push(call_occurrence(&symbol, &item["range"], false)?);
    }
    let mut index = Index::new();
    index.documents = documents.into_values().map(|(_, doc)| doc).collect();
    let edges = super::scip_resolution::resolve_index(
        index,
        &sources,
        &stored.documents,
        &stored.path_hashes,
    )
    .map_err(|error| error.to_string())?;
    let failed = report["failed"]
        .as_u64()
        .ok_or("missing compiler failure count")? as usize;
    if failed > queries.len() {
        return Err("invalid compiler failure count".into());
    }
    Ok(BatchCalls {
        edges,
        dependencies,
        failed,
    })
}

#[derive(Default)]
pub(super) struct AutoCalls {
    initialized: bool,
    inputs: Option<Hash32>,
    dependencies: BTreeMap<String, Hash32>,
    edges: Vec<StoredArc>,
    files: usize,
    pub(super) digest: Option<Hash32>,
    failures: usize,
    omitted: usize,
}

impl AutoCalls {
    pub(super) fn refresh(&mut self, root: &Path, stored: &StoredIndex, changed: bool) -> bool {
        if (self.initialized && !changed)
            || stored.scip_input_hash.is_some()
            || env::var("CGRX_AUTO_COMPILER").as_deref() != Ok("1")
        {
            return false;
        }
        self.initialized = true;
        // Candidate selection only. The compiler and SCIP verifier decide every edge.
        let typescript = |path: &str| path.ends_with(".ts") || path.ends_with(".tsx");
        let mut classes = BTreeMap::<&str, std::collections::BTreeSet<&str>>::new();
        for d in &stored.documents {
            if d.provenance == "SYNTAX" && typescript(&d.path) && d.search_text.contains("class ") {
                classes
                    .entry(&d.qualified_name)
                    .or_default()
                    .insert(&d.path);
            }
        }
        let mut scores = BTreeMap::<&str, (usize, usize, usize)>::new();
        for d in &stored.documents {
            if d.provenance != "CALLS" || !typescript(&d.path) {
                continue;
            }
            let Some(call) = d.qualified_name.strip_prefix("unresolved:") else {
                continue;
            };
            let Some((head, _)) = call.split_once('(') else {
                continue;
            };
            let receiver = if let Some(name) = head.strip_prefix("new ") {
                if !call.contains(").") {
                    continue;
                }
                name.trim()
            } else {
                let Some((name, method)) = head.split_once('.') else {
                    continue;
                };
                if method.contains(['.', '[']) {
                    continue;
                }
                name.trim()
            };
            let local = classes
                .get(receiver)
                .is_some_and(|paths| paths.contains(d.path.as_str()));
            let imported = stored.ts_files.get(d.path.as_str()).and_then(|file| {
                file.facts
                    .imports
                    .iter()
                    .find(|i| i.local == receiver && i.module.starts_with('.'))
            });
            if !local && imported.is_none() {
                continue;
            }
            let score = scores.entry(d.path.as_str()).or_default();
            score.0 += usize::from(local);
            score.1 +=
                usize::from(imported.is_some_and(|i| classes.contains_key(i.imported.as_str())));
            score.2 += 1;
        }
        let mut paths: Vec<_> = scores.into_iter().collect();
        paths.sort_by_key(|&(path, n)| (std::cmp::Reverse(n), path));
        const MAX_FILES: usize = 64;
        // Reserve headroom for transitive imports in the 128-source compiler workspace.
        let direct = paths
            .iter()
            .take_while(|(_, score)| score.0 + score.1 > 0)
            .count();
        let scores_local = paths.iter().take_while(|(_, score)| score.0 > 0).count();
        let limit = MAX_FILES.min(direct + 4);
        self.omitted = paths.len().saturating_sub(limit);
        let queries: Vec<_> = paths
            .into_iter()
            .take(limit)
            .map(|(path, _)| path)
            .collect();
        let files: Vec<_> = stored
            .path_hashes
            .keys()
            .filter(|path| typescript(path))
            .collect();
        // Include all eligible paths so a newly added import target also invalidates the batch.
        let inputs =
            cgrx_core::canonical_hash(&(&queries, &files)).expect("serializable compiler inputs");
        if self.inputs == Some(inputs)
            && self
                .dependencies
                .iter()
                .all(|(path, hash)| stored.path_hashes.get(path) == Some(hash))
        {
            return false;
        }
        let check = |queries: &[&str]| -> Result<_, String> {
            if files.len() > 20_000 {
                return Err("TypeScript manifest exceeds the file limit".into());
            }
            let python = python_outside_root(root).ok_or("python3 unavailable outside root")?;
            let request = serde_json::to_vec(&json!({"files":files,"queries":queries}))
                .map_err(|error| error.to_string())?;
            if request.len() > 4 * 1024 * 1024 {
                return Err("TypeScript manifest exceeds the byte limit".into());
            }
            let report = run_helper(&python, root, &["--batch-calls"], &request)?;
            resolve_batch(report, stored, queries)
        };
        let batch = if queries.is_empty() {
            BatchCalls::default()
        } else {
            check(&queries)
                .or_else(|err| {
                    let local = scores_local.min(queries.len());
                    if local == 0 || local == queries.len() {
                        return Err(err);
                    }
                    let mut recovered = check(&queries[..local])?;
                    recovered.failed += queries.len() - local;
                    Ok(recovered)
                })
                .unwrap_or_else(|_: String| BatchCalls {
                    failed: queries.len(),
                    ..BatchCalls::default()
                })
        };
        self.inputs = (batch.failed == 0).then_some(inputs);
        self.dependencies = batch.dependencies;
        self.files = queries.len() - batch.failed;
        self.failures = batch.failed;
        self.edges = batch.edges;
        let old = self.digest;
        self.digest = (!self.edges.is_empty()).then(|| {
            cgrx_core::canonical_hash(&(&self.dependencies, &self.edges))
                .expect("serializable compiler edges")
        });
        old != self.digest
    }

    pub(super) fn apply(&self, stored: &mut StoredIndex) {
        stored.arcs.extend_from_slice(&self.edges);
    }
}

impl Runtime {
    pub fn auto_compiler_status(&self) -> Value {
        let c = &self.auto_calls;
        json!({"enabled":c.initialized,"files":c.files,"edges":c.edges.len(),"failed":c.failures,"omitted":c.omitted})
    }
    pub fn index_compiler_calls(
        root: &Path,
        state: &Path,
        path: &str,
    ) -> Result<IndexReport, String> {
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let index = call_index(&root, path, read_source(&root, path)?)?;
        let artifact = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
        scip::write_message_to_file(artifact.path(), index).map_err(|e| e.to_string())?;
        Self::index_with_scip(&root, state, artifact.path()).map_err(|e| e.to_string())
    }
}
