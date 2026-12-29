mod arc_resolution;
mod architecture;
mod ast_search;
mod check_helpers;
mod compiler_evidence;
mod config;
mod containment;
mod edit_distance;
mod extraction;
mod frameworks;
mod git_helpers;
mod graph_query;
mod graph_view;
mod helpers;
mod index_helpers;
mod javascript_resolution;
mod memory_snapshot;
pub use memory_snapshot::MemorySnapshotReader;
mod intelligence;
mod observations;
mod orient_helpers;
mod papr;
mod php_resolution;
mod python_import_resolution;
pub mod quality;
mod refactors;
mod risks;
mod scan_helpers;
mod scip_resolution;
pub mod security;
mod stored_text;
mod swift_compiler;
mod swift_resolution;
mod target_types;
mod task_context;
mod task_semantic;
mod task_terms;
mod task_vectors;
#[cfg(test)]
mod tests;
mod ts_config;
mod ts_delta;
mod ts_dependency_resolution;
mod ts_helpers;

use arc_resolution::go_module_name;
#[cfg(test)]
use arc_resolution::rebuild_arcs_with_cargo;
use check_helpers::check_index_coverage as check_index_impl;
pub use config::RuntimeConfig;
use extraction::extract_path;
use git_helpers::{
    coverage_for_scope, coverage_for_scope_with_matcher, coverage_gap_count, coverage_gap_page,
    dynamic_dispatch_path, git_bytes, refresh_status,
};
pub use graph_view::{GraphDirection, GraphViewRequest};
pub use observations::{
    ImportRuntimeEvidenceReport, RuntimeEvidenceFormat, RuntimeInsight, RuntimeInsightsReport,
};
use orient_helpers::{
    definition_body_ids, exact_symbol_ids, graph_evidence_ids, neighbor_map, task_evidence_ids,
};
pub use risks::{RiskBaseline, TestCaseResult, TestOutcome, TestRunRecord};
use scan_helpers::{
    ScopedQuery, changed_paths, crosses_nested_git_boundary, definitive_stored_arcs,
    expand_untracked_directories, normalize_stored, rebuild_refreshed_arcs, working_tree_digest,
};
use target_types::{
    GoFieldTarget, GoLocalConstructorTarget, GoReceiverTarget, JavaConstructorTarget,
    RustParameterTarget, RustSelfTarget, TsLexicalTarget,
};
use ts_config::TsResolutionConfig;
use ts_helpers::{
    is_ts_inventory_path, is_ts_resolution_config, remove_path, source_fingerprint,
    ts_config_modules, ts_config_supported_for, ts_path_is_plain, ts_resolution_config_supported,
};
#[cfg(test)]
use ts_helpers::{scan_ts_inventory, scan_ts_inventory_cached, store_ts_presence_blocker};

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, Weak};

use cgrx_capsule::{EvidencePacker, EvidenceRecord, PackInput, Tokenizer};
#[cfg(test)]
use cgrx_cgcr::SourceRange;
use cgrx_cgcr::{
    CgcrEngine, CompileRequest, CompiledContext, CostTable, CoverageMetadata, ObligationCompiler,
    ObligationSet, Probe, ProbeError, ProbeFact, ProbeOracle, RemainingBudget, ResolvedAnchor,
};
use cgrx_core::{ByteRange, EdgeEvidence, Hash32, QueryRequest, RelationKind, RepoSnapshot, Scope};
#[cfg(test)]
use cgrx_core::{ConfidenceClass, ResolverClass};
use cgrx_languages::ts_imports::TsFileFacts;
use cgrx_languages::{Span, pack_for_path};
use cgrx_retrieval::{
    Bm25Cache, Candidate, CandidateProvenance, CandidateSet, GraphArc, GraphDocumentRef,
    RetrievalEngine, ScoreComponents, path_in_scope,
};
use cgrx_store::{GenerationReader, GenerationWriter};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

// Read the effective dependency policy, not just this crate's feature flag:
// Cargo may enable an experimental language through another workspace member.
// Revisions through 171 predate default Swift declarations and exact Swift
// dependencies. The legacy Swift feature is now a no-op: use one disjoint
// revision block for its default and feature-unified builds so old caches are
// rebuilt even when HEAD and source bytes are unchanged. Advance the base
// by 16 for a new policy: PHP/JavaScript offsets must never overlap an older
// policy family.
const EXTRACTION_REVISION: u32 =
    333 + if cgrx_languages::EXPERIMENTAL_PHP_ENABLED {
        2
    } else {
        0
    } + if cgrx_languages::EXPERIMENTAL_JAVASCRIPT_ENABLED {
        8
    } else {
        0
    };

const NODES_SEGMENT: &str = "nodes.seg";
const EDGES_SEGMENT: &str = "edges.seg";
const TERMS_SEGMENT: &str = "terms.fst";
const TERMS_MARKER: &[u8] = b"CGRXTERMS1";
#[allow(dead_code)]
const GRAPH_FANOUT_LIMIT: usize = 8;
#[allow(dead_code)]
const UNTRACKED_SCAN_ENTRY_LIMIT: usize = 8192;
/// Per-file read bound for indexing (parity with AST search). A larger file
/// is excluded from the index instead of being loaded whole into memory.
const MAX_INDEXED_SOURCE_BYTES: u64 = 16 * 1024 * 1024;

// Keep file identities for review without claiming symbol coverage.
fn file_only_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("md" | "css")
    )
}

