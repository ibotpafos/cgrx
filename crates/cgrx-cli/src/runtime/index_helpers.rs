//! Index construction: index_source function for building the index from git.
//!
//! Extracted from impl Runtime as a standalone function (no self dependency).

use std::collections::BTreeMap;
use std::path::Path;
use std::{fs, io};

use cgrx_core::Hash32;
use cgrx_languages::pack_for_path;

use cgrx_cgcr::CoverageMetadata;

pub(super) mod shared_cache;

// Preserve the ordered JSON array and bound temporary row buffers per batch.
pub(super) fn serialize_rows<T: serde::Serialize + Sync, S: serde::Serializer>(
    rows: &[T],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use rayon::prelude::*;
    use serde::Serialize;
    use serde::ser::{Error, SerializeSeq};
    const BATCH: usize = 8192;
    if rows.len() < BATCH {
        return rows.serialize(serializer);
    }
    let pool = super::extraction::worker_pool().map_err(S::Error::custom)?;
    let mut seq = serializer.serialize_seq(Some(rows.len()))?;
    for batch in rows.chunks(BATCH) {
        let encoded = pool
            .install(|| {
                batch
                    .par_iter()
                    .map(serde_json::value::to_raw_value)
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(S::Error::custom)?;
        for row in encoded {
            seq.serialize_element(&row)?;
        }
    }
    seq.end()
}

#[test]
fn parallel_rows_preserve_json_order_and_escaping_across_batches() {
    #[derive(serde::Serialize)]
    struct Rows(#[serde(serialize_with = "serialize_rows")] Vec<(usize, &'static str)>);
    let rows = Rows((0..17000).map(|i| (i, "кириллица\n\"")).collect());
    assert_eq!(
        serde_json::to_vec(&rows).unwrap(),
        serde_json::to_vec(&rows.0).unwrap()
    );
}

use super::arc_resolution::{go_module_name, rebuild_with_paths};
use super::extraction::{extract_sources_parallel, worker_pool};
use super::git_helpers::{
    GitBlobBatch, UNBORN_REVISION, managed_base_revision, parse_committed_tree,
};
use super::git_helpers::{git_bytes, git_text, store_writer_error};
use super::helpers::generation_id_with_semantic;
use super::refactors::rebuild_similarity_index;
use super::scan_helpers::refresh_proof_gaps;
use super::ts_helpers::{is_ts_inventory_path, is_ts_resolution_config, scan_ts_inventory};
use super::{
    EDGES_SEGMENT, EXTRACTION_REVISION, GenerationWriter, IndexReport, NODES_SEGMENT, RepoSnapshot,
    RuntimeError, StoredIndex, StoredTsFileFacts, TERMS_MARKER, TERMS_SEGMENT, TsResolutionConfig,
    open_current_index,
};

/// Extraction runs in bounded batches so indexing never retains every
/// source file's bytes at once (many files x the per-file cap would OOM).
const EXTRACTION_BATCH_FILES: usize = 128;
const EXTRACTION_BATCH_BYTES: usize = 64 * 1024 * 1024;

#[allow(clippy::too_many_arguments)]
fn absorb_extracted(
    extracted_sources: Vec<super::extraction::ExtractedSource>,
    path_hashes: &mut BTreeMap<String, Hash32>,
    rust_files: &mut BTreeMap<String, cgrx_languages::RustFileFacts>,
    python_files: &mut BTreeMap<String, super::StoredPythonFileFacts>,
    ts_files: &mut BTreeMap<String, StoredTsFileFacts>,
    documents: &mut Vec<super::StoredDocument>,
    parser_error_ranges: &mut Vec<cgrx_cgcr::SourceRange>,
    dynamic_dispatch: &mut Vec<String>,
) {
    for source in extracted_sources {
        path_hashes.insert(source.relative.clone(), source.hash);
        let extracted = source.extracted;
        if let Some(facts) = extracted.rust_file {
            rust_files.insert(source.relative.clone(), facts);
        }
        if let Some(facts) = extracted.python_file {
            python_files.insert(
                source.relative.clone(),
                super::StoredPythonFileFacts {
                    source_hash: source.hash,
                    facts,
                },
            );
        }
        if let Some(facts) = extracted.ts_file {
            ts_files.insert(
                source.relative.clone(),
                StoredTsFileFacts {
                    source_hash: source.hash,
                    facts,
                    inventory_only: false,
                },
            );
        }
        documents.extend(extracted.documents);
        parser_error_ranges.extend(extracted.parser_error_ranges);
        dynamic_dispatch.extend(extracted.dynamic_dispatch);
    }
}

pub(super) fn index_source(
    root: &Path,
    state: &Path,
    committed_head: bool,
    scip_index: Option<&Path>,
    expected_scip_hash: Option<Hash32>,
) -> Result<(IndexReport, Option<StoredIndex>), RuntimeError> {
    let root = root
        .canonicalize()
        .map_err(|error| RuntimeError::new("root", error.to_string()))?;
    let revision = if committed_head {
        managed_base_revision(&root)?
    } else {
        git_text(&root, &["rev-parse", "HEAD"])?
    };
    let unborn = revision == UNBORN_REVISION;
    if unborn && scip_index.is_some() {
        return Err(RuntimeError::new(
            "cgrx.scip_unavailable",
            "compiler evidence requires a committed base revision",
        ));
    }
    let status = if committed_head {
        Vec::new()
    } else {
        git_bytes(
            &root,
            &["status", "--porcelain=v1", "--untracked-files=all"],
        )?
    };
    if !committed_head && !status.is_empty() {
        return Err(RuntimeError::new(
            "dirty_worktree",
            "runtime indexing requires committed HEAD content",
        ));
    }
    let working_tree_digest =
        Hash32(*blake3::hash(if committed_head { &[] } else { &status }).as_bytes());
    let scip_bytes = scip_index
        .map(super::scip_resolution::read_index)
        .transpose()?;
    let scip_input_hash = scip_bytes
        .as_deref()
        .map(|bytes| Hash32(*blake3::hash(bytes).as_bytes()));
    if let Some(expected) = expected_scip_hash
        && scip_input_hash != Some(expected)
    {
        return Err(RuntimeError::new(
            "scip_changed_during_read",
            "compiler index changed before import; retry after generation finishes",
        ));
    }
    let scip_hash = scip_bytes
        .as_deref()
        .map(super::scip_resolution::semantic_hash);
    let replacements = (committed_head && !unborn && std::env::var_os("CGRX_GIT").is_none())
        .then(|| git_replacements(&root))
        .transpose()?;
    let generation_input = match &replacements {
        Some(refs) if !refs.is_empty() => {
            let mut hash = blake3::Hasher::new();
            hash.update(b"cgrx.git-replacements\0");
            hash.update(refs);
            if let Some(scip) = scip_hash {
                hash.update(&scip.0);
            }
            Some(Hash32(*hash.finalize().as_bytes()))
        }
        _ => scip_hash,
    };
    let graph_generation = generation_id_with_semantic(&revision, generation_input);
    let snapshot = RepoSnapshot {
        repo_revision: revision,
        working_tree_digest,
        graph_generation,
    };
    let check_input = || {
        // The strict CLI index still reads the worktree (including TypeScript
        // inventory). Only managed construction is based on immutable Git blobs.
        if !committed_head {
            return Ok(());
        }
        if let Some(path) = scip_index {
            let bytes = super::scip_resolution::read_index(path)?;
            if Some(Hash32(*blake3::hash(&bytes).as_bytes())) != scip_input_hash {
                return Err(RuntimeError::new(
                    "scip_changed_during_read",
                    "compiler index changed during construction; retry",
                ));
            }
        }
        if managed_base_revision(&root)? != snapshot.repo_revision
            || (replacements.is_some() && Some(git_replacements(&root)?) != replacements)
        {
            return Err(RuntimeError::new(
                "index_input_changed",
                "Git inputs changed during index construction; retry",
            ));
        }
        Ok(())
    };
    if let Some(stored) = open_current_index(state, &snapshot) {
        check_input()?;
        let report = IndexReport {
            snapshot,
            index_input_bytes: stored.index_input_bytes,
            indexed_files: stored.indexed_files,
            scip_edges: stored.scip_edges,
        };
        return Ok((report, committed_head.then_some(stored)));
    }
    // Only the usual immutable Git identity may participate in shared caching.
    let cache = replacements
        .as_ref()
        .filter(|refs| refs.is_empty())
        .and_then(|_| shared_cache::Cache::for_repo(&root));
    let compiler_cache = cache
        .as_ref()
        .filter(|_| scip_hash.is_some())
        .and_then(|_| shared_cache::Cache::for_worktree(&root));
    let tree_id = |rev: &str| {
        git_text(
            &root,
            &[
                "--no-replace-objects",
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{rev}^{{tree}}"),
            ],
        )
        .ok()
    };
    let graph_key = (|| {
        let native_cache = cache.as_ref()?;
        let tree = tree_id(&snapshot.repo_revision)?;
        let (owner, key) = if let Some(hash) = scip_hash {
            let owner = compiler_cache.as_ref()?;
            (owner, owner.compiler_key(&root, &tree, hash))
        } else {
            (native_cache, native_cache.graph_key(&tree))
        };
        Some((owner, key, tree))
    })();
    let cached = graph_key.as_ref().and_then(|(owner, path, tree)| {
        let mut nodes = owner.read(path)?;
        let mut stored: StoredIndex = serde_json::from_slice(&nodes).ok()?;
        if stored.extraction_revision != EXTRACTION_REVISION
            || !stored.similarity_index.is_current()
            || stored.scip_input_hash != scip_input_hash
            || !stored.scip_policy_is_current()
            || stored.snapshot.working_tree_digest != snapshot.working_tree_digest
        {
            return None;
        }
        if stored.snapshot != snapshot {
            if tree_id(&stored.snapshot.repo_revision)?.as_str() != tree {
                return None;
            }
            stored.snapshot = snapshot.clone();
            nodes = serde_json::to_vec(&stored).ok()?;
        }
        Some((stored, nodes))
    });
    let (stored, nodes) = if let Some(cached) = cached {
        cached
    } else {
        let mut stored = build_source_index(
            &root,
            snapshot.clone(),
            committed_head,
            scip_bytes.as_deref().zip(scip_input_hash),
            None,
            cache.as_ref(),
        )?;
        rebuild_similarity_index(&mut stored);
        let nodes = serde_json::to_vec(&stored)
            .map_err(|error| RuntimeError::new("serialize", error.to_string()))?;
        if let Some((owner, path, _)) = graph_key {
            owner.write(&path, &nodes);
        }
        for cache in [cache.as_ref(), compiler_cache.as_ref()]
            .into_iter()
            .flatten()
        {
            cache.maintain();
        }
        (stored, nodes)
    };
    let segments: [(&str, &[u8]); 3] = [
        (NODES_SEGMENT, &nodes),
        (EDGES_SEGMENT, b"[]"),
        (TERMS_SEGMENT, TERMS_MARKER),
    ];
    let check_input = || check_input().map_err(io::Error::other);
    let publication_error = |code, error: io::Error| {
        if let Some(input) = error
            .get_ref()
            .and_then(|cause| cause.downcast_ref::<RuntimeError>())
        {
            input.clone()
        } else {
            store_writer_error(code, error)
        }
    };
    let report = IndexReport {
        snapshot: snapshot.clone(),
        index_input_bytes: stored.index_input_bytes,
        indexed_files: stored.indexed_files,
        scip_edges: stored.scip_edges,
    };
    // Report-only indexing can release the graph while its serialized bytes
    // are published. Join before returning, including on publication errors.
    let mut retained = Some(stored);
    let pool = worker_pool()?;
    pool.in_place_scope(|scope| {
        if !committed_head {
            let discard = retained.take();
            scope.spawn(move |_| drop(discard));
        }
        match GenerationWriter::begin(state, snapshot.clone()) {
            Ok(mut writer) => {
                for (name, bytes) in segments {
                    pool.install(|| writer.write_segment(name, bytes))
                        .map_err(|error| RuntimeError::new("store_write", error.to_string()))?;
                }
                writer
                    .validate()
                    .map_err(|error| RuntimeError::new("store_validate", error.to_string()))?;
                writer
                    .publish_if(check_input)
                    .map_err(|error| publication_error("store_publish", error))?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                GenerationWriter::reactivate_if(state, &snapshot, &segments, check_input)
                    .map_err(|error| publication_error("store_reactivate", error))?;
            }
            Err(error) => return Err(store_writer_error("store_begin", error)),
        }
        Ok((report, retained))
    })
}

#[test]
fn committed_index_hit_retains_the_verified_graph_for_open() {
    let repo = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let root = repo.path();
    git_text(root, &["init", "-q"]).unwrap();
    let (built, _) = index_source(root, state.path(), true, None, None).unwrap();
    let (reused, graph) = index_source(root, state.path(), true, None, None).unwrap();
    assert_eq!(built.snapshot, reused.snapshot);
    assert!(
        graph.is_some(),
        "opening a cache hit must not reread the graph"
    );
}

fn git_replacements(root: &Path) -> Result<Vec<u8>, RuntimeError> {
    git_bytes(root, &["replace", "--format=long", "--list"])
}

pub(super) fn review_cache(
    root: &Path,
    revision: &str,
    live: Option<&RepoSnapshot>,
) -> Option<(shared_cache::Cache, std::path::PathBuf)> {
    if std::env::var_os("CGRX_GIT").is_some() || !git_replacements(root).ok()?.is_empty() {
        return None;
    }
    let cache = shared_cache::Cache::for_repo(root)?;
    let key = match live {
        Some(snapshot) => blake3::hash(&serde_json::to_vec(snapshot).ok()?)
            .to_hex()
            .to_string(),
        None => "none".to_owned(),
    };
    let path = cache.graph_key(&format!("review-v1-{revision}-{key}"));
    Some((cache, path))
}

/// Build an isolated historical graph from immutable Git blobs. This neither
/// checks out files nor publishes to the live HEAD index or project memory.
pub(super) fn committed_index(
    root: &Path,
    revision: &str,
    paths: Option<&std::collections::BTreeSet<String>>,
) -> Result<StoredIndex, RuntimeError> {
    let snapshot = RepoSnapshot {
        repo_revision: revision.to_owned(),
        working_tree_digest: Hash32(*blake3::hash(&[]).as_bytes()),
        graph_generation: generation_id_with_semantic(revision, None),
    };
    let cache = review_cache(root, revision, None).map(|pair| pair.0);
    let mut stored = build_source_index(root, snapshot, true, None, paths, cache.as_ref())?;
    super::Runtime::prepare_query_index(&mut stored);
    Ok(stored)
}

fn build_source_index(
    root: &Path,
    snapshot: RepoSnapshot,
    committed_head: bool,
    scip: Option<(&[u8], Hash32)>,
    selected: Option<&std::collections::BTreeSet<String>>,
    cache: Option<&shared_cache::Cache>,
) -> Result<StoredIndex, RuntimeError> {
    let revision = &snapshot.repo_revision;
    let unborn = revision == UNBORN_REVISION;
    let committed_objects = if committed_head && !unborn {
        let args = [
            "--no-replace-objects",
            "ls-tree",
            "-r",
            "-z",
            revision,
            "--",
        ];
        parse_committed_tree(&git_bytes(
            root,
            if cache.is_some() { &args } else { &args[1..] },
        )?)?
    } else {
        BTreeMap::new()
    };
    let mut paths: Vec<_> = if committed_head {
        committed_objects
            .keys()
            .filter(|p| selected.is_none_or(|set| set.contains(*p)))
            .cloned()
            .collect()
    } else {
        git_bytes(root, &["ls-files", "-z"])?
            .split(|byte| *byte == 0)
            .filter(|value| !value.is_empty())
            .map(|value| String::from_utf8_lossy(value).into_owned())
            .collect()
    };
    paths.sort();
    let mut documents = Vec::new();
    let mut path_hashes = BTreeMap::new();
    let mut parser_error_ranges = Vec::new();
    let mut dynamic_dispatch = Vec::new();
    let mut excluded_paths = Vec::new();
    let mut index_input_bytes = 0_u64;
    let mut blob_batch = (committed_head && !unborn)
        .then(|| GitBlobBatch::spawn(root, cache.is_none()))
        .transpose()?;
    let mut sources = Vec::new();
    let mut buffered_bytes = 0_usize;
    let mut indexed_files = 0_u64;
    let mut go_modules = BTreeMap::new();
    let mut cargo_manifests = BTreeMap::new();
    let mut rust_files = BTreeMap::new();
    let mut python_files = BTreeMap::new();
    let mut ts_files = BTreeMap::new();
    let mut ts_resolution_configs = BTreeMap::new();
    // Config bytes read from the committed tree, so committed-head indexing
    // resolves `extends`/`paths` exactly like a live refresh instead of
    // falling back to the legacy policy that drops cross-file TS call arcs.
    let mut committed_configs: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for relative in paths {
        let relative_path = Path::new(&relative);
        let is_go_module = relative_path
            .file_name()
            .is_some_and(|name| name == "go.mod");
        let is_cargo = relative_path.file_name().is_some_and(|n| n == "Cargo.toml");
        let is_ts_inventory = is_ts_inventory_path(relative_path);
        let file_only = super::file_only_path(relative_path);
        if pack_for_path(relative_path).is_none()
            && !is_go_module
            && !is_cargo
            && !is_ts_inventory
            && !file_only
        {
            excluded_paths.push(relative);
            continue;
        }
        let source = if committed_head {
            let object = committed_objects.get(&relative).ok_or_else(|| {
                RuntimeError::new("git_tree", format!("missing object for {relative}"))
            })?;
            match blob_batch
                .as_mut()
                .expect("committed indexing has a blob batch")
                .read_blob_limited(object, super::MAX_INDEXED_SOURCE_BYTES as usize)?
            {
                Some(source) => source,
                None => {
                    excluded_paths.push(relative);
                    continue;
                }
            }
        } else {
            let absolute = root.join(relative_path);
            if file_only && (absolute.is_symlink() || !super::readable_indexed_file(&absolute)) {
                excluded_paths.push(relative);
                continue;
            }
            let metadata = fs::metadata(&absolute)
                .map_err(|error| RuntimeError::new("source_read", error.to_string()))?;
            if metadata.len() > super::MAX_INDEXED_SOURCE_BYTES {
                excluded_paths.push(relative);
                continue;
            }
            fs::read(&absolute)
                .map_err(|error| RuntimeError::new("source_read", error.to_string()))?
        };
        if file_only {
            path_hashes.insert(relative.clone(), Hash32(*blake3::hash(&source).as_bytes()));
            excluded_paths.push(relative);
            continue;
        }
        if is_cargo {
            let directory = relative_path
                .parent()
                .unwrap_or(Path::new(""))
                .to_string_lossy()
                .into_owned();
            path_hashes.insert(relative.clone(), Hash32(*blake3::hash(&source).as_bytes()));
            cargo_manifests.insert(directory, String::from_utf8(source).unwrap_or_default());
            excluded_paths.push(relative);
            continue;
        }
        if is_go_module {
            let directory = relative_path
                .parent()
                .unwrap_or(Path::new(""))
                .to_string_lossy()
                .into_owned();
            // Empty values retain invalid/unsupported nested-module boundaries.
            go_modules.insert(directory, go_module_name(&source).unwrap_or_default());
            path_hashes.insert(relative.clone(), Hash32(*blake3::hash(&source).as_bytes()));
            excluded_paths.push(relative);
            continue;
        }
        if is_ts_inventory && pack_for_path(relative_path).is_none() {
            let hash = Hash32(*blake3::hash(&source).as_bytes());
            path_hashes.insert(relative.clone(), hash);
            ts_files.insert(
                relative.clone(),
                StoredTsFileFacts {
                    source_hash: hash,
                    facts: super::ts_helpers::inventory_facts(&relative, &source),
                    inventory_only: true,
                },
            );
            if is_ts_resolution_config(relative_path) {
                ts_resolution_configs.insert(relative.clone(), TsResolutionConfig::legacy(&source));
            }
            if committed_head
                && relative_path
                    .extension()
                    .is_some_and(|extension| extension == "json")
            {
                committed_configs.insert(relative.clone(), source.clone());
            }
            excluded_paths.push(relative);
            continue;
        }
        index_input_bytes = index_input_bytes
            .checked_add(source.len() as u64)
            .ok_or_else(|| RuntimeError::new("overflow", "index byte counter overflow"))?;
        buffered_bytes += source.len();
        indexed_files += 1;
        sources.push((relative, source));
        if sources.len() >= EXTRACTION_BATCH_FILES || buffered_bytes >= EXTRACTION_BATCH_BYTES {
            absorb_extracted(
                extract_sources_parallel(&sources, cache)?,
                &mut path_hashes,
                &mut rust_files,
                &mut python_files,
                &mut ts_files,
                &mut documents,
                &mut parser_error_ranges,
                &mut dynamic_dispatch,
            );
            sources.clear();
            buffered_bytes = 0;
        }
    }
    if let Some(batch) = blob_batch {
        batch.finish()?;
    }
    if !sources.is_empty() {
        absorb_extracted(
            extract_sources_parallel(&sources, cache)?,
            &mut path_hashes,
            &mut rust_files,
            &mut python_files,
            &mut ts_files,
            &mut documents,
            &mut parser_error_ranges,
            &mut dynamic_dispatch,
        );
    }
    if !committed_head {
        let (_, invalid_ts_sources) = scan_ts_inventory(
            root,
            &mut path_hashes,
            &mut ts_files,
            &mut ts_resolution_configs,
        )?;
        if !invalid_ts_sources.is_empty() {
            return Err(RuntimeError::new(
                "source_changed",
                "TypeScript source changed identity during coherent indexing",
            ));
        }
    } else if !committed_configs.is_empty() {
        let candidates: std::collections::BTreeSet<String> =
            committed_configs.keys().cloned().collect();
        let mut directory_cache = super::ts_helpers::TsDirectoryCache::default();
        let (collected, _, _) = super::ts_config::collect_with_sources(
            root,
            &candidates,
            &mut directory_cache,
            Some(&committed_configs),
        );
        ts_resolution_configs = collected;
    }
    use rayon::prelude::*;
    worker_pool()?.install(|| {
        documents.par_sort_by(|left, right| {
            (&left.path, left.span_start, left.node_id).cmp(&(
                &right.path,
                right.span_start,
                right.node_id,
            ))
        })
    });
    documents.dedup_by_key(|document| document.node_id);
    let mut arcs = rebuild_with_paths(
        &documents,
        &path_hashes,
        &go_modules,
        &cargo_manifests,
        &rust_files,
        &ts_files,
        &ts_resolution_configs,
        &mut Default::default(),
        true,
    );
    let scip_edges = if let Some((bytes, _)) = scip {
        let imported = super::scip_resolution::resolve(bytes, &sources, &documents, &path_hashes)?;
        let count = imported.len() as u64;
        arcs.extend(imported);
        count
    } else {
        0
    };

    arcs.extend(super::containment::syntax_containment_arcs(
        &documents,
        &path_hashes,
    ));
    arcs.sort_unstable();
    arcs.dedup();

    parser_error_ranges.sort();
    parser_error_ranges.dedup();
    dynamic_dispatch.sort();
    dynamic_dispatch.dedup();
    let mut stored = StoredIndex {
        extraction_revision: EXTRACTION_REVISION,
        cargo_manifests,
        rust_files,
        python_files,
        ts_files,
        ts_resolution_configs,
        go_modules,
        snapshot: snapshot.clone(),
        index_input_bytes,
        indexed_files,
        scip_edges,
        scip_resolution_revision: scip.map(|_| super::scip_resolution::RESOLUTION_REVISION),
        scip_input_hash: scip.map(|(_, hash)| hash),
        path_hashes,
        documents,
        arcs,
        query_index: Default::default(),
        similarity_index: Default::default(),
        coverage: CoverageMetadata {
            excluded_paths,
            parser_error_ranges,
            dynamic_dispatch,
            ..CoverageMetadata::default()
        },
    };
    refresh_proof_gaps(&mut stored);
    Ok(stored)
}

#[test]
fn shared_cache_reuses_only_matching_inputs_and_recovers_from_corruption() {
    let directory = tempfile::tempdir().unwrap();
    let cache = shared_cache::Cache::new(directory.path());
    let first = cache.parse_key("src/a.rs", blake3::hash(b"fn a() {}"));
    let edited = cache.parse_key("src/a.rs", blake3::hash(b"fn b() {}"));
    let renamed = cache.parse_key("src/b.rs", blake3::hash(b"fn a() {}"));
    cache.write(&first, b"facts");
    assert_eq!(cache.read(&first).as_deref(), Some(b"facts".as_slice()));
    assert!(cache.read(&edited).is_none());
    assert!(cache.read(&renamed).is_none());
    fs::write(&first, b"corrupt").unwrap();
    assert!(cache.read(&first).is_none());
    cache.write(&first, b"recovered");
    assert_eq!(cache.read(&first).as_deref(), Some(b"recovered".as_slice()));
}

#[test]
fn historical_baseline_reuses_checked_metadata() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    git_bytes(root, &["init", "-q"]).unwrap();
    fs::write(root.join("lib.rs"), "fn a() {} fn b() { a(); }").unwrap();
    git_bytes(root, &["add", "."]).unwrap();
    git_bytes(
        root,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.org",
            "commit",
            "-qm",
            "test",
        ],
    )
    .unwrap();
    let rev = git_text(root, &["rev-parse", "HEAD"]).unwrap();
    let key = shared_cache::Cache::for_repo(root)
        .unwrap()
        .graph_key(&format!("review-v1-{rev}-none"));
    let read = || super::Runtime::risk_baseline_at_commit(root, &rev).unwrap();
    assert_eq!(read().revision(), rev);
    assert!(key.is_file());
    assert_eq!(read().revision(), rev);
    fs::write(&key, b"broken").unwrap();
    assert_eq!(read().revision(), rev);
    assert!(fs::metadata(key).unwrap().len() > 6);
}

#[test]
fn managed_cache_preserves_committed_graph_and_invalidates_changed_inputs() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path();
    let git = |args: &[&str]| git_bytes(root, args).unwrap();
    git(&["init", "-q"]);
    git(&["config", "user.name", "CGRX Test"]);
    git(&["config", "user.email", "test@example.invalid"]);
    fs::write(root.join("lib.rs"), "pub fn original() {}").unwrap();
    fs::write(root.join("other.rs"), "pub fn unchanged() {}").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "initial"]);
    let build = || {
        let state = tempfile::tempdir().unwrap();
        index_source(root, state.path(), true, None, None)
            .unwrap()
            .1
            .unwrap()
    };
    let cold = build();
    let cache = shared_cache::Cache::for_repo(root).unwrap();
    let graph = cache.graph_key(&git_text(root, &["rev-parse", "HEAD^{tree}"]).unwrap());
    assert!(cache.read(&graph).is_some());
    git(&["commit", "--allow-empty", "-qm", "same tree"]);
    let mut rebased = build();
    assert_ne!(rebased.snapshot.repo_revision, cold.snapshot.repo_revision);
    assert_eq!(fs::read_dir(graph.parent().unwrap()).unwrap().count(), 1);
    rebased.snapshot = cold.snapshot.clone();
    assert_eq!(cold, rebased);
    git(&["reset", "--soft", &cold.snapshot.repo_revision]);
    let unchanged = cache.parse_key("other.rs", blake3::hash(b"pub fn unchanged() {}"));
    assert!(cache.read(&unchanged).is_some());

    fs::write(root.join("lib.rs"), "pub fn edited() {}").unwrap();
    assert_eq!(cold, build());
    assert!(
        !cache
            .parse_key("lib.rs", blake3::hash(b"pub fn edited() {}"))
            .exists()
    );

    // Force extraction to load the cached facts after discarding the graph.
    fs::remove_file(graph).unwrap();
    assert_eq!(cold, build());

    let original_blob = git_text(root, &["rev-parse", "HEAD:lib.rs"]).unwrap();
    let edited_blob = git_text(root, &["hash-object", "-w", "lib.rs"]).unwrap();
    let active = tempfile::tempdir().unwrap();
    let before = index_source(root, active.path(), true, None, None)
        .unwrap()
        .0;
    git(&["replace", &original_blob, &edited_blob]);
    let (replaced, graph) = index_source(root, active.path(), true, None, None).unwrap();
    assert_ne!(
        replaced.snapshot.graph_generation,
        before.snapshot.graph_generation
    );
    assert_ne!(
        cold.path_hashes["lib.rs"],
        graph.unwrap().path_hashes["lib.rs"]
    );
    git(&["replace", "-d", &original_blob]);
    assert_eq!(
        before.snapshot,
        index_source(root, active.path(), true, None, None)
            .unwrap()
            .0
            .snapshot
    );
    assert_eq!(cold, build());

    git(&["add", "lib.rs"]);
    git(&["commit", "-qm", "edit"]);
    let updated = build();
    assert_ne!(cold.path_hashes["lib.rs"], updated.path_hashes["lib.rs"]);
    assert_eq!(
        cold.path_hashes["other.rs"],
        updated.path_hashes["other.rs"]
    );
    assert!(
        updated
            .documents
            .iter()
            .any(|doc| doc.qualified_name == "edited")
    );
    assert!(
        !updated
            .documents
            .iter()
            .any(|doc| doc.qualified_name == "original")
    );
}

