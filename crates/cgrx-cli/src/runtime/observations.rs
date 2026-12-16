use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path};

use cgrx_core::{
    EvidenceSelector, MAX_TRACE_BYTES, MAX_TRACE_SPANS, NormalizedBatch, NormalizedObservation,
    ObservationGap, RUNTIME_EVIDENCE_SCHEMA, ResolutionKind, RuntimeEndpoint, Scope,
    SymbolSelector,
};
use cgrx_store::{ObservationStatus, ObservationStore, ResolvedBatch, ResolvedObservation};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Runtime, RuntimeError, ScopedQuery, StoredDocument, path_in_scope};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeEvidenceFormat {
    Auto,
    Ndjson,
    OtlpJson,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ImportRuntimeEvidenceReport {
    pub accepted: usize,
    pub ambiguous: u64,
    pub unresolved: u64,
    pub duplicate: bool,
    pub edges: usize,
    pub warnings: Vec<String>,
    pub gaps: Vec<ObservationGap>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RuntimeInsight {
    pub node_id: u64,
    pub symbol: String,
    pub path: String,
    pub observed_count: u64,
    pub observed_callers: usize,
    pub observed_callees: usize,
    pub static_callers: usize,
    pub static_callees: usize,
    pub divergent_edges: usize,
    pub runtime_blast_radius: usize,
    pub refactor_priority: u16,
    pub signals: Vec<String>,
    pub next_action: String,
    pub formula: Value,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RuntimeInsightsReport {
    pub snapshot: cgrx_core::RepoSnapshot,
    pub rows: Vec<RuntimeInsight>,
    pub total: usize,
    pub truncated: bool,
    pub algorithm: &'static str,
    pub llm_used: bool,
}

#[derive(Deserialize)]
struct NdjsonObservation {
    schema: String,
    repo_revision: String,
    environment: String,
    observed_at_unix_nanos: U64Value,
    #[serde(default = "one")]
    count: u64,
    caller: RuntimeEndpoint,
    callee: RuntimeEndpoint,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum U64Value {
    Number(u64),
    String(String),
}

impl U64Value {
    fn parse(self) -> Result<u64, RuntimeError> {
        match self {
            Self::Number(value) => Ok(value),
            Self::String(value) => value.parse().map_err(|_| {
                RuntimeError::new(
                    "cgrx.invalid_runtime_evidence",
                    "invalid nanosecond timestamp",
                )
            }),
        }
    }
}

const fn one() -> u64 {
    1
}

impl Runtime {
    pub fn import_runtime_evidence(
        &self,
        root: &Path,
        input: &[u8],
        format: RuntimeEvidenceFormat,
        revision_override: Option<&str>,
        environment_override: Option<&str>,
    ) -> Result<ImportRuntimeEvidenceReport, RuntimeError> {
        if input.len() > MAX_TRACE_BYTES {
            return Err(RuntimeError::new(
                "cgrx.runtime_evidence_too_large",
                format!("runtime evidence exceeds {MAX_TRACE_BYTES} bytes"),
            ));
        }
        let format = match format {
            RuntimeEvidenceFormat::Auto if looks_like_otlp(input) => {
                RuntimeEvidenceFormat::OtlpJson
            }
            RuntimeEvidenceFormat::Auto => RuntimeEvidenceFormat::Ndjson,
            value => value,
        };
        let (normalized, warnings) = match format {
            RuntimeEvidenceFormat::Ndjson => (
                parse_ndjson(input, revision_override, environment_override)?,
                Vec::new(),
            ),
            RuntimeEvidenceFormat::OtlpJson => {
                parse_otlp(input, revision_override, environment_override)?
            }
            RuntimeEvidenceFormat::Auto => unreachable!(),
        };
        if normalized.repo_revision != self.stored.snapshot.repo_revision {
            return Err(RuntimeError::new(
                "cgrx.runtime_revision_mismatch",
                format!(
                    "runtime revision {} does not match graph revision {}",
                    normalized.repo_revision, self.stored.snapshot.repo_revision
                ),
            ));
        }

        let canonical_root = root
            .canonicalize()
            .map_err(|error| RuntimeError::new("cgrx.repository_open", error.to_string()))?;
        let mut resolved = Vec::new();
        let mut ambiguous = 0_u64;
        let mut unresolved = 0_u64;
        let mut gaps = Vec::new();
        let mut source_cache: BTreeMap<String, (Vec<u8>, Vec<usize>)> = BTreeMap::new();
        for observation in &normalized.observations {
            let source = self.resolve_runtime_endpoint(
                &canonical_root,
                &observation.caller,
                &mut source_cache,
            )?;
            let target = self.resolve_runtime_endpoint(
                &canonical_root,
                &observation.callee,
                &mut source_cache,
            )?;
            match (source, target) {
                (
                    Resolution::Unique(source, source_resolution),
                    Resolution::Unique(target, target_resolution),
                ) => {
                    resolved.push(ResolvedObservation {
                        source,
                        target,
                        count: observation.count,
                        first_seen_unix_nanos: observation.first_seen_unix_nanos,
                        last_seen_unix_nanos: observation.last_seen_unix_nanos,
                        source_resolution,
                        target_resolution,
                    });
                }
                (Resolution::Ambiguous, _) => {
                    ambiguous += 1;
                    gaps.push(runtime_gap("runtime_ambiguous", &observation.caller));
                }
                (_, Resolution::Ambiguous) => {
                    ambiguous += 1;
                    gaps.push(runtime_gap("runtime_ambiguous", &observation.callee));
                }
                (Resolution::Missing, _) => {
                    unresolved += 1;
                    gaps.push(runtime_gap("runtime_unresolved", &observation.caller));
                }
                (_, Resolution::Missing) => {
                    unresolved += 1;
                    gaps.push(runtime_gap("runtime_unresolved", &observation.callee));
                }
            }
        }
        let repository_id = blake3::hash(canonical_root.as_os_str().as_encoded_bytes())
            .to_hex()
            .to_string();
        let batch_id = normalized.canonical_id(&repository_id).map_err(|error| {
            RuntimeError::new("cgrx.invalid_runtime_evidence", error.to_string())
        })?;
        let batch = ResolvedBatch {
            batch_id,
            snapshot: self.stored.snapshot.clone(),
            environment: normalized.environment,
            observations: resolved,
            unresolved,
            ambiguous,
        };
        let publication = ObservationStore::open(&self.state_root)
            .and_then(|store| store.publish(&batch))
            .map_err(|error| RuntimeError::new("cgrx.runtime_evidence_store", error.to_string()))?;
        Ok(ImportRuntimeEvidenceReport {
            accepted: batch.observations.len(),
            ambiguous,
            unresolved,
            duplicate: publication.duplicate,
            edges: publication.edges,
            warnings,
            gaps,
        })
    }

    pub fn runtime_evidence_status(&self) -> Result<ObservationStatus, RuntimeError> {
        if self.load_current_observations()?.is_none() {
            return Ok(ObservationStatus::default());
        }
        ObservationStore::open(&self.state_root)
            .and_then(|store| store.status(Some(&self.stored.snapshot.repo_revision)))
            .map_err(|error| RuntimeError::new("cgrx.runtime_evidence_store", error.to_string()))
    }

    pub fn runtime_evidence_environments(&self) -> Result<Vec<String>, RuntimeError> {
        Ok(self
            .load_current_observations()?
            .into_iter()
            .flat_map(|snapshot| snapshot.edges)
            .map(|edge| edge.environment)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect())
    }

    pub fn prune_runtime_evidence(
        &self,
        before_unix_nanos: u64,
        dry_run: bool,
    ) -> Result<cgrx_store::PruneReport, RuntimeError> {
        ObservationStore::open(&self.state_root)
            .and_then(|store| store.prune_before(before_unix_nanos, dry_run))
            .map_err(|error| RuntimeError::new("cgrx.runtime_evidence_store", error.to_string()))
    }

    pub fn runtime_insights(
        &self,
        scope: &Scope,
        limit: usize,
    ) -> Result<RuntimeInsightsReport, RuntimeError> {
        if !(1..=100).contains(&limit) {
            return Err(RuntimeError::new(
                "cgrx.invalid_arguments",
                "runtime insight limit must be 1..100",
            ));
        }
        let mut scoped = ScopedQuery::new(&self.stored, scope, path_in_scope);
        let documents = scoped
            .syntax_documents(&self.stored)
            .into_iter()
            .map(|document| (document.node_id, document))
            .collect::<BTreeMap<_, _>>();
        let static_edges = scoped
            .definitive_arcs(&self.stored)
            .into_iter()
            .map(|arc| (arc.source, arc.target))
            .collect::<BTreeSet<_>>();
        let snapshot = self.load_current_observations()?;
        let observed_edges = snapshot.map_or_else(Vec::new, |snapshot| snapshot.edges);
        let mut observed_incoming = BTreeMap::new();
        let mut observed_outgoing = BTreeMap::new();
        for edge in &observed_edges {
            observed_incoming
                .entry(edge.target)
                .or_insert_with(Vec::new)
                .push(edge);
            observed_outgoing
                .entry(edge.source)
                .or_insert_with(Vec::new)
                .push(edge);
        }
        let mut static_incoming = BTreeMap::<u64, Vec<u64>>::new();
        let mut static_outgoing = BTreeMap::<u64, Vec<u64>>::new();
        for &(source, target) in &static_edges {
            static_incoming.entry(target).or_default().push(source);
            static_outgoing.entry(source).or_default().push(target);
        }
        let mut rows = Vec::new();
        for (&node_id, document) in &documents {
            let incoming = observed_incoming
                .get(&node_id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let outgoing = observed_outgoing
                .get(&node_id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            if incoming.is_empty() && outgoing.is_empty() {
                continue;
            }
            let observed_count = incoming
                .iter()
                .chain(outgoing.iter())
                .fold(0_u64, |sum, edge| sum.saturating_add(edge.count));
            let static_callers = static_incoming.get(&node_id).map_or(0, Vec::len);
            let static_callees = static_outgoing.get(&node_id).map_or(0, Vec::len);
            let divergent_edges = incoming
                .iter()
                .chain(outgoing.iter())
                .filter(|edge| !static_edges.contains(&(edge.source, edge.target)))
                .count();
            let runtime_blast_radius =
                caller_blast_radius(node_id, &static_incoming, &documents, 4);
            let count_score = observed_count.min(100).saturating_mul(4) as usize;
            let divergence_score = divergent_edges.saturating_mul(120);
            let blast_score = runtime_blast_radius.saturating_mul(30);
            let static_fan_score = static_callers
                .saturating_add(static_callees)
                .saturating_mul(10);
            let priority = count_score
                .saturating_add(divergence_score)
                .saturating_add(blast_score)
                .saturating_add(static_fan_score)
                .min(1000) as u16;
            let mut signals = Vec::new();
            if observed_count >= 10 {
                signals.push("dynamic_hot_path".to_owned());
            }
            if divergent_edges > 0 {
                signals.push("static_runtime_divergence".to_owned());
            }
            if runtime_blast_radius >= 3 {
                signals.push("high_runtime_blast_radius".to_owned());
            }
            if priority >= 300 {
                signals.push("refactor_priority".to_owned());
            }
            let next_action = if divergent_edges > 0 {
                "inspect_dynamic_dispatch"
            } else if observed_count >= 10 && runtime_blast_radius >= 3 {
                "protect_with_targeted_tests"
            } else if observed_count >= 10 {
                "profile_hot_path"
            } else if priority >= 300 {
                "review_refactor_candidate"
            } else {
                "observe_more_runtime_paths"
            };
            rows.push(RuntimeInsight {
                node_id,
                symbol: document.qualified_name.to_string(),
                path: document.path.to_string(),
                observed_count,
                observed_callers: incoming.len(),
                observed_callees: outgoing.len(),
                static_callers,
                static_callees,
                divergent_edges,
                runtime_blast_radius,
                refactor_priority: priority,
                signals,
                next_action: next_action.to_owned(),
                formula: json!({
                    "version":"runtime_priority_v1",
                    "count_score":count_score,
                    "divergence_score":divergence_score,
                    "blast_radius_score":blast_score,
                    "static_fan_score":static_fan_score,
                    "cap":1000,
                }),
            });
        }
        rows.sort_by_key(|row| {
            (
                std::cmp::Reverse(row.refactor_priority),
                row.path.clone(),
                row.symbol.clone(),
                row.node_id,
            )
        });
        let total = rows.len();
        rows.truncate(limit);
        Ok(RuntimeInsightsReport {
            snapshot: self.stored.snapshot.clone(),
            rows,
            total,
            truncated: total > limit,
            algorithm: "runtime_priority_v1",
            llm_used: false,
        })
    }

    pub fn find_usages_with_evidence(
        &self,
        symbol: &str,
        path: Option<&str>,
        scope: &Scope,
        depth: u8,
        limit: usize,
        evidence: EvidenceSelector,
    ) -> Result<Value, RuntimeError> {
        self.find_usages_selected_with_evidence(
            SymbolSelector::new(symbol, path),
            scope,
            depth,
            limit,
            evidence,
        )
    }

    pub fn find_usages_selected_with_evidence(
        &self,
        selector: SymbolSelector<'_>,
        scope: &Scope,
        depth: u8,
        limit: usize,
        evidence: EvidenceSelector,
    ) -> Result<Value, RuntimeError> {
        if evidence == EvidenceSelector::Static {
            return self.find_usages_selected(selector, scope, depth, limit);
        }
        if limit > 50 {
            return Err(RuntimeError::new(
                "cgrx.invalid_arguments",
                "evidence-aware find_usages limit must be 1..50",
            ));
        }
        let trace = self.trace_path_selected_with_evidence(
            selector, "callers", depth, scope, limit, evidence,
        )?;
        let usages = trace["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|node| json!({
                "source":{"node_id":node["node_id"],"symbol_ref":node["symbol_ref"],"symbol":node["symbol"],"path":node["path"]},
                "site":{"path":node["path"],"span":node["span"]},
                "hop":node["hop"],
                "relation":"CALLS",
                "evidence":node["evidence"],
                "count":node["count"],
            }))
            .collect::<Vec<_>>();
        Ok(json!({
            "snapshot":trace["snapshot"],
            "root":trace["root"],
            "target":trace["root"],
            "evidence":evidence,
            "usages":usages,
            "total":trace["total"],
            "truncated":trace["truncated"],
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn trace_path_with_evidence(
        &self,
        symbol: &str,
        path: Option<&str>,
        direction: &str,
        depth: u8,
        scope: &Scope,
        limit: usize,
        evidence: EvidenceSelector,
    ) -> Result<Value, RuntimeError> {
        self.trace_path_selected_with_evidence(
            SymbolSelector::new(symbol, path),
            direction,
            depth,
            scope,
            limit,
            evidence,
        )
    }

    pub fn trace_path_selected_with_evidence(
        &self,
        selector: SymbolSelector<'_>,
        direction: &str,
        depth: u8,
        scope: &Scope,
        limit: usize,
        evidence: EvidenceSelector,
    ) -> Result<Value, RuntimeError> {
        let SymbolSelector { symbol, path, .. } = selector;
        if evidence == EvidenceSelector::Static {
            return self.trace_path_selected(selector, direction, depth, scope, limit);
        }
        if symbol.trim().is_empty()
            || !matches!(direction, "callers" | "callees" | "both")
            || !(1..=4).contains(&depth)
            || !(1..=50).contains(&limit)
        {
            return Err(RuntimeError::new(
                "cgrx.invalid_arguments",
                "symbol, direction, depth 1..4, and limit 1..50 are required",
            ));
        }
        let mut scoped = ScopedQuery::new(&self.stored, scope, path_in_scope);
        let by_id: BTreeMap<_, _> = scoped
            .syntax_documents(&self.stored)
            .into_iter()
            .map(|document| (document.node_id, document))
            .collect();
        let root = if selector.symbol_ref.is_some() {
            let candidates = by_id
                .values()
                .copied()
                .filter(|document| {
                    path.is_none_or(|path| document.path == path)
                        && document.qualified_name.eq_ignore_ascii_case(symbol)
                })
                .collect();
            self.select_document(selector, candidates)?
        } else {
            unique_root(by_id.values().copied(), symbol, path)?
        };
        let observed = self.load_current_observations()?;

        let mut edges = BTreeMap::<(u64, u64), EdgeMetadata>::new();
        if evidence == EvidenceSelector::All {
            for arc in scoped.definitive_arcs(&self.stored) {
                edges
                    .entry((arc.source, arc.target))
                    .or_default()
                    .static_edge = true;
            }
        }
        if let Some(snapshot) = observed {
            for edge in snapshot.edges {
                if by_id.contains_key(&edge.source) && by_id.contains_key(&edge.target) {
                    edges.entry((edge.source, edge.target)).or_default().count = edges
                        .get(&(edge.source, edge.target))
                        .map_or(edge.count, |current| {
                            current.count.saturating_add(edge.count)
                        });
                }
            }
        }
        let mut adjacency = BTreeMap::<u64, Vec<(u64, &'static str, EdgeMetadata)>>::new();
        for ((source, target), metadata) in edges {
            if matches!(direction, "callees" | "both") {
                adjacency
                    .entry(source)
                    .or_default()
                    .push((target, "callees", metadata));
            }
            if matches!(direction, "callers" | "both") {
                adjacency
                    .entry(target)
                    .or_default()
                    .push((source, "callers", metadata));
            }
        }
        for neighbors in adjacency.values_mut() {
            neighbors.sort_by_key(|(node, edge_direction, _)| {
                let document = by_id[node];
                (&document.path, document.span_start, *edge_direction, *node)
            });
        }
        let mut visited = BTreeSet::from([root.node_id]);
        let mut frontier = vec![root.node_id];
        let mut traced = Vec::new();
        for hop in 1..=depth {
            let mut next = Vec::new();
            for source in &frontier {
                for (target, edge_direction, metadata) in
                    adjacency.get(source).into_iter().flatten()
                {
                    if visited.insert(*target) {
                        traced.push((*target, hop, *edge_direction, *metadata));
                        next.push(*target);
                    }
                }
            }
            if next.is_empty() {
                break;
            }
            frontier = next;
        }
        traced.sort_by_key(|(node, hop, edge_direction, _)| {
            let document = by_id[node];
            (
                *hop,
                &document.path,
                document.span_start,
                *edge_direction,
                *node,
            )
        });
        let total = traced.len();
        let nodes = traced
            .into_iter()
            .take(limit)
            .map(|(node, hop, edge_direction, metadata)| {
                let document = by_id[&node];
                json!({
                    "node_id":node,
                    "symbol_ref":self.symbol_reference(document),
                    "symbol":document.qualified_name,
                    "path":document.path,
                    "span":{"start":document.span_start,"end":document.span_end},
                    "hop":hop,
                    "direction":edge_direction,
                    "evidence":metadata.label(),
                    "count":metadata.count,
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({
            "snapshot":self.stored.snapshot,
            "root":{"node_id":root.node_id,"symbol_ref":self.symbol_reference(root),"symbol":root.qualified_name,"path":root.path,"span":{"start":root.span_start,"end":root.span_end}},
            "direction":direction,
            "depth":depth,
            "evidence":evidence,
            "nodes":nodes,
            "total":total,
            "truncated":total > limit,
        }))
    }

    fn resolve_runtime_endpoint(
        &self,
        root: &Path,
        endpoint: &RuntimeEndpoint,
        cache: &mut BTreeMap<String, (Vec<u8>, Vec<usize>)>,
    ) -> Result<Resolution, RuntimeError> {
        let path = endpoint
            .file
            .as_deref()
            .map(normalize_runtime_path)
            .transpose()?;
        let syntax = self
            .stored
            .documents
            .iter()
            .filter(|document| document.provenance == "SYNTAX");
        if let (Some(path), Some(line)) = (path.as_deref(), endpoint.line) {
            let stale = || {
                RuntimeError::new(
                    "cgrx.runtime_source_stale",
                    format!("runtime path {path} does not match the active graph generation"),
                )
            };
            // Hash identity first: absent or oversized paths are rejected
            // without reading them into memory once per observation.
            let Some(&expected_hash) = self.stored.path_hashes.get(path) else {
                return Err(stale());
            };
            if !cache.contains_key(path) {
                let absolute = root.join(path);
                let metadata = fs::metadata(&absolute)
                    .map_err(|error| RuntimeError::new("cgrx.runtime_source", error.to_string()))?;
                if metadata.len() > super::MAX_INDEXED_SOURCE_BYTES {
                    return Err(stale());
                }
                let source = fs::read(&absolute)
                    .map_err(|error| RuntimeError::new("cgrx.runtime_source", error.to_string()))?;
                let actual_hash = cgrx_core::Hash32(*blake3::hash(&source).as_bytes());
                if actual_hash != expected_hash {
                    return Err(stale());
                }
                let mut starts = vec![0_usize];
                starts.extend(
                    source
                        .iter()
                        .enumerate()
                        .filter_map(|(at, byte)| (*byte == b'\n').then_some(at + 1)),
                );
                cache.insert(path.to_owned(), (source, starts));
            }
            let (source, starts) = cache.get(path).expect("source was just cached");
            let offset = line
                .checked_sub(1)
                .and_then(|index| starts.get(index as usize).copied())
                .ok_or_else(|| {
                    RuntimeError::new(
                        "cgrx.invalid_runtime_evidence",
                        format!("line {line} is outside {path}"),
                    )
                })?;
            let line_end = source[offset..]
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(source.len(), |length| offset + length);
            let candidates = syntax
                .clone()
                .filter(|document| {
                    document.path == path
                        && document.qualified_name == endpoint.function
                        && document.span_start < line_end
                        && offset < document.span_end
                })
                .collect::<Vec<_>>();
            if let Some(result) = classify_candidates(candidates, ResolutionKind::PathLine) {
                return Ok(result);
            }
        }
        if let Some(path) = path.as_deref() {
            let candidates = syntax
                .clone()
                .filter(|document| {
                    document.path == path && document.qualified_name == endpoint.function
                })
                .collect::<Vec<_>>();
            if let Some(result) = classify_candidates(candidates, ResolutionKind::PathFqn) {
                return Ok(result);
            }
        }
        let candidates = syntax
            .clone()
            .filter(|document| document.qualified_name == endpoint.function)
            .collect::<Vec<_>>();
        if let Some(result) = classify_candidates(candidates, ResolutionKind::Fqn) {
            return Ok(result);
        }
        if let Some(path) = path.as_deref() {
            let name = terminal_name(&endpoint.function);
            let candidates = syntax
                .clone()
                .filter(|document| {
                    document.path == path && terminal_name(&document.qualified_name) == name
                })
                .collect::<Vec<_>>();
            if let Some(result) = classify_candidates(candidates, ResolutionKind::PathName) {
                return Ok(result);
            }
        }
        let name = terminal_name(&endpoint.function);
        let candidates = syntax
            .filter(|document| terminal_name(&document.qualified_name) == name)
            .collect::<Vec<_>>();
        Ok(classify_candidates(candidates, ResolutionKind::UniqueName)
            .unwrap_or(Resolution::Missing))
    }

    pub(super) fn load_current_observations(
        &self,
    ) -> Result<Option<cgrx_store::ObservationSnapshot>, RuntimeError> {
        if self.stored.snapshot.repo_revision == super::git_helpers::UNBORN_REVISION {
            return Ok(None);
        }
        let snapshot = ObservationStore::open(&self.state_root)
            .and_then(|store| store.load(&self.stored.snapshot.repo_revision))
            .map_err(|error| RuntimeError::new("cgrx.runtime_evidence_store", error.to_string()))?;
        Ok(snapshot.filter(|snapshot| snapshot.snapshot == self.stored.snapshot))
    }
}

#[derive(Clone, Copy, Default)]
struct EdgeMetadata {
    static_edge: bool,
    count: u64,
}

impl EdgeMetadata {
    fn label(self) -> &'static str {
        match (self.static_edge, self.count > 0) {
            (true, true) => "static+observed",
            (true, false) => "static",
            (false, true) => "observed",
            (false, false) => "unknown",
        }
    }
}

enum Resolution {
    Unique(u64, ResolutionKind),
    Ambiguous,
    Missing,
}

fn classify_candidates(
    candidates: Vec<&StoredDocument>,
    kind: ResolutionKind,
) -> Option<Resolution> {
    match candidates.as_slice() {
        [] => None,
        [document] => Some(Resolution::Unique(document.node_id, kind)),
        _ => Some(Resolution::Ambiguous),
    }
}

fn runtime_gap(code: &str, endpoint: &RuntimeEndpoint) -> ObservationGap {
    ObservationGap {
        code: code.to_owned(),
        endpoint: endpoint.clone(),
        candidates: Vec::new(),
    }
}

fn caller_blast_radius(
    root: u64,
    incoming: &BTreeMap<u64, Vec<u64>>,
    documents: &BTreeMap<u64, &StoredDocument>,
    depth: u8,
) -> usize {
    let mut visited = BTreeSet::from([root]);
    let mut frontier = vec![root];
    for _ in 0..depth {
        let mut next = Vec::new();
        for target in &frontier {
            for source in incoming.get(target).into_iter().flatten() {
                if documents.contains_key(source) && visited.insert(*source) {
                    next.push(*source);
                }
            }
        }
        if next.is_empty() {
            break;
        }
        frontier = next;
    }
    visited.len().saturating_sub(1)
}

fn unique_root<'a>(
    documents: impl Iterator<Item = &'a StoredDocument>,
    symbol: &str,
    path: Option<&str>,
) -> Result<&'a StoredDocument, RuntimeError> {
    let mut candidates = documents
        .filter(|document| {
            path.is_none_or(|path| document.path == path)
                && document.qualified_name.eq_ignore_ascii_case(symbol)
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|document| (&document.path, document.span_start, document.node_id));
    match candidates.as_slice() {
        [] => Err(RuntimeError::new(
            "cgrx.symbol_not_found",
            format!("symbol {symbol} was not found in scope"),
        )),
        [document] => Ok(*document),
        _ => Err(RuntimeError::new(
            "cgrx.ambiguous_symbol",
            format!("symbol {symbol} is ambiguous; pass path"),
        )),
    }
}

fn parse_ndjson(
    input: &[u8],
    revision_override: Option<&str>,
    environment_override: Option<&str>,
) -> Result<NormalizedBatch, RuntimeError> {
    let text = std::str::from_utf8(input)
        .map_err(|error| RuntimeError::new("cgrx.invalid_runtime_evidence", error.to_string()))?;
    let mut revision = revision_override.map(str::to_owned);
    let mut environment = environment_override.map(str::to_owned);
    let mut observations = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let row: NdjsonObservation = serde_json::from_str(line).map_err(|error| {
            RuntimeError::new(
                "cgrx.invalid_runtime_evidence",
                format!("line {}: {error}", index + 1),
            )
        })?;
        if row.schema != RUNTIME_EVIDENCE_SCHEMA {
            return Err(RuntimeError::new(
                "cgrx.invalid_runtime_evidence",
                "unsupported runtime evidence schema",
            ));
        }
        merge_metadata(&mut revision, row.repo_revision, "repo_revision")?;
        merge_metadata(&mut environment, row.environment, "environment")?;
        let observed_at = row.observed_at_unix_nanos.parse()?;
        observations.push(NormalizedObservation {
            caller: row.caller,
            callee: row.callee,
            first_seen_unix_nanos: observed_at,
            last_seen_unix_nanos: observed_at,
            count: row.count,
        });
    }
    NormalizedBatch::new(
        revision.ok_or_else(|| {
            RuntimeError::new("cgrx.invalid_runtime_evidence", "repo_revision is required")
        })?,
        environment.ok_or_else(|| {
            RuntimeError::new("cgrx.invalid_runtime_evidence", "environment is required")
        })?,
        observations,
    )
    .map_err(|error| RuntimeError::new("cgrx.invalid_runtime_evidence", error.to_string()))
}

#[derive(Clone)]
struct OtlpSpan {
    id: String,
    parent_id: Option<String>,
    endpoint: RuntimeEndpoint,
    first_seen: u64,
    last_seen: u64,
}

fn parse_otlp(
    input: &[u8],
    revision_override: Option<&str>,
    environment_override: Option<&str>,
) -> Result<(NormalizedBatch, Vec<String>), RuntimeError> {
    let document: Value = serde_json::from_slice(input)
        .map_err(|error| RuntimeError::new("cgrx.invalid_runtime_evidence", error.to_string()))?;
    let resources = document
        .get("resourceSpans")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            RuntimeError::new(
                "cgrx.invalid_runtime_evidence",
                "OTLP resourceSpans is required",
            )
        })?;
    let mut revision = revision_override.map(str::to_owned);
    let mut environment = environment_override.map(str::to_owned);
    let mut spans = Vec::new();
    let mut warnings = Vec::new();
    for resource in resources {
        let attributes = array_at(resource, "/resource/attributes");
        if revision_override.is_none()
            && let Some(value) = attribute_string(attributes, "vcs.repository.ref.revision")
        {
            merge_metadata(&mut revision, value.to_owned(), "repo_revision")?;
        }
        if environment_override.is_none()
            && let Some(value) = attribute_string(attributes, "deployment.environment.name")
        {
            merge_metadata(&mut environment, value.to_owned(), "environment")?;
        }
        for scope in array_field(resource, "scopeSpans") {
            for span in array_field(scope, "spans") {
                if spans.len() >= MAX_TRACE_SPANS {
                    return Err(RuntimeError::new(
                        "cgrx.runtime_evidence_too_large",
                        format!("OTLP span count exceeds {MAX_TRACE_SPANS}"),
                    ));
                }
                let attributes = array_field(span, "attributes");
                let function = attribute_string(attributes, "code.function.name").or_else(|| {
                    let value = attribute_string(attributes, "code.function");
                    if value.is_some() {
                        warnings
                            .push("deprecated OTLP attribute code.function was used".to_owned());
                    }
                    value
                });
                let Some(function) = function else { continue };
                let file = attribute_string(attributes, "code.file.path")
                    .or_else(|| attribute_string(attributes, "code.filepath"))
                    .map(str::to_owned);
                let line = attribute_u64(attributes, "code.line.number")
                    .or_else(|| attribute_u64(attributes, "code.lineno"))
                    .and_then(|value| u32::try_from(value).ok());
                let first_seen = json_u64(span.get("startTimeUnixNano"))?;
                let last_seen = span
                    .get("endTimeUnixNano")
                    .map(|value| json_u64(Some(value)))
                    .transpose()?
                    .unwrap_or(first_seen);
                spans.push(OtlpSpan {
                    id: required_string(span, "spanId")?.to_owned(),
                    parent_id: span
                        .get("parentSpanId")
                        .and_then(Value::as_str)
                        .filter(|value| !value.is_empty())
                        .map(str::to_owned),
                    endpoint: RuntimeEndpoint {
                        function: function.to_owned(),
                        file,
                        line,
                    },
                    first_seen,
                    last_seen,
                });
            }
        }
    }
    let by_id = spans
        .iter()
        .map(|span| (span.id.as_str(), span))
        .collect::<BTreeMap<_, _>>();
    let observations = spans
        .iter()
        .filter_map(|callee| {
            let caller = by_id.get(callee.parent_id.as_deref()?)?;
            Some(NormalizedObservation {
                caller: caller.endpoint.clone(),
                callee: callee.endpoint.clone(),
                first_seen_unix_nanos: caller.first_seen.min(callee.first_seen),
                last_seen_unix_nanos: caller.last_seen.max(callee.last_seen),
                count: 1,
            })
        })
        .collect();
    warnings.sort();
    warnings.dedup();
    let batch = NormalizedBatch::new(
        revision.ok_or_else(|| {
            RuntimeError::new("cgrx.invalid_runtime_evidence", "repo_revision is required")
        })?,
        environment.unwrap_or_else(|| "unknown".to_owned()),
        observations,
    )
    .map_err(|error| RuntimeError::new("cgrx.invalid_runtime_evidence", error.to_string()))?;
    Ok((batch, warnings))
}

fn array_at<'a>(value: &'a Value, pointer: &str) -> &'a [Value] {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn array_field<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value
        .get(field)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn required_string<'a>(object: &'a Value, field: &str) -> Result<&'a str, RuntimeError> {
    object
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            RuntimeError::new(
                "cgrx.invalid_runtime_evidence",
                format!("OTLP {field} is required"),
            )
        })
}

fn json_u64(value: Option<&Value>) -> Result<u64, RuntimeError> {
    match value {
        Some(Value::Number(value)) => value.as_u64(),
        Some(Value::String(value)) => value.parse().ok(),
        _ => None,
    }
    .ok_or_else(|| {
        RuntimeError::new(
            "cgrx.invalid_runtime_evidence",
            "invalid OTLP nanosecond timestamp",
        )
    })
}

fn attribute_string<'a>(attributes: &'a [Value], key: &str) -> Option<&'a str> {
    let attribute = attributes
        .iter()
        .find(|attribute| attribute.get("key").and_then(Value::as_str) == Some(key))?;
    attribute
        .pointer("/value/stringValue")
        .and_then(Value::as_str)
}