fn readable_indexed_file(absolute: &Path) -> bool {
    fs::metadata(absolute).is_ok_and(|m| m.is_file() && m.len() <= MAX_INDEXED_SOURCE_BYTES)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct IndexReport {
    pub snapshot: RepoSnapshot,
    pub index_input_bytes: u64,
    pub indexed_files: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub scip_edges: u64,
}

const fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OrientReport {
    pub snapshot: RepoSnapshot,
    pub compiled: CompiledContext,
}

#[derive(Clone, Debug)]
pub struct OrientPreparation {
    snapshot: RepoSnapshot,
    candidates: CandidateSet,
    records: Vec<EvidenceRecord>,
    obligations: ObligationSet,
    required_anchors: Vec<u64>,
    allow_disconnected_required_anchors: bool,
    index_input_bytes: u64,
    probe_input_bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeError {
    code: &'static str,
    detail: String,
}

impl RuntimeError {
    fn new(code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }

    pub fn public(code: &'static str, detail: impl Into<String>) -> Self {
        Self::new(code, detail)
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.code
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.detail)
    }
}

impl std::error::Error for RuntimeError {}

// Default metadata is optional on disk; preserve the same decoded revision-3
// document and keep required identity/proof fields unchanged.
fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

// body_fingerprint is defined in helpers.rs

// Index generations keep the existing JSON representation; uncommon language
// details do not occupy space in every retained graph document.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(from = "StoredDocumentWire", into = "StoredDocumentWire")]
struct StoredDocument {
    node_id: u64,
    qualified_name: stored_text::StoredText,
    path: stored_text::StoredText,
    text: stored_text::StoredText,
    search_text: stored_text::StoredText,
    span_start: usize,
    span_end: usize,
    body_start: usize,
    body_end: usize,
    provenance: stored_text::StoredText,
    semantic_tags: stored_text::StoredTags,
    details: Option<Box<StoredDocumentDetails>>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct StoredDocumentDetails {
    php_function_target: Option<Box<php_resolution::PhpFunctionTarget>>,
    php_type_target: Option<Box<php_resolution::PhpTypeTarget>>,
    rust_module_target: Option<Box<TsLexicalTarget>>,
    rust_self_target: Option<Box<RustSelfTarget>>,
    rust_parameter_target: Option<Box<RustParameterTarget>>,
    ts_lexical_target: Option<Box<TsLexicalTarget>>,
    ts_constructor_target: Option<Box<TsLexicalTarget>>,
    go_field_target: Option<Box<GoFieldTarget>>,
    go_local_constructor_target: Option<Box<GoLocalConstructorTarget>>,
    java_constructor_target: Option<Box<JavaConstructorTarget>>,
    semantic_fingerprint: Option<String>,
    go_receiver_target: Option<Box<GoReceiverTarget>>,
    go_import_path: Option<String>,
    go_import_explicit_alias: bool,
    go_package: Option<String>,
}

impl StoredDocumentDetails {
    const EMPTY: Self = Self {
        php_function_target: None,
        php_type_target: None,
        rust_module_target: None,
        rust_self_target: None,
        rust_parameter_target: None,
        ts_lexical_target: None,
        ts_constructor_target: None,
        go_field_target: None,
        go_local_constructor_target: None,
        java_constructor_target: None,
        semantic_fingerprint: None,
        go_receiver_target: None,
        go_import_path: None,
        go_import_explicit_alias: false,
        go_package: None,
    };
}

impl PartialEq for StoredDocument {
    fn eq(&self, other: &Self) -> bool {
        self.node_id == other.node_id
            && self.qualified_name == other.qualified_name
            && self.path == other.path
            && self.text == other.text
            && self.search_text == other.search_text
            && self.span_start == other.span_start
            && self.span_end == other.span_end
            && self.body_start == other.body_start
            && self.body_end == other.body_end
            && self.provenance == other.provenance
            && self.semantic_tags == other.semantic_tags
            && self.details.as_deref().unwrap_or(&EMPTY_DOCUMENT_DETAILS)
                == other.details.as_deref().unwrap_or(&EMPTY_DOCUMENT_DETAILS)
    }
}

impl Eq for StoredDocument {}

static EMPTY_DOCUMENT_DETAILS: StoredDocumentDetails = StoredDocumentDetails::EMPTY;

impl std::ops::Deref for StoredDocument {
    type Target = StoredDocumentDetails;

    fn deref(&self) -> &Self::Target {
        self.details
            .as_deref()
            .unwrap_or(&StoredDocumentDetails::EMPTY)
    }
}

impl std::ops::DerefMut for StoredDocument {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.details
            .get_or_insert_with(|| Box::new(StoredDocumentDetails::EMPTY))
    }
}

impl From<StoredDocumentWire> for StoredDocument {
    fn from(wire: StoredDocumentWire) -> Self {
        let details = StoredDocumentDetails {
            php_function_target: wire.php_function_target,
            php_type_target: wire.php_type_target,
            rust_module_target: wire.rust_module_target,
            rust_self_target: wire.rust_self_target,
            rust_parameter_target: wire.rust_parameter_target,
            ts_lexical_target: wire.ts_lexical_target,
            ts_constructor_target: wire.ts_constructor_target,
            go_field_target: wire.go_field_target,
            go_local_constructor_target: wire.go_local_constructor_target,
            java_constructor_target: wire.java_constructor_target,
            semantic_fingerprint: wire.semantic_fingerprint,
            go_receiver_target: wire.go_receiver_target,
            go_import_path: wire.go_import_path,
            go_import_explicit_alias: wire.go_import_explicit_alias,
            go_package: wire.go_package,
        };
        Self {
            node_id: wire.node_id,
            qualified_name: wire.qualified_name,
            path: wire.path,
            text: wire.text,
            search_text: wire.search_text,
            span_start: wire.span_start,
            span_end: wire.span_end,
            body_start: wire.body_start,
            body_end: wire.body_end,
            provenance: wire.provenance,
            semantic_tags: wire.semantic_tags,
            details: (details != StoredDocumentDetails::EMPTY).then(|| Box::new(details)),
        }
    }
}

impl From<StoredDocument> for StoredDocumentWire {
    fn from(document: StoredDocument) -> Self {
        let details = document
            .details
            .map_or(StoredDocumentDetails::EMPTY, |details| *details);
        Self {
            php_function_target: details.php_function_target,
            php_type_target: details.php_type_target,
            rust_module_target: details.rust_module_target,
            rust_self_target: details.rust_self_target,
            rust_parameter_target: details.rust_parameter_target,
            ts_lexical_target: details.ts_lexical_target,
            ts_constructor_target: details.ts_constructor_target,
            go_field_target: details.go_field_target,
            go_local_constructor_target: details.go_local_constructor_target,
            java_constructor_target: details.java_constructor_target,
            semantic_fingerprint: details.semantic_fingerprint,
            node_id: document.node_id,
            qualified_name: document.qualified_name,
            path: document.path,
            text: document.text,
            search_text: document.search_text,
            span_start: document.span_start,
            span_end: document.span_end,
            body_start: document.body_start,
            body_end: document.body_end,
            provenance: document.provenance,
            semantic_tags: document.semantic_tags,
            go_receiver_target: details.go_receiver_target,
            go_import_path: details.go_import_path,
            go_import_explicit_alias: details.go_import_explicit_alias,
            go_package: details.go_package,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct StoredDocumentWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    php_function_target: Option<Box<php_resolution::PhpFunctionTarget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    php_type_target: Option<Box<php_resolution::PhpTypeTarget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rust_module_target: Option<Box<TsLexicalTarget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rust_self_target: Option<Box<RustSelfTarget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rust_parameter_target: Option<Box<RustParameterTarget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ts_lexical_target: Option<Box<TsLexicalTarget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ts_constructor_target: Option<Box<TsLexicalTarget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    go_field_target: Option<Box<GoFieldTarget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    go_local_constructor_target: Option<Box<GoLocalConstructorTarget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    java_constructor_target: Option<Box<JavaConstructorTarget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    semantic_fingerprint: Option<String>,
    node_id: u64,
    qualified_name: stored_text::StoredText,
    path: stored_text::StoredText,
    text: stored_text::StoredText,
    #[serde(default, skip_serializing_if = "stored_text::StoredText::is_empty")]
    search_text: stored_text::StoredText,
    span_start: usize,
    span_end: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    body_start: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    body_end: usize,
    provenance: stored_text::StoredText,
    #[serde(default, skip_serializing_if = "stored_text::StoredTags::is_empty")]
    semantic_tags: stored_text::StoredTags,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    go_receiver_target: Option<Box<GoReceiverTarget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    go_import_path: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    go_import_explicit_alias: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    go_package: Option<String>,
}

// Field order is the canonical edge order used for serialization and deduplication.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct StoredArc {
    source: u64,
    target: u64,
    #[serde(default = "calls_relation")]
    kind: RelationKind,
    #[serde(default)]
    evidence: Option<EdgeEvidence>,
}

const fn calls_relation() -> RelationKind {
    RelationKind::Calls
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct StoredIndex {
    #[serde(default)]
    cargo_manifests: BTreeMap<String, String>,
    #[serde(default)]
    rust_files: BTreeMap<String, cgrx_languages::RustFileFacts>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    python_files: BTreeMap<String, StoredPythonFileFacts>,
    #[serde(default)]
    ts_files: BTreeMap<String, StoredTsFileFacts>,
    #[serde(default)]
    ts_resolution_configs: BTreeMap<String, TsResolutionConfig>,
    #[serde(default)]
    extraction_revision: u32,
    #[serde(default)]
    go_modules: BTreeMap<String, String>,
    snapshot: RepoSnapshot,
    index_input_bytes: u64,
    indexed_files: u64,
    #[serde(default)]
    scip_edges: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scip_resolution_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scip_input_hash: Option<Hash32>,
    path_hashes: BTreeMap<String, Hash32>,
    #[serde(
        deserialize_with = "memory_snapshot::documents",
        serialize_with = "index_helpers::serialize_rows"
    )]
    documents: Vec<StoredDocument>,
    #[serde(
        deserialize_with = "memory_snapshot::arcs",
        serialize_with = "index_helpers::serialize_rows"
    )]
    arcs: Vec<StoredArc>,
    #[serde(skip)]
    query_index: scan_helpers::QueryIndex,
    #[serde(default)]
    similarity_index: refactors::SimilarityIndex,
    coverage: CoverageMetadata,
}