#[test]
fn linked_worktrees_share_native_base_and_keep_compiler_graph_local() {
    let repo = tempfile::tempdir().unwrap();
    let root = repo.path().join("base");
    let linked = repo.path().join("linked");
    fs::create_dir(&root).unwrap();
    let git = |args: &[&str]| git_bytes(&root, args).unwrap();
    git(&["init", "-q"]);
    git(&["config", "user.name", "CGRX Test"]);
    git(&["config", "user.email", "test@example.invalid"]);
    fs::write(root.join("lib.ts"), "export function base() {}\n").unwrap();
    fs::write(
        root.join("other.ts"),
        "import { base } from './lib';\nexport function shared() { base(); }\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "initial"]);
    git(&["worktree", "add", "-qb", "linked", linked.to_str().unwrap()]);
    let build = |dir: &Path, scip: Option<&Path>| {
        let state = tempfile::tempdir().unwrap();
        index_source(dir, state.path(), true, scip, None)
            .unwrap()
            .1
            .unwrap()
    };
    let original = build(&root, None);
    let target = original
        .documents
        .iter()
        .find(|doc| doc.provenance == "SYNTAX" && doc.qualified_name == "base")
        .unwrap()
        .node_id;
    assert!(
        original
            .arcs
            .iter()
            .any(|arc| arc.target == target && arc.kind == cgrx_core::RelationKind::Calls)
    );
    assert_eq!(build(&linked, None), original);
    let tree = git_text(&root, &["rev-parse", "HEAD^{tree}"]).unwrap();
    assert_eq!(
        shared_cache::Cache::for_repo(&root)
            .unwrap()
            .graph_key(&tree),
        shared_cache::Cache::for_repo(&linked)
            .unwrap()
            .graph_key(&tree),
    );
    let compiler = repo.path().join("test.scip");
    fs::write(&compiler, []).unwrap();
    let semantic = build(&root, Some(&compiler));
    let semantic_hash = super::scip_resolution::semantic_hash(&[]);
    let compiler_key = |dir: &Path| {
        let dir = dir.canonicalize().unwrap();
        let cache = shared_cache::Cache::for_worktree(&dir).unwrap();
        cache.compiler_key(&dir, &tree, semantic_hash)
    };
    let cached = compiler_key(&root);
    assert!(
        shared_cache::Cache::for_worktree(&root)
            .unwrap()
            .read(&cached)
            .is_some()
    );
    assert!(!compiler_key(&linked).exists());
    git(&["commit", "--allow-empty", "-qm", "same compiler inputs"]);
    let mut reused = build(&root, Some(&compiler));
    assert_ne!(reused.snapshot, semantic.snapshot);
    reused.snapshot = semantic.snapshot.clone();
    assert_eq!(reused, semantic);
    assert_eq!(fs::read_dir(cached.parent().unwrap()).unwrap().count(), 1);

    fs::remove_file(linked.join("lib.ts")).unwrap();
    fs::write(linked.join("new.ts"), "export function branch() {}\n").unwrap();
    git_bytes(&linked, &["add", "-A"]).unwrap();
    git_bytes(&linked, &["commit", "-qm", "branch delta"]).unwrap();
    let changed = build(&linked, None);
    assert_eq!(
        changed.path_hashes["other.ts"],
        original.path_hashes["other.ts"]
    );
    assert!(changed.arcs.iter().all(|arc| arc.target != target));
    assert!(!changed.path_hashes.contains_key("lib.ts"));
    assert!(changed.path_hashes.contains_key("new.ts"));
    assert!(!build(&root, None).path_hashes.contains_key("new.ts"));
}
