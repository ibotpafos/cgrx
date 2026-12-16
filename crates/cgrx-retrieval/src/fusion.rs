use crate::graph::{
    CandidateProvenance, GraphArc, GraphDocument, GraphDocumentRef, RetrievalDocument, SnapshotView,
};
use crate::{Bm25Cache, bm25, exact, structural};
use cgrx_core::{QueryRequest, RelationKind, Scope};
use cgrx_languages::Span;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FusionProfile {
    pub rrf_k: u32,
    pub exact_weight: u32,
    pub bm25_weight: u32,
    pub graph_weight: u32,
    pub structural_weight: u32,
    pub max_candidates: usize,
}

impl Default for FusionProfile {
    fn default() -> Self {
        Self {
            rrf_k: 60,
            exact_weight: 4,
            bm25_weight: 1,
            graph_weight: 2,
            structural_weight: 3,
            max_candidates: 50,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScoreComponents {
    pub exact: u64,
    pub bm25: u64,
    pub graph: u64,
    pub structural: u64,
    pub rrf: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Candidate {
    pub node_id: u64,
    pub qualified_name: String,
    pub path: String,
    pub span: Span,
    pub provenance: CandidateProvenance,
    pub semantic_fingerprint: Option<String>,
    pub scores: ScoreComponents,
    pub selection_reason: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Uncertainty {
    TraversalTruncated {
        max_depth: u8,
        remaining_frontier: usize,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CandidateSet {
    pub candidates: Vec<Candidate>,
    pub uncertainties: Vec<Uncertainty>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetrievalError {
    ExactIndex(String),
}

impl fmt::Display for RetrievalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExactIndex(message) => write!(formatter, "exact index failed: {message}"),
        }
    }
}

impl std::error::Error for RetrievalError {}

#[derive(Clone, Copy, Debug, Default)]
pub struct RetrievalEngine {
    profile: FusionProfile,
    hybrid: Option<bool>,
}

impl RetrievalEngine {
    /// Use the process's `CGRX_HYBRID` opt-in unless explicitly overridden.
    #[must_use]
    pub const fn new(profile: FusionProfile) -> Self {
        Self {
            profile,
            hybrid: None,
        }
    }

    /// Enable or disable structural retrieval for this engine only.
    ///
    /// An explicit setting takes precedence over `CGRX_HYBRID` and avoids
    /// consulting the process environment during retrieval. Other engines are
    /// unaffected, so baseline and hybrid queries can safely run concurrently.
    #[must_use]
    pub const fn with_hybrid(mut self, enabled: bool) -> Self {
        self.hybrid = Some(enabled);
        self
    }

    pub fn retrieve(
        &self,
        request: &QueryRequest,
        view: &SnapshotView<'_>,
    ) -> Result<CandidateSet, RetrievalError> {
        let documents: Vec<_> = view
            .documents()
            .into_iter()
            .filter(|document| path_in_scope(&document.path, &request.scope))
            .collect();
        self.retrieve_scoped_with_arcs(request, &documents, view.definitive_arcs(), None)
    }

    /// Retrieve from documents and arcs that were already scoped and freshness-validated.
    ///
    /// This avoids rebuilding a `SnapshotView` for runtimes that have already performed
    /// their own revision and evidence checks.
    pub fn retrieve_scoped(
        &self,
        request: &QueryRequest,
        documents: &[GraphDocument],
        arcs: &[GraphArc],
    ) -> Result<CandidateSet, RetrievalError> {
        debug_assert!(
            documents
                .iter()
                .all(|document| path_in_scope(&document.path, &request.scope))
        );
        self.retrieve_scoped_with_arcs(request, documents, arcs.iter(), None)
    }

    /// Retrieve from borrowed documents and arcs that were already scoped and freshness-validated.
    ///
    /// This keeps large source/search text borrowed from the runtime index instead of cloning it
    /// solely for first-pass retrieval.
    pub fn retrieve_scoped_refs(
        &self,
        request: &QueryRequest,
        documents: &[GraphDocumentRef<'_>],
        arcs: &[GraphArc],
    ) -> Result<CandidateSet, RetrievalError> {
        debug_assert!(
            documents
                .iter()
                .all(|document| path_in_scope(document.path(), &request.scope))
        );
        self.retrieve_scoped_with_arcs(request, documents, arcs.iter(), None)
    }

    /// Reuse document tokens while recomputing BM25 statistics within this scope.
    ///
    /// Documents and arcs still require the caller's usual freshness checks.
    /// The cache additionally fingerprints document text on every request; node
    /// IDs or Git HEAD alone never authorize reuse after a watched edit.
    pub fn retrieve_scoped_refs_cached(
        &self,
        request: &QueryRequest,
        documents: &[GraphDocumentRef<'_>],
        arcs: &[GraphArc],
        cache: &Bm25Cache,
    ) -> Result<CandidateSet, RetrievalError> {
        debug_assert!(
            documents
                .iter()
                .all(|document| path_in_scope(document.path(), &request.scope))
        );
        self.retrieve_scoped_with_arcs(request, documents, arcs.iter(), Some(cache))
    }

    fn retrieve_scoped_with_arcs<'a, D: RetrievalDocument>(
        &self,
        request: &QueryRequest,
        documents: &[D],
        arcs: impl IntoIterator<Item = &'a GraphArc>,
        cache: Option<&Bm25Cache>,
    ) -> Result<CandidateSet, RetrievalError> {
        let exact_hits =
            exact::rank(&request.task, documents).map_err(RetrievalError::ExactIndex)?;
        let bm25_hits = match cache {
            Some(cache) => bm25::rank_with_cache(&request.task, documents, Some(cache)),
            None => bm25::rank(&request.task, documents),
        };
        let roots: Vec<_> = if exact_hits.is_empty() {
            bm25_hits.iter().take(4).map(|hit| hit.node_id).collect()
        } else {
            exact_hits.iter().map(|hit| hit.node_id).collect()
        };
        let (graph_hits, uncertainties) = graph_rank(
            &roots,
            documents,
            arcs,
            &request.scope.relation_kinds,
            request.scope.max_depth,
        );
        let structural_hits = if self.hybrid.unwrap_or_else(hybrid_enabled) {
            structural::rank(&request.task, documents)
        } else {
            Vec::new()
        };
        Ok(fuse(
            documents,
            &exact_hits,
            &bm25_hits,
            &graph_hits,
            &structural_hits,
            uncertainties,
            self.profile,
        ))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LaneHit {
    pub node_id: u64,
    pub raw_score: u64,
}

fn hybrid_enabled() -> bool {
    std::env::var_os("CGRX_HYBRID")
        .map(|v| v == "1")
        .unwrap_or(false)
}

fn fuse<D: RetrievalDocument>(
    documents: &[D],
    exact: &[LaneHit],
    bm25: &[LaneHit],
    graph: &[LaneHit],
    structural_hits: &[LaneHit],
    uncertainties: Vec<Uncertainty>,
    profile: FusionProfile,
) -> CandidateSet {
    let by_id: BTreeMap<_, _> = documents.iter().map(|doc| (doc.node_id(), doc)).collect();
    let mut scores = BTreeMap::<u64, ScoreComponents>::new();
    let mut reasons = BTreeMap::<u64, BTreeSet<&'static str>>::new();
    add_lane(
        exact,
        profile.exact_weight,
        profile.rrf_k,
        &mut scores,
        &mut reasons,
        "exact_qualified_name",
        |score, value| score.exact = value,
    );
    add_lane(
        bm25,
        profile.bm25_weight,
        profile.rrf_k,
        &mut scores,
        &mut reasons,
        "bm25_text",
        |score, value| score.bm25 = value,
    );
    add_lane(
        graph,
        profile.graph_weight,
        profile.rrf_k,
        &mut scores,
        &mut reasons,
        "bounded_graph",
        |score, value| score.graph = value,
    );
    add_lane(
        structural_hits,
        profile.structural_weight,
        profile.rrf_k,
        &mut scores,
        &mut reasons,
        "structural_fingerprint",
        |score, value| score.structural = value,
    );
    let mut candidates: Vec<_> = scores
        .into_iter()
        .filter_map(|(node_id, scores)| {
            let document = by_id.get(&node_id)?;
            Some(Candidate {
                node_id,
                semantic_fingerprint: None,
                qualified_name: document.qualified_name().to_owned(),
                path: document.path().to_owned(),
                span: document.span(),
                provenance: document.provenance(),
                scores,
                selection_reason: reasons[&node_id]
                    .iter()
                    .copied()
                    .collect::<Vec<_>>()
                    .join("+"),
            })
        })
        .collect();
    candidates.sort_by(|left, right| {
        right
            .scores
            .rrf
            .cmp(&left.scores.rrf)
            .then_with(|| right.scores.exact.cmp(&left.scores.exact))
            .then_with(|| right.scores.bm25.cmp(&left.scores.bm25))
            .then_with(|| right.scores.structural.cmp(&left.scores.structural))
            .then_with(|| right.scores.graph.cmp(&left.scores.graph))
            .then_with(|| left.path.cmp(&right.path))
            .then_with(|| left.node_id.cmp(&right.node_id))
    });
    candidates.truncate(profile.max_candidates);
    CandidateSet {
        candidates,
        uncertainties,
    }
}

fn add_lane<F: Fn(&mut ScoreComponents, u64)>(
    hits: &[LaneHit],
    weight: u32,
    rrf_k: u32,
    scores: &mut BTreeMap<u64, ScoreComponents>,
    reasons: &mut BTreeMap<u64, BTreeSet<&'static str>>,
    reason: &'static str,
    assign: F,
) {
    for (offset, hit) in hits.iter().enumerate() {
        let score = scores.entry(hit.node_id).or_default();
        assign(score, hit.raw_score);
        let denominator = u64::from(rrf_k)
            .saturating_add(offset as u64)
            .saturating_add(1);
        score.rrf += u64::from(weight) * 1_000_000 / denominator;
        reasons.entry(hit.node_id).or_default().insert(reason);
    }
}

fn graph_rank<'a, D: RetrievalDocument>(
    roots: &[u64],
    documents: &[D],
    arcs: impl IntoIterator<Item = &'a GraphArc>,
    kinds: &[RelationKind],
    max_depth: u8,
) -> (Vec<LaneHit>, Vec<Uncertainty>) {
    let by_id: BTreeMap<_, _> = documents.iter().map(|doc| (doc.node_id(), doc)).collect();
    let allowed: BTreeSet<_> = kinds.iter().copied().map(relation_code).collect();
    let mut adjacency = BTreeMap::<u64, Vec<u64>>::new();
    for arc in arcs {
        if allowed.contains(&relation_code(arc.kind)) {
            adjacency.entry(arc.source).or_default().push(arc.target);
        }
    }
    for values in adjacency.values_mut() {
        values.sort_by_key(|node_id| {
            by_id
                .get(node_id)
                .map_or((u64::MAX, *node_id), |doc| (path_id(doc.path()), *node_id))
        });
        values.dedup();
    }
    let mut visited: BTreeSet<_> = roots.iter().copied().collect();
    let mut frontier: Vec<_> = roots.to_vec();
    frontier.sort();
    let mut hits = Vec::new();
    for hop in 1..=max_depth {
        let mut next = Vec::new();
        for source in &frontier {
            for target in adjacency.get(source).into_iter().flatten() {
                if by_id.contains_key(target) && visited.insert(*target) {
                    next.push(*target);
                }
            }
        }
        next.sort_by_key(|node_id| (path_id(by_id[node_id].path()), *node_id));
        for node_id in &next {
            hits.push(LaneHit {
                node_id: *node_id,
                raw_score: 1_000_000 / u64::from(hop),
            });
        }
        frontier = next;
        if frontier.is_empty() {
            break;
        }
    }
    let remaining: BTreeSet<_> = frontier
        .iter()
        .flat_map(|source| adjacency.get(source).into_iter().flatten().copied())
        .filter(|target| by_id.contains_key(target) && !visited.contains(target))
        .collect();
    let uncertainties = if remaining.is_empty() {
        Vec::new()
    } else {
        vec![Uncertainty::TraversalTruncated {
            max_depth,
            remaining_frontier: remaining.len(),
        }]
    };
    (hits, uncertainties)
}

const fn relation_code(kind: RelationKind) -> u8 {
    match kind {
        RelationKind::Calls => 0,
        RelationKind::Implements => 1,
        RelationKind::References => 2,
        RelationKind::Imports => 3,
        RelationKind::Contains => 4,
    }
}

fn path_id(path: &str) -> u64 {
    let digest = blake3::hash(path.as_bytes());
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest.as_bytes()[..8]);
    u64::from_le_bytes(bytes)
}

#[must_use]
pub fn path_in_scope(path: &str, scope: &Scope) -> bool {
    let included = scope.include.is_empty()
        || scope
            .include
            .iter()
            .any(|pattern| path_matches(path, pattern));
    included
        && !scope
            .exclude
            .iter()
            .any(|pattern| path_matches(path, pattern))
}

fn path_matches(path: &str, pattern: &str) -> bool {
    // Defense in depth for internal/CLI callers that skip scope validation:
    // the recursive matcher uses one frame per pattern char.
    if pattern.chars().count() > 4096 {
        return false;
    }
    let mut pattern = pattern;
    while let Some(relative) = pattern.strip_prefix("./") {
        pattern = relative;
        if pattern.is_empty() {
            return true;
        }
    }
    if pattern == "." {
        return true;
    }
    if !pattern.contains(['*', '?']) {
        let prefix = pattern.trim_end_matches('/');
        return !prefix.is_empty()
            && (path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/')));
    }

    fn matches(
        path: &[char],
        pattern: &[char],
        path_at: usize,
        pattern_at: usize,
        memo: &mut BTreeMap<(usize, usize), bool>,
    ) -> bool {
        if let Some(result) = memo.get(&(path_at, pattern_at)) {
            return *result;
        }
        let result = if pattern_at == pattern.len() {
            path_at == path.len()
        } else if pattern[pattern_at] == '*' {
            let recursive = pattern.get(pattern_at + 1) == Some(&'*');
            let next_pattern = pattern_at + if recursive { 2 } else { 1 };
            let zero_directories = recursive
                && pattern.get(next_pattern) == Some(&'/')
                && matches(path, pattern, path_at, next_pattern + 1, memo);
            zero_directories
                || matches(path, pattern, path_at, next_pattern, memo)
                || (path_at < path.len()
                    && (recursive || path[path_at] != '/')
                    && matches(path, pattern, path_at + 1, pattern_at, memo))
        } else if path_at < path.len()
            && (pattern[pattern_at] == '?' && path[path_at] != '/'
                || pattern[pattern_at] == path[path_at])
        {
            matches(path, pattern, path_at + 1, pattern_at + 1, memo)
        } else {
            false
        };
        memo.insert((path_at, pattern_at), result);
        result
    }

    matches(
        &path.chars().collect::<Vec<_>>(),
        &pattern.chars().collect::<Vec<_>>(),
        0,
        0,
        &mut BTreeMap::new(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{BaseGraph, GraphDocument};
    use cgrx_core::{Mode, Scope};
    use cgrx_languages::Span;

    fn doc(node_id: u64, name: &str, text: &str) -> GraphDocument {
        GraphDocument {
            node_id,
            qualified_name: name.to_string(),
            path: "src/lib.rs".to_string(),
            text: text.to_string(),
            span: Span { start: 0, end: 10 },
            provenance: CandidateProvenance::Syntax,
            semantic_fingerprint: None,
        }
    }

    fn base_scope() -> Scope {
        Scope {
            include: Vec::new(),
            exclude: Vec::new(),
            relation_kinds: Vec::new(),
            max_depth: 2,
        }
    }

    #[test]
    fn rrf_denominator_saturates_instead_of_overflowing() {
        let hits = [LaneHit {
            node_id: 7,
            raw_score: 1,
        }];
        let mut scores = BTreeMap::new();
        let mut reasons = BTreeMap::new();
        add_lane(
            &hits,
            4,
            u32::MAX,
            &mut scores,
            &mut reasons,
            "exact",
            |score, raw| score.exact = raw,
        );
        let score = scores.get(&7).expect("hit scored");
        assert!(
            score.rrf <= 1,
            "saturated denominator yields ~0, got {}",
            score.rrf
        );
    }

    #[test]
    fn default_and_new_preserve_environment_fallback() {
        assert_eq!(RetrievalEngine::default().hybrid, None);
        assert_eq!(RetrievalEngine::new(FusionProfile::default()).hybrid, None);
    }

    #[test]
    fn hybrid_override_is_local_and_last_setting_wins() {
        let engine = RetrievalEngine::default();
        let enabled = engine.with_hybrid(true);
        let disabled = enabled.with_hybrid(false);
        assert_eq!(engine.hybrid, None);
        assert_eq!(enabled.hybrid, Some(true));
        assert_eq!(disabled.hybrid, Some(false));
    }

    #[test]
    fn borrowed_documents_produce_identical_candidates() {
        let docs = vec![
            doc(1, "processData", "let x = 1; let y = 2; return x + y;"),
            doc(2, "transformValue", "let x = 1; let y = 2; return x + y;"),
            doc(3, "unrelated", "fn nothing() {}"),
        ];
        let borrowed = docs
            .iter()
            .map(|document| GraphDocumentRef {
                node_id: document.node_id,
                qualified_name: &document.qualified_name,
                path: &document.path,
                text: &document.text,
                span: document.span,
                provenance: document.provenance,
                semantic_fingerprint: document.semantic_fingerprint.as_deref(),
            })
            .collect::<Vec<_>>();
        let request = QueryRequest {
            task: "transformValue".to_owned(),
            scope: base_scope(),
            mode: Mode::Precise,
            token_budget: 1000,
        };
        let engine = RetrievalEngine::default().with_hybrid(true);
        let owned = engine.retrieve_scoped(&request, &docs, &[]).unwrap();
        let uncached = engine
            .retrieve_scoped_refs(&request, &borrowed, &[])
            .unwrap();
        assert_eq!(uncached, owned);
        let cache = Bm25Cache::default();
        for hybrid in [false, true] {
            let engine = engine.with_hybrid(hybrid);
            for task in ["transformValue", "let return", "process Data", "missing"] {
                let request = QueryRequest {
                    task: task.into(),
                    ..request.clone()
                };
                for documents in [&borrowed[..], &borrowed[..2], &borrowed[2..]] {
                    let baseline = engine
                        .retrieve_scoped_refs(&request, documents, &[])
                        .unwrap();
                    for _ in 0..2 {
                        assert_eq!(
                            engine
                                .retrieve_scoped_refs_cached(&request, documents, &[], &cache)
                                .unwrap(),
                            baseline
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn identifier_search_keeps_exact_evidence_and_hybrid_opt_in() {
        let docs = vec![
            doc(1, "HTTPRequest", "return send();"),
            doc(2, "http_request", "return send();"),
            doc(3, "dispatch", "return send();"),
            doc(4, "MetricsCollector", "return collect();"),
        ];
        let request = QueryRequest {
            task: "HTTPRequest".to_owned(),
            scope: base_scope(),
            mode: Mode::Precise,
            token_budget: 1000,
        };
        for hybrid in [false, true] {
            let engine = RetrievalEngine::default().with_hybrid(hybrid);
            let result = engine.retrieve_scoped(&request, &docs, &[]).unwrap();
            assert_eq!(result.candidates[0].node_id, 1);
            assert!(result.candidates[0].scores.exact > 0);
            let snake = result
                .candidates
                .iter()
                .find(|candidate| candidate.node_id == 2)
                .unwrap();
            assert!(snake.scores.bm25 > 0);
            assert_eq!(snake.scores.exact, 0);
            assert_eq!(snake.scores.structural > 0, hybrid);
            assert_eq!(
                result
                    .candidates
                    .iter()
                    .any(|candidate| candidate.node_id == 3),
                hybrid
            );
            assert!(
                !result
                    .candidates
                    .iter()
                    .any(|candidate| candidate.node_id == 4)
            );

            let borrowed = docs
                .iter()
                .map(|document| GraphDocumentRef {
                    node_id: document.node_id,
                    qualified_name: &document.qualified_name,
                    path: &document.path,
                    text: &document.text,
                    span: document.span,
                    provenance: document.provenance,
                    semantic_fingerprint: document.semantic_fingerprint.as_deref(),
                })
                .collect::<Vec<_>>();
            assert_eq!(
                engine
                    .retrieve_scoped_refs(&request, &borrowed, &[])
                    .unwrap(),
                result
            );
        }
    }

    #[test]
    fn structural_finds_renamed_symbol() {
        let docs = vec![
            doc(1, "processData", "let x = 1; let y = 2; return x + y;"),
            doc(2, "transformValue", "let x = 1; let y = 2; return x + y;"),
            doc(3, "unrelated", "fn nothing() {}"),
        ];
        let base = BaseGraph {
            generation: 1,
            path_hashes: BTreeMap::new(),
            edges: Vec::new(),
            documents: docs.clone(),
            arcs: Vec::new(),
        };
        let overlay = cgrx_store::DeltaOverlay::new(1);
        let view = SnapshotView::new(&base, &overlay).unwrap();
        let request = QueryRequest {
            task: "transformValue".to_string(),
            scope: base_scope(),
            mode: Mode::Precise,
            token_budget: 1000,
        };
        let engine = RetrievalEngine::new(FusionProfile::default()).with_hybrid(true);
        let result = engine.retrieve(&request, &view).unwrap();
        let ids: Vec<u64> = result.candidates.iter().map(|c| c.node_id).collect();
        assert!(ids.contains(&2), "exact match should be present");
        assert!(
            ids.contains(&1),
            "renamed symbol with same body should be present"
        );
    }

    #[test]
    fn structural_negative_no_match() {
        let docs = vec![
            doc(1, "calculateTotal", "let a = 5; return a * 2;"),
            doc(2, "printMessage", "console.log('hello');"),
        ];
        let base = BaseGraph {
            generation: 1,
            path_hashes: BTreeMap::new(),
            edges: Vec::new(),
            documents: docs.clone(),
            arcs: Vec::new(),
        };
        let overlay = cgrx_store::DeltaOverlay::new(1);
        let view = SnapshotView::new(&base, &overlay).unwrap();
        let request = QueryRequest {
            task: "calculateTotal".to_string(),
            scope: base_scope(),
            mode: Mode::Precise,
            token_budget: 1000,
        };
        let engine = RetrievalEngine::new(FusionProfile::default()).with_hybrid(true);
        let result = engine.retrieve(&request, &view).unwrap();
        let ids: Vec<u64> = result.candidates.iter().map(|c| c.node_id).collect();
        assert!(ids.contains(&1), "exact match should be present");
        assert!(!ids.contains(&2), "unrelated symbol should not match");
    }

    #[test]
    fn structural_lane_not_used_when_disabled() {
        let docs = vec![
            doc(1, "processData", "let x = 1; let y = 2; return x + y;"),
            doc(2, "transformValue", "let x = 1; let y = 2; return x + y;"),
        ];
        let base = BaseGraph {
            generation: 1,
            path_hashes: BTreeMap::new(),
            edges: Vec::new(),
            documents: docs.clone(),
            arcs: Vec::new(),
        };
        let overlay = cgrx_store::DeltaOverlay::new(1);
        let view = SnapshotView::new(&base, &overlay).unwrap();
        let request = QueryRequest {
            task: "transformValue".to_string(),
            scope: base_scope(),
            mode: Mode::Precise,
            token_budget: 1000,
        };
        let engine = RetrievalEngine::new(FusionProfile::default()).with_hybrid(false);
        let result = engine.retrieve(&request, &view).unwrap();
        let ids: Vec<u64> = result.candidates.iter().map(|c| c.node_id).collect();
        assert!(ids.contains(&2), "exact match should be present");
        assert!(
            !ids.contains(&1),
            "structural should not match when disabled"
        );
    }
}