fn attribute_u64(attributes: &[Value], key: &str) -> Option<u64> {
    let attribute = attributes
        .iter()
        .find(|attribute| attribute.get("key").and_then(Value::as_str) == Some(key))?;
    match attribute.pointer("/value/intValue")? {
        Value::Number(value) => value.as_u64(),
        Value::String(value) => value.parse().ok(),
        _ => None,
    }
}

fn merge_metadata(
    target: &mut Option<String>,
    value: String,
    label: &str,
) -> Result<(), RuntimeError> {
    if target.as_ref().is_some_and(|current| current != &value) {
        return Err(RuntimeError::new(
            "cgrx.invalid_runtime_evidence",
            format!("mixed {label} values"),
        ));
    }
    target.get_or_insert(value);
    Ok(())
}

fn normalize_runtime_path(path: &str) -> Result<String, RuntimeError> {
    let path = Path::new(path);
    if path.is_absolute()
        || path.components().any(|part| {
            matches!(
                part,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(RuntimeError::new(
            "cgrx.invalid_runtime_path",
            "runtime paths must be repository-relative",
        ));
    }
    Ok(path
        .components()
        .filter_map(|part| match part {
            Component::Normal(value) => Some(value.to_string_lossy()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/"))
}

fn terminal_name(value: &str) -> &str {
    value
        .rsplit([':', '.', '#', '/'])
        .find(|part| !part.is_empty())
        .unwrap_or(value)
}

fn looks_like_otlp(input: &[u8]) -> bool {
    serde_json::from_slice::<Value>(input)
        .ok()
        .is_some_and(|value| value.get("resourceSpans").is_some())
}