impl StoredIndex {
    fn scip_policy_is_current(&self) -> bool {
        match self.scip_resolution_revision {
            Some(revision) => {
                revision == scip_resolution::RESOLUTION_REVISION && self.scip_input_hash.is_some()
            }
            None => {
                self.scip_input_hash.is_none()
                    && self.scip_edges == 0
                    && !self.arcs.iter().any(|arc| {
                        arc.evidence.as_ref().is_some_and(|evidence| {
                            evidence.resolver == cgrx_core::ResolverClass::ScipConfirmed
                        })
                    })
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct StoredTsFileFacts {
    source_hash: Hash32,
    facts: TsFileFacts,
    #[serde(default)]
    inventory_only: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct StoredPythonFileFacts {
    source_hash: Hash32,
    facts: cgrx_languages::PythonFileFacts,
}

struct RuntimeGraph {
    graph: Arc<StoredIndex>,
    // The first overlay rebuild drops persisted and compiler-only proofs.
    native_overlay: bool,
    task_terms: std::sync::OnceLock<task_terms::TaskIndex>,
    intelligence: std::sync::OnceLock<Arc<intelligence::Cache>>,
    functions: task_vectors::Functions,
}

impl RuntimeGraph {
    fn new(graph: Arc<StoredIndex>) -> Self {
        Self {
            graph,
            native_overlay: false,
            task_terms: Default::default(),
            intelligence: Default::default(),
            functions: Default::default(),
        }
    }
}

impl std::ops::Deref for RuntimeGraph {
    type Target = StoredIndex;

    fn deref(&self) -> &StoredIndex {
        &self.graph
    }
}

impl std::ops::DerefMut for RuntimeGraph {
    fn deref_mut(&mut self) -> &mut StoredIndex {
        // Postings use document positions and cannot survive even a reorder.
        self.task_terms.take();
        self.intelligence.take();
        self.functions.invalidate();
        Arc::make_mut(&mut self.graph)
    }
}

/// A complete, immutable graph publication; pinning it does not verify live files.
#[derive(Clone)]
pub struct GraphSnapshot {
    stored: Arc<StoredIndex>,
}

impl GraphSnapshot {
    #[must_use]
    pub fn snapshot(&self) -> &RepoSnapshot {
        &self.stored.snapshot
    }

    #[must_use]
    pub fn same_publication(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.stored, &other.stored)
    }
}

/// A worktree's graph publication slot. Only an active reader retains a graph.
#[derive(Clone, Default)]
pub struct GraphPublication(Arc<RwLock<Weak<StoredIndex>>>);

impl GraphPublication {
    #[must_use]
    pub fn pin(&self) -> Option<GraphSnapshot> {
        self.0
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .upgrade()
            .map(|stored| GraphSnapshot { stored })
    }

    fn publish(&self, graph: &RuntimeGraph) {
        *self
            .0
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(&graph.graph);
    }
}

type OverlayEdit = Box<dyn FnOnce(&mut StoredIndex)>;

struct SearchPage {
    graph: Weak<StoredIndex>,
    key: blake3::Hash,
    result: Value,
}

pub struct Runtime {
    quality_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    quality_deadline: Option<std::time::Instant>,
    state_root: PathBuf,
    stored: RuntimeGraph,
    publication: GraphPublication,
    similarity_background: refactors::SimilarityBackground,
    architecture_cache: RwLock<BTreeMap<String, Value>>,
    search_pages: RwLock<VecDeque<SearchPage>>,
    bm25_cache: Bm25Cache,
    base_snapshot: RepoSnapshot,
    base_path_hashes: BTreeMap<String, Hash32>,
    changed_paths: BTreeSet<String>,
    refresh_input_bytes: u64,
    source_fingerprints: BTreeMap<String, SourceFingerprint>,
    ts_verified_fingerprints: BTreeMap<String, SourceFingerprint>,
    ts_probes: Option<ts_helpers::TsProbes>,
    excluded_edits: BTreeSet<String>,
    base_traversal_truncated: bool,
    untracked_scan_cache: Option<UntrackedScanCache>,
    status_index: std::sync::Mutex<Option<git_helpers::StatusIndex>>,
    swift_compiler: swift_compiler::CompilerCache,
    auto_calls: compiler_evidence::AutoCalls,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct SourceFingerprint {
    device: u64,
    inode: u64,
    length: u64,
    modified_seconds: i64,
    modified_nanoseconds: i64,
    changed_seconds: i64,
    changed_nanoseconds: i64,
}

struct UntrackedScanCache {
    // One complete HEAD impact per worktree. A new path set replaces this
    // scan, while a same-path graph edit clears the entry during refresh.
    analysis: Option<Value>,
    discovered: BTreeSet<String>,
    expanded: BTreeSet<String>,
    watched_metadata: BTreeMap<String, SourceFingerprint>,
    truncated: bool,
}

impl UntrackedScanCache {
    fn is_valid(&self, root: &Path, discovered: &BTreeSet<String>) -> bool {
        self.discovered == *discovered
            && self.watched_metadata.iter().all(|(relative, expected)| {
                fs::metadata(root.join(relative))
                    .map(|metadata| source_fingerprint(&metadata) == *expected)
                    .unwrap_or(false)
            })
    }
}

/// Reuse the published generation when it already matches this snapshot.
/// Any unreadable, mismatched or stale segment falls through to a full
/// rebuild, never to reused wrong data.
fn open_current_index(state: &Path, snapshot: &RepoSnapshot) -> Option<StoredIndex> {
    let (reader, bytes) = GenerationReader::open_current_with_segment(state, NODES_SEGMENT).ok()?;
    if reader.snapshot() != snapshot {
        return None;
    }
    let stored: StoredIndex = stored_text::with_pool(|| serde_json::from_slice(&bytes)).ok()?;
    if stored.snapshot != *snapshot
        || stored.extraction_revision != EXTRACTION_REVISION
        || !stored.scip_policy_is_current()
        || !stored.similarity_index.is_current()
        || reader.read_segment(TERMS_SEGMENT).ok().as_deref() != Some(TERMS_MARKER)
    {
        return None;
    }
    Some(stored)
}

impl Runtime {
    /// The exact SCIP input accepted by this base snapshot, when supplied.
    #[must_use]
    pub fn scip_input_hash(&self) -> Option<Hash32> {
        self.stored.scip_input_hash
    }

    /// Hash a size-checked SCIP artifact for managed refresh decisions.
    pub fn scip_file_hash(path: &Path) -> Result<Hash32, RuntimeError> {
        scip_resolution::read_index(path).map(|bytes| Hash32(*blake3::hash(&bytes).as_bytes()))
    }

    #[must_use]
    pub fn snapshot(&self) -> &RepoSnapshot {
        &self.stored.snapshot
    }

    #[must_use]
    pub fn graph_node_count(&self) -> usize {
        self.stored
            .documents
            .iter()
            .filter(|document| document.provenance == "SYNTAX")
            .count()
    }

    #[must_use]
    pub fn graph_edge_count(&self) -> usize {
        self.stored.arcs.len()
    }

    pub fn swift_compiler_status(&self) -> Value {
        self.swift_compiler.status()
    }

    pub fn search_graph(
        &self,
        query: &str,
        scope: &Scope,
        limit: usize,
    ) -> Result<Value, RuntimeError> {
        self.search_graph_filtered(query, scope, limit, None, false)
    }

    pub fn search_graph_filtered(
        &self,
        query: &str,
        scope: &Scope,
        limit: usize,
        language: Option<&str>,
        include_body: bool,
    ) -> Result<Value, RuntimeError> {
        self.search_graph_page(query, scope, limit, 0, language, include_body)
    }

    /// Discover a bounded page of symbols in the current index snapshot.
    pub fn search_graph_page(
        &self,
        query: &str,
        scope: &Scope,
        limit: usize,
        offset: usize,
        language: Option<&str>,
        include_body: bool,
    ) -> Result<Value, RuntimeError> {
        let language = language.map(str::trim);
        if language.is_some_and(|language| {
            !matches!(
                language,
                "typescript"
                    | "javascript"
                    | "go"
                    | "java"
                    | "python"
                    | "rust"
                    | "c"
                    | "cpp"
                    | "php"
                    | "swift"
                    | "kotlin"
            )
        }) {
            return Err(RuntimeError::new(
                "cgrx.invalid_arguments",
                "language must be one of typescript, javascript, go, java, python, rust, c, cpp, php, swift, or kotlin",
            ));
        }
        // A weak identity never pins an old graph. Even a mutation with the
        // same revision (e.g. changed coverage) detaches it via Arc::make_mut.
        let graph = Arc::downgrade(&self.stored.graph);
        // Search literals can be paths. This key is local, never a portable ID.
        let key = blake3::hash(
            &serde_json::to_vec(&(query.trim(), scope, limit, offset, language, include_body))
                .expect("search arguments serialize"),
        );
        if let Ok(pages) = self.search_pages.read()
            && let Some(page) = pages
                .iter()
                .find(|p| p.key == key && p.graph.ptr_eq(&graph))
        {
            return Ok(page.result.clone());
        }
        let result = self.search_graph_page_with_matcher(
            query,
            scope,
            (limit, offset),
            language,
            include_body,
            path_in_scope,
        )?;
        if serde_json::to_vec(&result).is_ok_and(|bytes| bytes.len() <= 64 * 1024)
            && let Ok(mut pages) = self.search_pages.write()
        {
            pages.retain(|p| p.graph.ptr_eq(&graph) && p.key != key);
            pages.truncate(7);
            pages.push_front(SearchPage {
                graph,
                key,
                result: result.clone(),
            });
        }
        Ok(result)
    }

    pub fn check_index_coverage(
        &self,
        paths: &[String],
        scopes: &[String],
        gap_offset: usize,
        gap_limit: usize,
    ) -> Result<Value, RuntimeError> {
        check_index_impl(&self.stored, paths, scopes, gap_offset, gap_limit)
    }

    pub fn check_framework_gates(
        &self,
        paths: &[String],
        scopes: &[String],
        fail_on: &str,
        max_framework_confidence: usize,
        max_false_positive_matches: usize,
    ) -> Result<Value, RuntimeError> {
        if paths.is_empty() && scopes.is_empty() {
            return Err(RuntimeError::new(
                "cgrx.invalid_arguments",
                "at least one exact path or bounded scope is required",
            ));
        }
        if paths
            .iter()
            .chain(scopes)
            .any(|value| value.trim().is_empty())
        {
            return Err(RuntimeError::new(
                "cgrx.invalid_arguments",
                "paths and scopes must be non-empty",
            ));
        }

        let mut include: Vec<String> = Vec::new();
        include.extend(paths.iter().cloned());
        include.extend(scopes.iter().cloned());
        let scope = Scope {
            include,
            exclude: Vec::new(),
            relation_kinds: Vec::new(),
            max_depth: 1,
        };

        let snapshot = self.snapshot().clone();
        let detection =
            frameworks::detect_frameworks(&self.stored.documents, &scope, snapshot, path_in_scope);
        let thresholds = frameworks::FrameworkGateThresholds {
            max_framework_confidence,
            max_false_positive_matches,
        };
        let result = frameworks::evaluate_framework_gates(&detection, fail_on, thresholds);
        Ok(serde_json::to_value(&result).expect("framework gate result serializes"))
    }

    pub fn check_security_gates(
        &self,
        config: &security::SecurityAuditConfig,
    ) -> Result<Value, RuntimeError> {
        let snapshot = serde_json::to_value(self.snapshot()).expect("snapshot serializes");
        let result = security::evaluate_security_gates(config, &snapshot)?;
        Ok(serde_json::to_value(&result).expect("security audit result serializes"))
    }

    #[must_use]
    pub fn coverage(&self) -> &CoverageMetadata {
        &self.stored.coverage
    }

    #[must_use]
    pub fn changed_paths(&self) -> Vec<String> {
        self.changed_paths.iter().cloned().collect()
    }

    #[must_use]
    pub fn git_changed_paths(&self) -> Vec<String> {
        // Keep filesystem-only TypeScript probes in the snapshot digest, but
        // expose only Git edits (including expanded untracked directories).
        self.changed_paths
            .iter()
            .filter(|path| {
                self.untracked_scan_cache
                    .as_ref()
                    .is_none_or(|scan| scan.expanded.contains(*path))
            })
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn pin_graph(&self) -> GraphSnapshot {
        GraphSnapshot {
            stored: Arc::clone(&self.stored.graph),
        }
    }

    #[must_use]
    pub fn graph_publication(&self) -> GraphPublication {
        self.publication.clone()
    }

    /// Replace the managed base after a successful strict refresh, keeping readers attached.
    pub fn install_refreshed(&mut self, mut next: Self) {
        next.similarity_background.on_demand = self.similarity_background.on_demand;
        self.stored.functions.invalidate();
        next.stored.functions = std::mem::take(&mut self.stored.functions);
        next.publication = self.publication.clone();
        next.publication.publish(&next.stored);
        *self = next;
    }

    pub fn refresh(&mut self, root: &Path) -> Result<bool, RuntimeError> {
        self.refresh_inner(root, true)
    }

    fn refresh_inner(&mut self, root: &Path, graph: bool) -> Result<bool, RuntimeError> {
        let root = root
            .canonicalize()
            .map_err(|error| RuntimeError::new("root", error.to_string()))?;
        let status = self.worktree_status(&root)?;
        let (revision, discovered) = refresh_status(&status)?;
        if revision != self.base_snapshot.repo_revision {
            return Err(RuntimeError::new(
                "revision_changed",
                "watched HEAD changed; run cgrx index before serving the new revision",
            ));
        }
        let (discovered, untracked_truncated) = match &self.untracked_scan_cache {
            Some(cache) if cache.is_valid(&root, &discovered) => {
                (cache.expanded.clone(), cache.truncated)
            }
            _ => {
                let cache = expand_untracked_directories(&root, discovered)?;
                let result = (cache.expanded.clone(), cache.truncated);
                self.untracked_scan_cache = Some(cache);
                result
            }
        };
        let traversal_truncated = self.base_traversal_truncated || untracked_truncated;
        let mut candidates = self.changed_paths.clone();
        // The TS inventory below rechecks filesystem-only resolution candidates
        // (including paths under non-directories). Treating them as Git edits
        // repeatedly removes blockers or promotes ignored files to sources.
        candidates.retain(|path| {
            self.base_path_hashes.contains_key(path)
                || self
                    .stored
                    .ts_files
                    .get(path)
                    .is_none_or(|f| !f.inventory_only)
        });
        // Excluded paths have no source hash. Revisit them once when Git
        // stops reporting a deletion or a newly created untracked file.
        candidates.extend(self.excluded_edits.iter().cloned());
        let excluded_edits = discovered
            .iter()
            .filter(|path| pack_for_path(Path::new(path)).is_none())
            .cloned()
            .collect();
        candidates.extend(discovered);
        let previous_snapshot = self.stored.snapshot.clone();
        let mut refresh_input_bytes = 0_u64;
        let mut nested_boundary_cache = BTreeMap::new();
        let mut requires_normalize = false;
        // Do not mutate a publication until the fallible source reads have succeeded.
        let mut edits: Vec<OverlayEdit> = Vec::new();
        let mut delta = ts_delta::Delta::default();
        let mut source_proofs = Vec::new();
        for relative in candidates {
            let relative_path = PathBuf::from(&relative);
            if crosses_nested_git_boundary(&root, &relative_path, &mut nested_boundary_cache) {
                self.source_fingerprints.remove(&relative);
                let remove = self.stored.path_hashes.contains_key(&relative);
                if remove || self.stored.coverage.excluded_paths.contains(&relative) {
                    edits.push(Box::new(move |stored| {
                        if remove {
                            remove_path(stored, &relative);
                        }
                        stored
                            .coverage
                            .excluded_paths
                            .retain(|path| path != &relative);
                    }));
                    requires_normalize |= remove;
                }
                continue;
            }
            if relative_path
                .file_name()
                .is_some_and(|name| name == "Cargo.toml")
            {
                let directory = relative_path
                    .parent()
                    .unwrap_or(Path::new(""))
                    .to_string_lossy()
                    .into_owned();
                let absolute = root.join(&relative_path);
                if readable_indexed_file(&absolute) {
                    let source = fs::read(&absolute)
                        .map_err(|e| RuntimeError::new("source_read", e.to_string()))?;
                    let hash = Hash32(*blake3::hash(&source).as_bytes());
                    if self.stored.path_hashes.get(&relative) != Some(&hash) {
                        edits.push(Box::new(move |stored| {
                            stored.path_hashes.insert(relative, hash);
                            stored
                                .cargo_manifests
                                .insert(directory, String::from_utf8(source).unwrap_or_default());
                        }));
                        requires_normalize = true;
                    }
                } else if self.stored.path_hashes.contains_key(&relative) {
                    edits.push(Box::new(move |stored| {
                        stored.path_hashes.remove(&relative);
                        stored.cargo_manifests.remove(&directory);
                    }));
                    requires_normalize = true;
                }
                continue;
            }
            if relative_path
                .file_name()
                .is_some_and(|name| name == "go.mod")
            {
                let directory = relative_path
                    .parent()
                    .unwrap_or(Path::new(""))
                    .to_string_lossy()
                    .into_owned();
                let absolute = root.join(&relative_path);
                if readable_indexed_file(&absolute) {
                    let source = fs::read(&absolute)
                        .map_err(|error| RuntimeError::new("source_read", error.to_string()))?;
                    let hash = Hash32(*blake3::hash(&source).as_bytes());
                    if self.stored.path_hashes.get(&relative) != Some(&hash) {
                        edits.push(Box::new(move |stored| {
                            stored.path_hashes.insert(relative, hash);
                            stored
                                .go_modules
                                .insert(directory, go_module_name(&source).unwrap_or_default());
                        }));
                        requires_normalize = true;
                    }
                } else if self.stored.path_hashes.contains_key(&relative) {
                    edits.push(Box::new(move |stored| {
                        stored.path_hashes.remove(&relative);
                        stored.go_modules.remove(&directory);
                    }));
                    requires_normalize = true;
                }
                continue;
            }
            if is_ts_inventory_path(&relative_path) && pack_for_path(&relative_path).is_none() {
                let absolute = root.join(&relative_path);
                if readable_indexed_file(&absolute) {
                    let source = fs::read(&absolute)
                        .map_err(|error| RuntimeError::new("source_read", error.to_string()))?;
                    let hash = Hash32(*blake3::hash(&source).as_bytes());
                    if self.stored.path_hashes.get(&relative) != Some(&hash)
                        || self
                            .stored
                            .ts_files
                            .get(&relative)
                            .map(|facts| facts.source_hash)
                            != Some(hash)
                    {
                        edits.push(Box::new(move |stored| {
                            stored.path_hashes.insert(relative.clone(), hash);
                            let facts = ts_helpers::inventory_facts(&relative, &source);
                            stored.ts_files.insert(
                                relative,
                                StoredTsFileFacts {
                                    source_hash: hash,
                                    facts,
                                    inventory_only: true,
                                },
                            );
                        }));
                        requires_normalize = true;
                    }
                } else if self.stored.path_hashes.contains_key(&relative) {
                    edits.push(Box::new(move |stored| remove_path(stored, &relative)));
                    requires_normalize = true;
                }
                continue;
            }
            if pack_for_path(&relative_path).is_none() {
                self.source_fingerprints.remove(&relative);
                let absolute = root.join(&relative_path);
                let exists = absolute.exists();
                if file_only_path(&relative_path) {
                    let hash = if !absolute.is_symlink() && readable_indexed_file(&absolute) {
                        let source = fs::read(&absolute)
                            .map_err(|error| RuntimeError::new("source_read", error.to_string()))?;
                        Some(Hash32(*blake3::hash(&source).as_bytes()))
                    } else {
                        None
                    };
                    if self.stored.path_hashes.get(&relative) != hash.as_ref() {
                        let path = relative.clone();
                        edits.push(Box::new(move |stored| {
                            if let Some(hash) = hash {
                                stored.path_hashes.insert(path, hash);
                            } else {
                                stored.path_hashes.remove(&path);
                            }
                        }));
                    }
                }
                if exists != self.stored.coverage.excluded_paths.contains(&relative) {
                    edits.push(Box::new(move |stored| {
                        if exists {
                            stored.coverage.excluded_paths.push(relative);
                        } else {
                            stored
                                .coverage
                                .excluded_paths
                                .retain(|path| path != &relative);
                        }
                    }));
                }
                continue;
            }
            let absolute = root.join(&relative_path);
            if !absolute.exists() {
                self.source_fingerprints.remove(&relative);
                if self.stored.path_hashes.contains_key(&relative) {
                    edits.push(Box::new(move |stored| remove_path(stored, &relative)));
                    requires_normalize = true;
                }
                continue;
            }
            let metadata = fs::metadata(&absolute)
                .map_err(|error| RuntimeError::new("source_read", error.to_string()))?;
            let fingerprint = source_fingerprint(&metadata);
            if metadata.len() > MAX_INDEXED_SOURCE_BYTES {
                // Oversized sources leave the index (and are reported as
                // excluded) instead of being loaded whole on every refresh.
                self.source_fingerprints.remove(&relative);
                if self.stored.path_hashes.contains_key(&relative)
                    || !self.stored.coverage.excluded_paths.contains(&relative)
                {
                    edits.push(Box::new(move |stored| {
                        remove_path(stored, &relative);
                        if !stored.coverage.excluded_paths.contains(&relative) {
                            stored.coverage.excluded_paths.push(relative);
                        }
                    }));
                    requires_normalize = true;
                }
                continue;
            }
            let needs_ts_extraction = matches!(
                relative_path
                    .extension()
                    .and_then(|extension| extension.to_str()),
                Some("ts" | "tsx" | "js" | "mjs" | "cjs")
            ) && self
                .stored
                .ts_files
                .get(&relative)
                .is_none_or(|facts| facts.inventory_only);
            if self.source_fingerprints.get(&relative) == Some(&fingerprint)
                && self.stored.path_hashes.contains_key(&relative)
                && !needs_ts_extraction
            {
                continue;
            }
            let source = fs::read(&absolute)
                .map_err(|error| RuntimeError::new("source_read", error.to_string()))?;
            source_proofs.push((relative.clone(), fingerprint));
            refresh_input_bytes = refresh_input_bytes
                .checked_add(source.len() as u64)
                .ok_or_else(|| RuntimeError::new("overflow", "refresh byte counter overflow"))?;
            let source_hash = Hash32(*blake3::hash(&source).as_bytes());
            if self.stored.path_hashes.get(&relative) == Some(&source_hash) && !needs_ts_extraction
            {
                continue;
            }
            let mut extracted = if relative_path.extension().is_some_and(|ext| ext == "rs") {
                extraction::extract_path_reusing(
                    &relative,
                    &source,
                    scan_helpers::path_documents(&self.stored, &relative),
                )?
            } else {
                extract_path(&relative, &source)?
            };
            requires_normalize = true;
            if graph
                && self.stored.native_overlay
                && let Some(range) = delta.record(&self.stored, &relative, &mut extracted)
            {
                // In-place edits must precede removals that shift document positions.
                delta.replacements.push(Box::new(move |stored| {
                    for (slot, document) in
                        stored.documents[range].iter_mut().zip(extracted.documents)
                    {
                        *slot = document;
                    }
                    if let Some(file) = stored.ts_files.get_mut(&relative) {
                        file.source_hash = source_hash;
                    }
                    stored.path_hashes.insert(relative, source_hash);
                }));
                continue;
            }
            edits.push(Box::new(move |stored| {
                remove_path(stored, &relative);
                stored.path_hashes.insert(relative.clone(), source_hash);
                if let Some(facts) = extracted.rust_file {
                    stored.rust_files.insert(relative.clone(), facts);
                }
                if let Some(facts) = extracted.python_file {
                    stored.python_files.insert(
                        relative.clone(),
                        StoredPythonFileFacts { source_hash, facts },
                    );
                }
                if let Some(facts) = extracted.ts_file {
                    stored.ts_files.insert(
                        relative,
                        StoredTsFileFacts {
                            source_hash,
                            facts,
                            inventory_only: false,
                        },
                    );
                }
                stored.documents.extend(extracted.documents);
                stored
                    .coverage
                    .parser_error_ranges
                    .extend(extracted.parser_error_ranges);
                stored
                    .coverage
                    .dynamic_dispatch
                    .extend(extracted.dynamic_dispatch);
            }));
        }
        let mut incremental =
            graph && self.stored.native_overlay && edits.len() == delta.structural.len();
        if (!edits.is_empty() || !delta.replacements.is_empty())
            && git_helpers::managed_base_revision(&root)? != revision
        {
            return Err(RuntimeError::new(
                "revision_changed",
                "watched HEAD changed during refresh",
            ));
        }
        self.excluded_edits = excluded_edits;
        if !edits.is_empty() || !delta.replacements.is_empty() {
            if incremental && !delta.imports_changed {
                if let Some(probes) = &mut self.ts_probes {
                    probes.rebase_sources(&source_proofs);
                }
            } else {
                self.ts_probes = None;
            }
        }
        for edit in delta.replacements.drain(..).chain(edits) {
            edit(&mut self.stored);
        }
        self.source_fingerprints.extend(source_proofs);
        if self.stored.coverage.traversal_truncated != traversal_truncated {
            self.stored.coverage.traversal_truncated = traversal_truncated;
        }
        let inventory = ts_helpers::plan_with_probes(
            &root,
            &self.stored.path_hashes,
            &self.stored.ts_files,
            &self.stored.ts_resolution_configs,
            &mut self.ts_verified_fingerprints,
            &mut self.ts_probes,
        );
        incremental &= !inventory.changed && inventory.invalid_sources.is_empty();
        let invalid_ts_sources = if inventory.changed {
            let stored = &mut *self.stored;
            let (_, invalid) = inventory.apply(
                &mut stored.path_hashes,
                &mut stored.ts_files,
                &mut stored.ts_resolution_configs,
            );
            requires_normalize = true;
            invalid
        } else {
            inventory.invalid_sources
        };
        for (relative, marker_hash) in invalid_ts_sources {
            remove_path(&mut self.stored, &relative);
            self.stored
                .path_hashes
                .insert(relative.clone(), marker_hash);
            self.stored.ts_files.insert(
                relative.clone(),
                StoredTsFileFacts {
                    source_hash: marker_hash,
                    facts: TsFileFacts::default(),
                    inventory_only: true,
                },
            );
            self.stored.coverage.stale_paths.push(relative);
            requires_normalize = true;
        }
        self.refresh_input_bytes = refresh_input_bytes;
        let compiler_changed = self.swift_compiler.refresh(&root, &self.stored.path_hashes);
        requires_normalize |= compiler_changed;
        let auto_only = !requires_normalize;
        if graph
            && self
                .auto_calls
                .refresh(&root, &self.stored, requires_normalize)
        {
            requires_normalize = true;
            incremental = false;
        }
        incremental &= self.auto_calls.digest.is_none();
        incremental &= !compiler_changed && self.swift_compiler.valid_hash.is_none();
        if !requires_normalize {
            if graph {
                self.publication.publish(&self.stored);
            }
            return Ok(false);
        }
        // A refresh can rebuild resolution or coverage without moving HEAD
        // or changing the set of paths reported by Git.
        if let Some(scan) = &mut self.untracked_scan_cache {
            scan.analysis = None;
        }
        if graph {
            if incremental {
                let mut temporary = ts_helpers::ModulePaths::default();
                let paths = self
                    .ts_probes
                    .as_mut()
                    .map_or(&mut temporary, |p| &mut p.paths);
                delta.apply(&mut self.stored, paths);
            } else {
                if !auto_only {
                    self.stored.arcs = rebuild_refreshed_arcs(&self.stored);
                    self.swift_compiler.apply(&mut self.stored);
                }
                self.auto_calls.apply(&mut self.stored);
                normalize_stored(&mut self.stored);
                self.stored.native_overlay =
                    self.swift_compiler.valid_hash.is_none() && self.auto_calls.digest.is_none();
            }
            self.bm25_cache.clear();
            self.stored.similarity_index = Default::default();
        }
        self.changed_paths = changed_paths(&self.base_path_hashes, &self.stored.path_hashes);
        self.stored.snapshot =
            if self.changed_paths.is_empty() && self.swift_compiler.valid_hash.is_none() {
                self.base_snapshot.clone()
            } else {
                RepoSnapshot {
                    repo_revision: self.base_snapshot.repo_revision.clone(),
                    working_tree_digest: working_tree_digest(
                        &self.changed_paths,
                        &self.stored.path_hashes,
                    ),
                    graph_generation: self.base_snapshot.graph_generation,
                }
            };
        if let Some(hash) = self.swift_compiler.valid_hash {
            let mut digest = blake3::Hasher::new();
            digest.update(b"cgrx-swift-compiler-v1");
            digest.update(&self.stored.snapshot.working_tree_digest.0);
            digest.update(&hash.0);
            self.stored.snapshot.working_tree_digest = Hash32(*digest.finalize().as_bytes());
        }
        if let Some(hash) = self.auto_calls.digest {
            self.stored.snapshot.working_tree_digest = cgrx_core::canonical_hash(&(
                "auto-ts-v1",
                self.stored.snapshot.working_tree_digest,
                hash,
            ))
            .expect("serializable digest");
        }
        if !graph {
            return Ok(self.stored.snapshot != previous_snapshot);
        }
        self.stored.indexed_files = self.stored.path_hashes.len() as u64;
        if let Ok(mut cache) = self.architecture_cache.write() {
            cache.clear();
        }
        // Quality producers use their own bounded pair scan; do not duplicate the
        // interactive runtime's larger similarity background job on every poll.
        if self.similarity_background.on_demand {
            self.cancel_pending_similarity();
        } else if self.quality_cancel.is_none() {
            self.schedule_similarity_index_rebuild();
        }
        self.publication.publish(&self.stored);
        Ok(self.stored.snapshot != previous_snapshot)
    }

    pub fn index(root: &Path, state: &Path) -> Result<IndexReport, RuntimeError> {
        Self::index_source(root, state, false, None)
    }

    pub fn index_with_scip(
        root: &Path,
        state: &Path,
        scip_index: &Path,
    ) -> Result<IndexReport, RuntimeError> {
        Self::index_source(root, state, false, Some(scip_index))
    }

    pub fn index_committed_head(root: &Path, state: &Path) -> Result<IndexReport, RuntimeError> {
        Self::index_source(root, state, true, None)
    }

    pub fn index_committed_head_with_scip(
        root: &Path,
        state: &Path,
        scip_index: &Path,
    ) -> Result<IndexReport, RuntimeError> {
        Self::index_source(root, state, true, Some(scip_index))
    }

    /// Import only the compiler input observed by the managed refresh.
    pub fn index_committed_head_with_scip_if_hash(
        root: &Path,
        state: &Path,
        scip_index: &Path,
        expected_hash: Hash32,
    ) -> Result<IndexReport, RuntimeError> {
        index_helpers::index_source(root, state, true, Some(scip_index), Some(expected_hash))
            .map(|(report, _)| report)
    }

    fn index_source(
        root: &Path,
        state: &Path,
        committed_head: bool,
        scip_index: Option<&Path>,
    ) -> Result<IndexReport, RuntimeError> {
        index_helpers::index_source(root, state, committed_head, scip_index, None)
            .map(|(report, _)| report)
    }

    /// Keep a just-built graph after verified publication. Existing generations
    /// still go through the full reader and proof reconstruction.
    pub fn index_and_open_committed_head(
        root: &Path,
        state: &Path,
        scip_index: Option<&Path>,
        expected_hash: Option<Hash32>,
    ) -> Result<Self, RuntimeError> {
        let (_, built) = index_helpers::index_source(root, state, true, scip_index, expected_hash)?;
        let Some(stored) = built else {
            return Self::open(state);
        };
        Ok(Self::prepare_opened_index(state, stored))
    }

    pub fn open(state: &Path) -> Result<Self, RuntimeError> {
        let stored = Self::read_verified_index(state, false)?;
        Ok(Self::prepare_opened_index(state, stored))
    }

    fn prepare_opened_index(state: &Path, mut stored: StoredIndex) -> Self {
        Self::prepare_query_index(&mut stored);
        if !stored.similarity_index.is_current() {
            refactors::rebuild_similarity_index(&mut stored);
        }
        Self::from_verified_index(state, stored)
    }

    fn prepare_query_index(stored: &mut StoredIndex) {
        // Current extraction already resolved imports and checked proof gaps.
        // Legacy edges and experimental PHP still require reconstruction.
        if cgrx_languages::EXPERIMENTAL_PHP_ENABLED
            || stored.arcs.iter().any(|a| a.evidence.is_none())
        {
            normalize_stored(stored);
        } else {
            scan_helpers::normalize_documents(stored);
            scan_helpers::rebuild_query_index(stored);
        }
    }

    fn read_verified_index(state: &Path, projection: bool) -> Result<StoredIndex, RuntimeError> {
        let (reader, bytes) = GenerationReader::open_current_with_segment(state, NODES_SEGMENT)
            .map_err(|error| RuntimeError::new("store_open", error.to_string()))?;
        let stored: StoredIndex = if projection {
            memory_snapshot::decode(&bytes)
        } else {
            stored_text::with_pool(|| serde_json::from_slice(&bytes))
        }
        .map_err(|error| RuntimeError::new("deserialize", error.to_string()))?;
        drop(bytes);
        if &stored.snapshot != reader.snapshot()
            || reader.read_segment(TERMS_SEGMENT).ok().as_deref() != Some(TERMS_MARKER)
        {
            return Err(RuntimeError::new(
                "store_mismatch",
                "runtime segments do not match manifest",
            ));
        }
        if stored.extraction_revision != EXTRACTION_REVISION {
            return Err(RuntimeError::new(
                "extraction_revision",
                "stored extraction revision is obsolete; reindex source before opening",
            ));
        }
        if !stored.scip_policy_is_current() {
            return Err(RuntimeError::new(
                "scip_resolution_revision",
                "stored SCIP policy or input identity is obsolete; reindex source with a current SCIP index",
            ));
        }
        Ok(stored)
    }

    fn from_verified_index(state: &Path, mut stored: StoredIndex) -> Self {
        let base_traversal_truncated = stored.coverage.traversal_truncated;
        let similarity_background = refactors::SimilarityBackground::ready(
            stored.snapshot.clone(),
            std::mem::take(&mut stored.similarity_index),
        );
        let stored = RuntimeGraph::new(Arc::new(stored));
        let publication = GraphPublication::default();
        publication.publish(&stored);
        Self {
            quality_cancel: None,
            quality_deadline: None,
            state_root: state.to_path_buf(),
            base_snapshot: stored.snapshot.clone(),
            base_path_hashes: stored.path_hashes.clone(),
            stored,
            publication,
            similarity_background,
            architecture_cache: RwLock::new(BTreeMap::new()),
            search_pages: Default::default(),
            bm25_cache: Bm25Cache::default(),
            changed_paths: BTreeSet::new(),
            refresh_input_bytes: 0,
            source_fingerprints: BTreeMap::new(),
            ts_verified_fingerprints: BTreeMap::new(),
            ts_probes: None,
            excluded_edits: BTreeSet::new(),
            base_traversal_truncated,
            untracked_scan_cache: None,
            status_index: Default::default(),
            swift_compiler: Default::default(),
            auto_calls: Default::default(),
        }
    }

    pub fn orient(&self, request: QueryRequest) -> Result<OrientReport, RuntimeError> {
        let token_budget = request.token_budget;
        let prepared = self.prepare_orient(&request)?;
        self.orient_prepared(&prepared, token_budget)
    }

    pub fn prepare_orient(
        &self,
        request: &QueryRequest,
    ) -> Result<OrientPreparation, RuntimeError> {
        let mut scoped = ScopedQuery::new(&self.stored, &request.scope, path_in_scope);
        let scoped_documents = scoped.documents(&self.stored);
        let scoped_arcs = scoped
            .definitive_arcs(&self.stored)
            .into_iter()
            .map(|arc| GraphArc {
                source: arc.source,
                target: arc.target,
                kind: arc.kind,
                evidence: arc.evidence.clone().expect("definitive arc has evidence"),
            })
            .collect::<Vec<_>>();
        let graph_documents = scoped_documents
            .iter()
            .map(|document| GraphDocumentRef {
                node_id: document.node_id,
                qualified_name: document.qualified_name.as_str(),
                path: document.path.as_str(),
                text: if document.search_text.is_empty() {
                    document.text.as_str()
                } else {
                    document.search_text.as_str()
                },
                span: Span {
                    start: document.span_start,
                    end: document.span_end,
                },
                provenance: CandidateProvenance::Syntax,
                semantic_fingerprint: None,
            })
            .collect::<Vec<_>>();
        let mut candidates = RetrievalEngine::default()
            .retrieve_scoped_refs_cached(request, &graph_documents, &scoped_arcs, &self.bm25_cache)
            .map_err(|error| RuntimeError::new("retrieve", error.to_string()))?;
        let exact_symbols = exact_symbol_ids(&request.task, &scoped_documents);
        let intent_evidence = if exact_symbols.is_empty() {
            task_evidence_ids(&request.task, &scoped_documents, &scoped_arcs)
        } else {
            Vec::new()
        };
        let mut task_evidence = if !exact_symbols.is_empty() {
            exact_symbols
        } else if !intent_evidence.is_empty() {
            intent_evidence
        } else {
            definition_body_ids(&request.task, &scoped_documents)
        };
        let required_task_anchors = task_evidence.clone();
        if !task_evidence.is_empty() && request.scope.relation_kinds.contains(&RelationKind::Calls)
        {
            task_evidence = graph_evidence_ids(
                &task_evidence,
                &scoped_arcs,
                &scoped_documents,
                &request.scope,
            );
        }
        let task_selected = !task_evidence.is_empty();
        if task_selected {
            candidates.candidates = task_evidence
                .iter()
                .filter_map(|node_id| {
                    let document = scoped_documents
                        .iter()
                        .copied()
                        .find(|document| document.node_id == *node_id)?;
                    Some(Candidate {
                        node_id: document.node_id,
                        qualified_name: document.qualified_name.to_string(),
                        path: document.path.to_string(),
                        span: Span {
                            start: document.span_start,
                            end: document.span_end,
                        },
                        provenance: CandidateProvenance::Syntax,
                        semantic_fingerprint: None,
                        scores: ScoreComponents {
                            graph: if required_task_anchors.contains(node_id) {
                                0
                            } else {
                                50_000
                            },
                            ..ScoreComponents::default()
                        },
                        selection_reason: if required_task_anchors.contains(node_id) {
                            "task_evidence"
                        } else {
                            "graph_neighbor"
                        }
                        .to_owned(),
                    })
                })
                .collect();
        } else if request.scope.relation_kinds.contains(&RelationKind::Calls) {
            let call_nodes: std::collections::BTreeSet<_> = scoped_documents
                .iter()
                .filter(|document| document.provenance == "CALLS")
                .map(|document| document.node_id)
                .collect();
            let has_call_candidate = candidates
                .candidates
                .iter()
                .any(|candidate| call_nodes.contains(&candidate.node_id));
            if has_call_candidate {
                candidates
                    .candidates
                    .retain(|candidate| call_nodes.contains(&candidate.node_id));
            }
        }
        let anchors: Vec<_> = candidates
            .candidates
            .iter()
            .map(|candidate| ResolvedAnchor {
                node_id: candidate.node_id,
                path: candidate.path.clone(),
                qualified_name: candidate.qualified_name.clone(),
            })
            .collect();
        let scoped_coverage = coverage_for_scope(&self.stored.coverage, &request.scope);
        let obligations = ObligationCompiler::compile(request, &anchors, &scoped_coverage, None);
        let obligation_ids: Vec<_> = obligations
            .obligations
            .iter()
            .map(|obligation| obligation.id.clone())
            .collect();
        let neighbors = neighbor_map(&scoped_arcs, &request.scope);
        let records: Vec<_> = candidates
            .candidates
            .iter()
            .filter_map(|candidate| {
                let document = scoped_documents
                    .iter()
                    .copied()
                    .find(|document| document.node_id == candidate.node_id)?;
                Some(EvidenceRecord {
                    node_id: candidate.node_id,
                    path: candidate.path.clone(),
                    span_start: candidate.span.start,
                    span_end: candidate.span.end,
                    text: document.text.to_string(),
                    obligation_ids: obligation_ids.clone(),
                    neighbors: neighbors
                        .get(&candidate.node_id)
                        .cloned()
                        .unwrap_or_default(),
                    uncertainty_penalty: 0,
                    provenance: document.provenance.to_string(),
                })
            })
            .collect();
        let required_anchors = if task_selected {
            required_task_anchors
        } else {
            candidates
                .candidates
                .first()
                .map(|candidate| vec![candidate.node_id])
                .unwrap_or_default()
        };
        Ok(OrientPreparation {
            snapshot: self.stored.snapshot.clone(),
            candidates,
            records,
            obligations,
            required_anchors,
            allow_disconnected_required_anchors: task_selected,
            index_input_bytes: self.stored.index_input_bytes,
            probe_input_bytes: self.refresh_input_bytes,
        })
    }

    pub fn orient_prepared(
        &self,
        prepared: &OrientPreparation,
        token_budget: u32,
    ) -> Result<OrientReport, RuntimeError> {
        let tokenizer = Tokenizer::o200k_base()
            .map_err(|error| RuntimeError::new("tokenizer", error.to_string()))?;
        let obligation_ids = prepared
            .obligations
            .obligations
            .iter()
            .map(|obligation| obligation.id.clone())
            .collect();
        let mut initial_pack = EvidencePacker::pack(PackInput {
            candidates: &prepared.candidates,
            records: prepared.records.clone(),
            obligations: obligation_ids,
            required_anchors: prepared.required_anchors.clone(),
            allow_disconnected_required_anchors: prepared.allow_disconnected_required_anchors,
            tokenizer: &tokenizer,
            budget: token_budget,
        });
        initial_pack.accounting.index_input_bytes = prepared.index_input_bytes;
        initial_pack.accounting.probe_input_bytes = prepared.probe_input_bytes;
        initial_pack
            .verify_accounting()
            .map_err(|error| RuntimeError::new("accounting", error.to_string()))?;
        struct NoopOracle;
        impl ProbeOracle for NoopOracle {
            fn execute(
                &self,
                _probe: &Probe,
                _snapshot: &RepoSnapshot,
            ) -> Result<Vec<ProbeFact>, ProbeError> {
                Err(ProbeError::new(
                    "NO_ORACLE",
                    "runtime has no external probe oracle",
                ))
            }
        }
        let engine = CgcrEngine::new(NoopOracle, CostTable::default());
        let compiled = engine.compile(CompileRequest {
            obligations: prepared.obligations.clone(),
            initial_pack,
            pinned_snapshot: prepared.snapshot.clone(),
            current_snapshot: self.stored.snapshot.clone(),
            pinned_source_hashes: self.stored.path_hashes.clone(),
            counterexamples: Vec::new(),
            budget: RemainingBudget::unlimited(),
            tokenizer,
        });
        Ok(OrientReport {
            snapshot: prepared.snapshot.clone(),
            compiled,
        })
    }

    #[must_use]
    pub fn coverage_for_scope(&self, scope: &Scope) -> CoverageMetadata {
        coverage_for_scope(&self.stored.coverage, scope)
    }
}
