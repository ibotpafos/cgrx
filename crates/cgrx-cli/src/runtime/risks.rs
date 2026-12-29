//! Conservative change-risk candidates, not a whole-program bug detector.
use super::RuntimeConfig;
use super::*;
mod change_review;
mod impact;
mod missions;
mod review;
mod sites;
mod test_plan;
mod test_runs;

pub use test_runs::{TestCaseResult, TestOutcome, TestRunRecord};

const EVIDENCE_BYTES: usize = 2 * 1024 * 1024;
const GAP_EXCLUDED: u8 = 1 << 0;
const GAP_STALE: u8 = 1 << 1;
const GAP_PARSER: u8 = 1 << 2;
const GAP_DYNAMIC: u8 = 1 << 3;

#[derive(Default, Serialize, Deserialize)]
struct CoverageGapIndex {
    by_path: BTreeMap<String, u8>,
}

impl CoverageGapIndex {
    fn new(coverage: &CoverageMetadata) -> Self {
        let mut index = Self::default();
        for path in &coverage.excluded_paths {
            *index.by_path.entry(path.clone()).or_default() |= GAP_EXCLUDED;
        }
        for path in &coverage.stale_paths {
            *index.by_path.entry(path.clone()).or_default() |= GAP_STALE;
        }
        for range in &coverage.parser_error_ranges {
            *index.by_path.entry(range.path.clone()).or_default() |= GAP_PARSER;
        }
        for dispatch in &coverage.dynamic_dispatch {
            *index
                .by_path
                .entry(dynamic_dispatch_path(dispatch).to_owned())
                .or_default() |= GAP_DYNAMIC;
        }
        index
    }

    fn reasons(&self, path: &str) -> impl Iterator<Item = &'static str> {
        let flags = self.by_path.get(path).copied().unwrap_or_default();
        [
            (GAP_EXCLUDED, "EXCLUDED_PATH"),
            (GAP_STALE, "STALE_PATH"),
            (GAP_PARSER, "PARSER_ERROR_RANGE"),
            (GAP_DYNAMIC, "DYNAMIC_DISPATCH"),
        ]
        .into_iter()
        .filter_map(move |(mask, code)| (flags & mask != 0).then_some(code))
    }
}

#[derive(Serialize, Deserialize)]
pub struct RiskBaseline {
    sites: sites::Locations,
    snapshot: RepoSnapshot,
    path_hashes: BTreeMap<String, Hash32>,
    symbols: BTreeMap<u64, RiskSymbol>,
    edges: Vec<StoredArc>,
    by_path: BTreeMap<String, Vec<u64>>,
    coverage: CoverageGapIndex,
    traversal_truncated: bool,
    symbols_truncated: bool,
    edges_truncated: bool,
}

#[derive(Serialize, Deserialize)]
struct RiskSymbol {
    body_start: usize,
    incoming: Vec<usize>,
    incoming_truncated: bool,
    path: String,
    symbol: String,
    span: ByteRange,
    body_hash: Hash32,
    header: Option<Hash32>,
}

// On oversized graphs absence-based diagnostics are already suppressed.
// Spend the bounded scan on definitions before call-site records.
fn risk_documents(
    documents: &[StoredDocument],
    limit: usize,
) -> impl Iterator<Item = &StoredDocument> {
    documents
        .iter()
        .filter(move |d| documents.len() <= limit || d.provenance == "SYNTAX")
        .take(limit)
}

#[cfg(test)]
#[test]
fn capped_review_keeps_definitions_after_call_sites() {
    let mut docs =
        super::extraction::extract_path("demo.ts", b"function one(){two()} function two(){}")
            .unwrap()
            .documents;
    docs.sort_by_key(|d| d.provenance == "SYNTAX");
    assert!(docs.len() > 2);
    assert_eq!(
        risk_documents(&docs, 2)
            .filter(|d| d.provenance == "SYNTAX")
            .count(),
        2
    );
}

impl RiskBaseline {
    fn definitions<'a>(
        &'a self,
        paths: &'a BTreeSet<String>,
    ) -> impl Iterator<Item = &'a RiskSymbol> {
        paths
            .iter()
            .flat_map(|p| self.by_path.get(p).into_iter().flatten())
            .filter_map(|id| self.symbols.get(id))
    }

    #[must_use]
    pub fn revision(&self) -> &str {
        &self.snapshot.repo_revision
    }

    pub(super) fn from_stored(stored: &StoredIndex, live: Option<&StoredIndex>) -> Self {
        let config = RuntimeConfig::default();
        let scope = all_scope();
        let mut edges = definitive_stored_arcs(stored, &scope);
        // Call-site records are not retained in the baseline. Charge only
        // definitions and proven edges against its storage limits.
        let mut by_path = BTreeMap::<String, Vec<u64>>::new();
        let symbols_truncated = stored
            .documents
            .iter()
            .filter(|d| d.provenance == "SYNTAX")
            .nth(config.max_documents)
            .is_some();
        let mut symbols: BTreeMap<_, _> = risk_documents(&stored.documents, config.max_documents)
            .filter(|d| d.provenance == "SYNTAX")
            .map(|d| {
                by_path
                    .entry(d.path.to_string())
                    .or_default()
                    .push(d.node_id);
                (
                    d.node_id,
                    RiskSymbol {
                        body_start: d.body_start,
                        incoming: Vec::new(),
                        incoming_truncated: false,
                        path: d.path.to_string(),
                        symbol: d.qualified_name.to_string(),
                        span: ByteRange::new(d.span_start, d.span_end),
                        body_hash: body_hash(d),
                        header: impact::header(d),
                    },
                )
            })
            .collect();
        // Keep the original order within each group. Later edits to a cached
        // baseline still see incoming_truncated on every omitted target.
        if edges.len() > config.max_edges
            && let Some(live) = live
        {
            let removed: BTreeSet<_> = symbols
                .iter()
                .filter_map(|(&id, old)| {
                    (stored.path_hashes.get(&old.path) != live.path_hashes.get(&old.path)
                        && scan_helpers::matching_symbols(live, &old.symbol, Some(&old.path))
                            .is_empty())
                    .then_some(id)
                })
                .collect();
            edges.sort_by_key(|edge| !removed.contains(&edge.target));
        }
        // A focused review needs historical callers only for removed targets.
        // Remember omissions per target without retaining extra edge proofs.
        for (i, edge) in edges.iter().enumerate() {
            if let Some(target) = symbols.get_mut(&edge.target) {
                if i < config.max_edges {
                    target.incoming.push(i);
                } else {
                    target.incoming_truncated = true;
                }
            }
        }
        let site_count =
            stored.coverage.dynamic_dispatch.len() + stored.coverage.parser_error_ranges.len();
        let site_paths = live
            .filter(|_| site_count > config.max_documents)
            .map(|live| changed_paths(&stored.path_hashes, &live.path_hashes));
        RiskBaseline {
            sites: sites::locations(&stored.coverage, site_paths.as_ref()),
            snapshot: stored.snapshot.clone(),
            path_hashes: stored.path_hashes.clone(),
            symbols,
            symbols_truncated,
            edges_truncated: edges.len() > config.max_edges,
            edges: edges.into_iter().take(config.max_edges).cloned().collect(),
            by_path,
            coverage: CoverageGapIndex::new(&stored.coverage),
            traversal_truncated: stored.coverage.traversal_truncated,
        }
    }
}

enum ScanMode<'a> {
    Risks(&'a [TestRunRecord]),
    Impact,
    Review,
}

impl Runtime {
    /// Retain only bounded proven relation metadata and source identities,
    /// not a second full index.
    #[must_use]
    pub fn risk_baseline(&self) -> RiskBaseline {
        RiskBaseline::from_stored(&self.stored, None)
    }

    #[must_use]
    pub fn risk_baseline_for(&self, live: &Self) -> RiskBaseline {
        RiskBaseline::from_stored(&self.stored, Some(&live.stored))
    }

    /// Resolve a commit expression without checking out or modifying Git state.
    pub fn resolve_commit(root: &Path, revision: &str) -> Result<String, RuntimeError> {
        git_helpers::resolve_commit(root, revision)
    }

    /// Build an isolated syntax baseline from the pinned commit's blobs.
    /// Current compiler artifacts cannot attest historical source content.
    pub fn risk_baseline_at_commit(
        root: &Path,
        revision: &str,
    ) -> Result<RiskBaseline, RuntimeError> {
        Self::risk_baseline_at_commit_for(root, revision, None)
    }

    pub fn risk_baseline_at_commit_for(
        root: &Path,
        revision: &str,
        live: Option<&Self>,
    ) -> Result<RiskBaseline, RuntimeError> {
        let revision = Self::resolve_commit(root, revision)?;
        let cache = index_helpers::review_cache(root, &revision, live.map(|r| &r.stored.snapshot));
        if let Some((owner, key)) = &cache
            && let Some(bytes) = owner.read(key)
            && let Ok(base) = serde_json::from_slice::<RiskBaseline>(&bytes)
            && base.revision() == revision
            && base
                .symbols
                .values()
                .all(|s| s.incoming.iter().all(|&i| i < base.edges.len()))
        {
            return Ok(base);
        }
        let stored = index_helpers::committed_index(root, &revision, None)?;
        let base = RiskBaseline::from_stored(&stored, live.map(|r| &*r.stored));
        drop(stored);
        if let Some((owner, key)) = cache
            && let Ok(bytes) = serde_json::to_vec(&base)
        {
            owner.write(&key, &bytes);
            owner.maintain();
        }
        Ok(base)
    }

    /// Old caller proofs are needed only for removals. Never publish or cache
    /// this path-limited baseline as a full historical graph.
    pub fn review_historical_paths(
        &self,
        root: &Path,
        revision: &str,
        limit: usize,
        cursor: Option<&str>,
    ) -> Result<Option<Value>, RuntimeError> {
        let revision = Self::resolve_commit(root, revision)?;
        let status = self.worktree_status(root)?;
        if refresh_status(&status)?.0 != self.base_snapshot.repo_revision {
            return Err(RuntimeError::new(
                "revision_changed",
                "HEAD changed during review",
            ));
        }
        let paths = historical_paths(root, &revision, &status)?;
        let stored = index_helpers::committed_index(root, &revision, Some(&paths))?;
        let baseline = RiskBaseline::from_stored(&stored, None);
        if baseline.symbols_truncated
            || baseline.symbols.values().any(|old| {
                scan_helpers::matching_symbols(&self.stored, &old.symbol, Some(&old.path))
                    .is_empty()
            })
        {
            return Ok(None);
        }
        let report = self.scan_changes(
            &baseline,
            root,
            limit,
            ScanMode::Review,
            Some(&paths),
            cursor,
        )?;
        let mut report = self.enrich_review(root, limit, report)?;
        report["baseline_scope"] = json!("changed_paths");
        report["baseline_cache_hit"] = json!(false);
        report["analysis_cache_hit"] = json!(false);
        Ok(Some(report))
    }

    pub fn scan_risks(
        &self,
        baseline: &RiskBaseline,
        root: &Path,
        limit: usize,
    ) -> Result<Value, RuntimeError> {
        self.scan_risks_with_test_runs(baseline, root, limit, &[])
    }

    /// Scan change risks, annotating `verification_plan` candidates covered by
    /// recorded real test runs. Without runs the plan keeps `not_run`; a run
    /// annotates a candidate only on exact revision and file-hash match.
    pub fn scan_risks_with_test_runs(
        &self,
        baseline: &RiskBaseline,
        root: &Path,
        limit: usize,
        runs: &[TestRunRecord],
    ) -> Result<Value, RuntimeError> {
        self.scan_changes(baseline, root, limit, ScanMode::Risks(runs), None, None)
    }

    pub fn analyze_change_impact(
        &self,
        baseline: &RiskBaseline,
        root: &Path,
        limit: usize,
    ) -> Result<Value, RuntimeError> {
        self.scan_changes(baseline, root, limit, ScanMode::Impact, None, None)
    }

    /// MCP calls this immediately after refresh. Reuse that Git observation
    /// for HEAD only. Historical diffs still need a separate Git comparison.
    pub fn refreshed_analysis(
        &mut self,
        baseline: &RiskBaseline,
        root: &Path,
        limit: usize,
        review: bool,
    ) -> Result<Value, RuntimeError> {
        self.refreshed_analysis_page(baseline, root, limit, review, None)
    }

    pub fn refreshed_analysis_page(
        &mut self,
        baseline: &RiskBaseline,
        root: &Path,
        limit: usize,
        review: bool,
        cursor: Option<&str>,
    ) -> Result<Value, RuntimeError> {
        let scan = self
            .untracked_scan_cache
            .as_ref()
            .filter(|s| baseline.revision() == self.base_snapshot.repo_revision && !s.truncated);
        // All impact sections are capped independently. Reuse a complete
        // report across limits only when every section still fits.
        let hit = scan.and_then(|s| s.analysis.as_ref()).filter(|entry| {
            cursor.is_none()
                && (entry.get("site_coverage").is_some() == review
                    || (entry["coverage_gap_count"] == 0
                        && entry.get("site_coverage").is_none_or(|s| {
                            s["unchanged_dynamic"] == 0
                                && s["unchanged_parser"] == 0
                                && s["reparsed"] == 0
                        })))
                && (1..=50).contains(&limit)
                && entry.as_object().is_some_and(|sections| {
                    sections
                        .values()
                        .filter_map(Value::as_array)
                        .all(|rows| rows.len() <= limit)
                })
        });
        let reused = hit.is_some();
        let mut report = if let Some(entry) = hit {
            entry.clone()
        } else {
            let report = self.scan_changes(
                baseline,
                root,
                limit,
                if review {
                    ScanMode::Review
                } else {
                    ScanMode::Impact
                },
                scan.map(|s| &s.discovered),
                cursor,
            )?;
            // Never pin transient verification failures or unindexed inputs.
            if cursor.is_none()
                && scan.is_some()
                && report["unindexed_changed_path_count"] == 0
                && report["coverage_gaps"]
                    .as_array()
                    .is_some_and(|gaps| gaps.iter().all(|g| g["code"] == "DYNAMIC_DISPATCH"))
                && report["truncated"] == false
                && let Some(s) = &mut self.untracked_scan_cache
            {
                s.analysis = Some(report.clone());
            }
            report
        };
        if review {
            report = self.enrich_review(root, limit, report)?;
            report["baseline_scope"] = json!("full");
        } else {
            report.as_object_mut().unwrap().remove("site_coverage");
        }
        report["analysis_cache_hit"] = json!(reused);
        Ok(report)
    }

    fn scan_changes(
        &self,
        baseline: &RiskBaseline,
        root: &Path,
        limit: usize,
        mode: ScanMode<'_>,
        refreshed: Option<&BTreeSet<String>>,
        cursor: Option<&str>,
    ) -> Result<Value, RuntimeError> {
        let runs = match mode {
            ScanMode::Risks(runs) => Some(runs),
            _ => None,
        };
        if !(1..=50).contains(&limit) {
            return Err(RuntimeError::new(
                "cgrx.invalid_arguments",
                "limit must be 1..50",
            ));
        }
        let mut changed = changed_paths(&baseline.path_hashes, &self.stored.path_hashes);
        let config = RuntimeConfig::default();
        let mut partial_reason = None;
        let mut gaps = BTreeSet::<(String, String)>::new();
        // The graph only hashes registered language packs. Git may report edits
        // to other first-party sources (for example C++ or Swift) that would
        // otherwise disappear from a change-risk report without a warning.
        let status;
        let (revision, mut worktree_paths) = if let Some(paths) = refreshed {
            status = Vec::new();
            (self.base_snapshot.repo_revision.clone(), paths.clone())
        } else {
            status = self.worktree_status(root)?;
            refresh_status(&status)?
        };
        if revision != self.base_snapshot.repo_revision {
            return Err(RuntimeError::new(
                "revision_changed",
                "watched HEAD changed; retry after refresh",
            ));
        }
        if refreshed.is_none() && baseline.revision() != self.base_snapshot.repo_revision {
            worktree_paths = historical_paths(root, baseline.revision(), &status)?;
        }
        // Git collapses an untracked directory into one path. Preserve the gap
        // for unknown files, symlinks, or unreadable directories.
        if worktree_paths.contains(".cgrx/") && memory_files_only(root).unwrap_or(false) {
            worktree_paths.remove(".cgrx/");
        }
        if runs.is_none() && worktree_paths.iter().any(|p| p.ends_with('/')) {
            expand_review_dirs(root, &mut worktree_paths);
        }
        // Hash deltas also contain ignored resolution inputs and synthetic
        // blockers. Only Git can establish membership in the selected diff.
        changed.retain(|path| {
            worktree_paths.contains(path)
                // Preserve stale-source diagnostics if an edit was reverted
                // on disk between refresh and proof verification.
                || (baseline.revision() == self.base_snapshot.repo_revision
                    && self.untracked_scan_cache.as_ref().is_some_and(|s| s.expanded.contains(path)))
                || path
                    .match_indices('/')
                    .any(|(i, _)| worktree_paths.contains(&path[..=i]))
        });
        let unindexed_changed_paths: Vec<_> = worktree_paths
            .difference(&changed)
            .filter(|path| {
                !self.stored.path_hashes.contains_key(*path)
                    && !baseline.path_hashes.contains_key(*path)
            })
            .cloned()
            .collect();
        for path in &unindexed_changed_paths {
            gaps.insert((path.clone(), "UNINDEXED_CHANGED_PATH".to_owned()));
        }
        if !unindexed_changed_paths.is_empty() && partial_reason.is_none() {
            partial_reason = Some("UNINDEXED_CHANGED_PATH".to_owned());
        }
        // Impact consumers come from live incoming edges. Only removed
        // definitions need historical callers and their retained call sites.
        let focused = runs.is_none();
        let mut missing_edges = !focused && baseline.edges_truncated;
        let mut paths = changed.clone();
        let mut selected = Vec::new();
        if focused {
            for old in baseline.definitions(&changed) {
                if !scan_helpers::matching_symbols(&self.stored, &old.symbol, Some(&old.path))
                    .is_empty()
                {
                    continue;
                }
                missing_edges |= old.incoming_truncated;
                for &i in &old.incoming {
                    let edge = &baseline.edges[i];
                    if let Some(caller) = baseline.symbols.get(&edge.source) {
                        paths.insert(caller.path.clone());
                        selected.push(edge);
                    }
                }
            }
        }
        let docs: Vec<_> = if focused {
            paths
                .iter()
                .flat_map(|p| scan_helpers::path_documents(&self.stored, p))
                .take(config.max_documents + 1)
                .collect()
        } else {
            risk_documents(&self.stored.documents, config.max_documents).collect()
        };
        let scope = impact::call_scope();
        let mut query = scan_helpers::ScopedQuery::for_task(&self.stored, &scope, path_in_scope);
        let live_arcs = if focused {
            docs.iter()
                .filter(|d| !selected.is_empty() && d.provenance == "SYNTAX")
                .flat_map(|d| query.outgoing_arcs(&self.stored, d.node_id))
                .filter(|e| e.kind == RelationKind::Calls)
                .take(config.max_edges + 1)
                .collect()
        } else {
            definitive_stored_arcs(&self.stored, &all_scope())
        };
        let budget_exceeded = if focused {
            docs.len() > config.max_documents || live_arcs.len() > config.max_edges
        } else {
            self.stored.documents.len() > config.max_documents
                || self.stored.arcs.len() > config.max_edges
        };
        let mut partial = baseline.symbols_truncated || missing_edges || budget_exceeded;
        if partial {
            partial_reason = Some("SCAN_BUDGET_EXCEEDED".to_owned());
            gaps.insert((".".to_owned(), "SCAN_BUDGET_EXCEEDED".to_owned()));
        }
        if baseline.snapshot.repo_revision == super::git_helpers::UNBORN_REVISION {
            if !partial {
                partial_reason = Some("NO_COMMITTED_BASELINE".to_owned());
            }
            partial = true;
            gaps.insert((".".to_owned(), "NO_COMMITTED_BASELINE".to_owned()));
        }
        if baseline.traversal_truncated || self.stored.coverage.traversal_truncated {
            partial = true;
            if partial_reason.is_none() {
                partial_reason = Some("INDEX_TRAVERSAL_TRUNCATED".to_owned());
            }
            gaps.insert((".".to_owned(), "INDEX_TRAVERSAL_TRUNCATED".to_owned()));
        }
        let baseline_gap_index = &baseline.coverage;
        let mut current_gap_index = CoverageGapIndex::new(&self.stored.coverage);
        let mut current = BTreeMap::<(&str, &str), Vec<&StoredDocument>>::new();
        let mut current_by_id = BTreeMap::<u64, Vec<&StoredDocument>>::new();
        let mut names = BTreeSet::new();
        let mut calls = BTreeMap::<(&str, &str), Vec<&StoredDocument>>::new();
        for d in docs.into_iter().take(config.max_documents) {
            if d.provenance == "SYNTAX" {
                current
                    .entry((&d.path, &d.qualified_name))
                    .or_default()
                    .push(d);
                current_by_id.entry(d.node_id).or_default().push(d);
                names.insert(d.qualified_name.as_str());
            }
            if d.provenance == "CALLS" {
                calls
                    .entry((&d.path, &d.qualified_name))
                    .or_default()
                    .push(d);
            }
        }
        for group in current.values_mut().filter(|docs| docs.len() > 1) {
            group.sort_by_key(|doc| doc.body_start);
        }
        // Keep one actual proof per live pair; do not reuse a baseline callsite
        // whose byte span or source hash may no longer describe the working tree.
        let live_pairs: BTreeMap<_, _> = live_arcs
            .iter()
            .take(config.max_edges)
            .filter_map(|e| {
                e.evidence
                    .as_ref()
                    .map(|proof| ((e.source, e.target), proof))
            })
            .collect();
        let resolved: BTreeSet<_> = live_arcs
            .into_iter()
            .take(config.max_edges)
            .filter_map(|e| {
                e.evidence
                    .as_ref()
                    .map(|p| (p.path.as_str(), p.span.start, p.span.end))
            })
            .collect();
        let site_report = if matches!(mode, ScanMode::Review) && !partial {
            sites::scope(
                root,
                baseline,
                &self.stored,
                &changed,
                &current,
                &mut current_gap_index,
            )
        } else {
            sites::Report::default()
        };
        for path in &changed {
            for reason in current_gap_index.reasons(path) {
                gaps.insert((path.clone(), reason.to_owned()));
            }
            if !self.stored.path_hashes.contains_key(path)
                && !baseline.path_hashes.contains_key(path)
            {
                gaps.insert((path.clone(), "UNINDEXED_CHANGED_PATH".to_owned()));
            }
        }
        let mut findings = Vec::new();
        let mut impacts = Vec::new();
        let mut dedup = BTreeSet::new();
        let mut evidence = EvidenceReader {
            root,
            hashes: &self.stored.path_hashes,
            cache: BTreeMap::new(),
            bytes_left: EVIDENCE_BYTES,
        };
        let global_incomplete = partial || !gaps.is_empty();
        let mut inspected = 0;
        let edges = if focused {
            selected
        } else {
            baseline.edges.iter().collect()
        };
        for edge in edges {
            let (Some(caller), Some(target)) = (
                baseline.symbols.get(&edge.source),
                baseline.symbols.get(&edge.target),
            ) else {
                continue;
            };
            if !changed.contains(&caller.path) && !changed.contains(&target.path) {
                continue;
            }
            inspected += 1;
            if findings.len() > limit {
                partial = true;
                if partial_reason.is_none() {
                    partial_reason = Some("RESULT_LIMIT".to_owned());
                }
                gaps.insert((".".to_owned(), "RESULT_LIMIT".to_owned()));
                break;
            }
            let mut material_gap = false;
            let mut relation_gap = false;
            for path in [&caller.path, &target.path] {
                for gap_index in [baseline_gap_index, &current_gap_index] {
                    for reason in gap_index.reasons(path) {
                        gaps.insert((path.clone(), reason.to_owned()));
                        relation_gap = true;
                        // Missing other calls is not counter-evidence to a
                        // definitive positive edge. Keep absence checks strict.
                        material_gap |= reason != "DYNAMIC_DISPATCH";
                    }
                }
            }
            if material_gap {
                partial = true;
                continue;
            }
            let Some(callers) = current.get(&(caller.path.as_str(), caller.symbol.as_str())) else {
                continue;
            };
            let [now_caller] = callers.as_slice() else {
                partial = true;
                gaps.insert((caller.path.clone(), "AMBIGUOUS_CALLER".to_owned()));
                continue;
            };
            if let Some(targets) = current.get(&(target.path.as_str(), target.symbol.as_str())) {
                if let [now_target] = targets.as_slice()
                    && body_hash(now_target) != target.body_hash
                    && let Some(current_edge) =
                        live_pairs.get(&(now_caller.node_id, now_target.node_id))
                    && dedup.insert((
                        "impact",
                        caller.path.clone(),
                        caller.symbol.clone(),
                        target.symbol.clone(),
                    ))
                {
                    let Some(line) = evidence.line(&caller.path, now_caller.span_start) else {
                        partial = true;
                        if partial_reason.is_none() {
                            partial_reason = Some("SOURCE_UNVERIFIED_OR_BUDGET".to_owned());
                        }
                        gaps.insert((
                            caller.path.clone(),
                            "SOURCE_UNVERIFIED_OR_BUDGET".to_owned(),
                        ));
                        continue;
                    };
                    if evidence.line(&target.path, now_target.span_start).is_none() {
                        partial = true;
                        if partial_reason.is_none() {
                            partial_reason = Some("SOURCE_UNVERIFIED_OR_BUDGET".to_owned());
                        }
                        gaps.insert((
                            target.path.clone(),
                            "SOURCE_UNVERIFIED_OR_BUDGET".to_owned(),
                        ));
                        continue;
                    }
                    if impacts.len() >= limit {
                        partial = true;
                        if partial_reason.is_none() {
                            partial_reason = Some("RESULT_LIMIT".to_owned());
                        }
                        gaps.insert((".".to_owned(), "RESULT_LIMIT".to_owned()));
                        continue;
                    }
                    impacts.push(json!({"rule":"CHANGED_CALLEE_IMPACT","severity":"info","confidence":"candidate","path":caller.path,"line":line,"caller":{"path":caller.path,"symbol":caller.symbol,"span":{"start":now_caller.span_start,"end":now_caller.span_end}},"current_source_hash":self.stored.path_hashes.get(&caller.path),"changed_target":{"path":target.path,"symbol":target.symbol},"base_edge":edge.evidence,"current_edge":current_edge,"verification":"Review this caller and run its tests; a changed dependency is not itself a bug."}));
                }
                continue;
            }
            // Absence alone is insufficient. Require prior exact proof, unchanged caller,
            // retained parsed call, clean coverage and no current alternate resolution.
            if global_incomplete
                || relation_gap
                || body_hash(now_caller) != caller.body_hash
                || names.contains(target.symbol.as_str())
                || (focused
                    && !scan_helpers::matching_symbols(&self.stored, &target.symbol, None)
                        .is_empty())
            {
                continue;
            }
            let Some(candidates) = calls.get(&(caller.path.as_str(), target.symbol.as_str()))
            else {
                continue;
            };
            for call in candidates {
                if call.span_start < now_caller.body_start
                    || call.span_end > now_caller.body_end
                    || resolved.contains(&(call.path.as_str(), call.span_start, call.span_end))
                {
                    continue;
                }
                if !dedup.insert((
                    "removed",
                    call.path.to_string(),
                    call.span_start.to_string(),
                    target.symbol.clone(),
                )) {
                    continue;
                }
                let Some(line) = evidence.line(&call.path, call.span_start) else {
                    partial = true;
                    if partial_reason.is_none() {
                        partial_reason = Some("SOURCE_UNVERIFIED_OR_BUDGET".to_owned());
                    }
                    gaps.insert((
                        call.path.to_string(),
                        "SOURCE_UNVERIFIED_OR_BUDGET".to_owned(),
                    ));
                    continue;
                };
                findings.push(json!({"rule":"REMOVED_TARGET_RETAINED_CALL","severity":"warning","confidence":"candidate","path":call.path,"line":line,"span":{"start":call.span_start,"end":call.span_end},"caller":caller.symbol,"removed_target":{"path":target.path,"symbol":target.symbol,"base_span":target.span},"base_edge":edge.evidence,"current_source_hash":self.stored.path_hashes.get(call.path.as_str()),"verification":"Check whether the call now resolves through an import or dynamic binding; otherwise update/remove it and run the compiler or tests."}));
                if findings.len() > limit {
                    partial = true;
                    gaps.insert((".".to_owned(), "RESULT_LIMIT".to_owned()));
                    break;
                }
            }
        }
        // One extra verified candidate distinguishes a full page from truncation.
        findings.truncate(limit);
        if findings.len() + impacts.len() > limit {
            impacts.truncate(limit.saturating_sub(findings.len()));
            partial = true;
            if partial_reason.is_none() {
                partial_reason = Some("RESULT_LIMIT".to_owned());
            }
            gaps.insert((".".to_owned(), "RESULT_LIMIT".to_owned()));
        }
        let Some(runs) = runs else {
            let key = blake3::hash(
                &serde_json::to_vec(&(
                    root.to_string_lossy(),
                    baseline.revision(),
                    self.snapshot(),
                    &worktree_paths,
                ))
                .unwrap(),
            )
            .to_hex();
            let offset = match cursor {
                None => 0,
                Some(token) => token
                    .split_once(':')
                    .filter(|(id, _)| *id == key.as_str())
                    .and_then(|(_, n)| n.parse::<usize>().ok())
                    .filter(|&n| n > 0)
                    .ok_or_else(|| {
                        RuntimeError::new(
                            "cgrx.invalid_arguments",
                            "invalid or stale review cursor",
                        )
                    })?,
            };
            // Caller evidence depends on the selected symbols. Keep it out of
            // the stable offset space used to page through worktree gaps.
            let mut page_gaps = BTreeSet::new();
            let mut result = impact::summarize(
                &self.stored,
                baseline,
                &changed,
                &current,
                &findings,
                &mut impact::LiveReview {
                    evidence: &mut evidence,
                    gaps: &mut page_gaps,
                    coverage: &current_gap_index,
                    budget_exceeded,
                    offset,
                },
                limit,
            );
            let total = [
                result["total_changes"].as_u64().unwrap() as usize,
                changed.len(),
                unindexed_changed_paths.len(),
                gaps.len(),
            ]
            .into_iter()
            .max()
            .unwrap();
            if offset > 0 && offset >= total {
                return Err(RuntimeError::new(
                    "cgrx.invalid_arguments",
                    "review cursor outside change set",
                ));
            }
            let end = offset + limit;
            if matches!(mode, ScanMode::Review) {
                result["site_coverage"] = site_report.page(&changed, &gaps, offset, limit);
                if end < total
                    && !partial
                    && gaps.is_empty()
                    && page_gaps.is_empty()
                    && result["truncated"] == false
                    && result["ambiguous_symbols"] == false
                {
                    result["pagination_only"] = json!(true);
                }
            }
            result["next_cursor"] = json!((end < total).then(|| format!("{key}:{end}")));
            page_gaps.retain(|pair| !gaps.contains(pair));
            let truncated = result["truncated"] == true || end < total || page_gaps.len() > limit;
            let incomplete = partial
                || !gaps.is_empty()
                || !page_gaps.is_empty()
                || truncated
                || result["ambiguous_symbols"] == true;
            result.as_object_mut().unwrap().extend(json!({
                "snapshot":self.snapshot(),"base_revision":baseline.revision(),
                "changed_paths":changed.iter().skip(offset).take(limit).collect::<Vec<_>>(),"changed_path_count":changed.len(),
                "unindexed_changed_paths":unindexed_changed_paths.iter().skip(offset).take(limit).collect::<Vec<_>>(),
                "unindexed_changed_path_count":unindexed_changed_paths.len(),
                "coverage_gaps":gaps.iter().skip(offset).take(limit).map(|(path,code)|json!({"path":path,"code":code})).collect::<Vec<_>>(),
                "coverage_gap_count":gaps.len(),
                "page_gaps":page_gaps.iter().take(limit).map(|(path,code)|json!({"path":path,"code":code})).collect::<Vec<_>>(),
                "page_gap_count":page_gaps.len(),
                "partial":incomplete,"partial_reason":partial_reason,
                "truncated":truncated || gaps.contains(&(".".to_owned(),"RESULT_LIMIT".to_owned()))
            }).as_object().unwrap().clone());
            return Ok(result);
        };
        let mut verification_plan = review::build(
            &self.stored,
            &impacts,
            review::ReviewIndex {
                pairs: &live_pairs,
                by_name: &current,
                by_id: &current_by_id,
                coverage_gaps: &current_gap_index,
            },
            &mut evidence,
            limit,
            &mut gaps,
        );
        test_runs::apply(
            &mut verification_plan,
            runs,
            &self.snapshot().repo_revision,
            &self.stored.path_hashes,
        );
        partial |= !gaps.is_empty();
        verification_plan["partial"] = json!(partial);
        verification_plan["review_findings"] = json!((0..findings.len()).collect::<Vec<_>>());
        verification_plan["review_changed_paths"] = json!(!changed.is_empty());
        verification_plan["review_unindexed_changed_paths"] =
            json!(!unindexed_changed_paths.is_empty());
        let gap_count = gaps.len();
        let baseline_limitation = if baseline.snapshot.repo_revision
            == super::git_helpers::UNBORN_REVISION
        {
            "Compares working tree with an empty base before the first commit."
        } else if baseline.revision() != self.base_snapshot.repo_revision {
            "Compares the current working tree, including committed and uncommitted changes, with base_revision; the historical baseline uses syntax evidence, without current compiler artifacts."
        } else {
            "Compares the current working tree with HEAD."
        };
        let gap_rows = gaps
            .iter()
            .take(20)
            .map(|(path, code)| json!({"path":path,"code":code}))
            .collect::<Vec<_>>();
        let change_plan = missions::build(missions::MissionInput {
            snapshot: self.snapshot().clone(),
            base_revision: &baseline.snapshot.repo_revision,
            findings: &findings,
            impacts: &impacts,
            verification_plan: &verification_plan,
            changed_paths: &changed,
            gaps: &gap_rows,
            partial,
        });
        Ok(
            json!({"snapshot":self.snapshot(),"base_revision":baseline.snapshot.repo_revision,"mode":"changes","findings":findings,"impacts":impacts,"verification_plan":verification_plan,"change_plan":change_plan,"partial":partial,"partial_reason":partial_reason,"coverage_gaps":gap_rows,"coverage_gap_count":gap_count,"coverage_gaps_truncated":gap_count>20,"inspected_base_edges":inspected,"changed_paths":changed.iter().take(20).collect::<Vec<_>>(),"changed_path_count":changed.len(),"unindexed_changed_paths":unindexed_changed_paths.iter().take(20).collect::<Vec<_>>(),"unindexed_changed_path_count":unindexed_changed_paths.len(),"evidence_bytes":EVIDENCE_BYTES-evidence.bytes_left,"limitations":["Candidates, not confirmed bugs; no whole-program absence proof.","Unindexed worktree paths are live Git observations, not snapshot-bound graph evidence; inspect them directly.",baseline_limitation,"Cycles, architecture rules and data-flow bugs are not covered by this first slice."]}),
        )
    }
}

fn memory_files_only(root: &Path) -> std::io::Result<bool> {
    let dir = root.join(".cgrx");
    if !dir.symlink_metadata()?.is_dir() {
        return Ok(false);
    }
    let mut found = false;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        match entry.file_name().to_str() {
            Some("WRITER.lock") if kind.is_file() => found = true,
            Some("memory") if kind.is_dir() => {
                for file in std::fs::read_dir(entry.path())? {
                    let file = file?;
                    if file.file_name() == "decisions"
                        && file.file_type()?.is_dir()
                        && std::fs::read_dir(file.path())?.next().is_none()
                    {
                        continue;
                    }
                    if file.file_name() != "agent.mv2" || !file.file_type()?.is_file() {
                        return Ok(false);
                    }
                    found = true;
                }
            }
            _ => return Ok(false),
        }
    }
    Ok(found)
}

// Keep collapsed paths as explicit gaps if Git cannot enumerate them completely.
fn expand_review_dirs(root: &Path, paths: &mut BTreeSet<String>) {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let dirs: Vec<_> = paths.iter().filter(|p| p.ends_with('/')).cloned().collect();
    if dirs.len() > 256 {
        return;
    }
    let Ok(mut git) = Command::new(crate::git_executable())
        .current_dir(root)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "--literal-pathspecs",
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
        ])
        .args(&dirs)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let mut bytes = Vec::new();
    let read = git
        .stdout
        .take()
        .unwrap()
        .take(1_048_577)
        .read_to_end(&mut bytes);
    if !git.wait().is_ok_and(|s| s.success()) || read.is_err() || bytes.len() > 1_048_576 {
        return;
    }
    let Ok(names) = std::str::from_utf8(&bytes) else {
        return;
    };
    let files: Vec<_> = names.split_terminator('\0').collect();
    if files.len() > 4096 {
        return;
    }
    for dir in dirs {
        let mut children = files.iter().filter(|p| p.starts_with(&dir)).peekable();
        if children.peek().is_some() {
            paths.remove(&dir);
            paths.extend(children.map(|p| (*p).to_owned()));
        }
    }
}

fn historical_paths(
    root: &Path,
    revision: &str,
    status: &[u8],
) -> Result<BTreeSet<String>, RuntimeError> {
    // HEAD-relative edits can undo a committed change. Keep only untracked
    // entries from status and ask Git for tracked paths at the selected base.
    let paths = git_bytes(
        root,
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--name-only",
            "-z",
            "--no-renames",
            revision,
            "--",
        ],
    )?;
    Ok(status
        .split(|b| *b == 0)
        .filter_map(|s| s.strip_prefix(b"? "))
        .chain(paths.split(|b| *b == 0).filter(|s| !s.is_empty()))
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect())
}

fn all_scope() -> Scope {
    Scope {
        include: vec!["**".to_owned()],
        exclude: vec![],
        relation_kinds: vec![RelationKind::Calls],
        max_depth: 1,
    }
}
fn previous_definitions<'a>(
    baseline: &'a RiskBaseline,
    changed: &'a BTreeSet<String>,
) -> BTreeMap<(&'a str, &'a str), Vec<&'a RiskSymbol>> {
    let mut groups = BTreeMap::new();
    for old in baseline.definitions(changed) {
        groups
            .entry((old.path.as_str(), old.symbol.as_str()))
            .or_insert_with(Vec::new)
            .push(old);
    }
    for group in groups.values_mut() {
        group.sort_by_key(|s| s.body_start);
    }
    groups
}

// For overloads, require the entire group at the same relative offsets. Never pick
// a likely target from a changed or reordered overload set.
fn unchanged_group(old: &[&RiskSymbol], docs: &[&StoredDocument]) -> bool {
    if old.len() != docs.len() {
        return false;
    }
    old.iter().zip(docs).all(|(o, d)| {
        o.body_start - old[0].body_start == d.body_start - docs[0].body_start
            && o.body_hash == body_hash(d)
    })
}

fn body_hash(d: &StoredDocument) -> Hash32 {
    Hash32(*blake3::hash(d.search_text.as_bytes()).as_bytes())
}
struct EvidenceReader<'a> {
    root: &'a Path,
    hashes: &'a BTreeMap<String, Hash32>,
    cache: BTreeMap<String, Option<Vec<u8>>>,
    bytes_left: usize,
}
impl EvidenceReader<'_> {
    fn line(&mut self, path: &str, offset: usize) -> Option<usize> {
        if !self.cache.contains_key(path) {
            let data = (|| {
                if self.bytes_left == 0 {
                    return None;
                }
                let canonical = self.root.join(path).canonicalize().ok()?;
                if !canonical.starts_with(self.root) {
                    return None;
                }
                let mut data = Vec::new();
                fs::File::open(canonical)
                    .ok()?
                    .take((self.bytes_left + 1) as u64)
                    .read_to_end(&mut data)
                    .ok()?;
                let fits = data.len() <= self.bytes_left;
                self.bytes_left = self.bytes_left.saturating_sub(data.len());
                if !fits || self.hashes.get(path) != Some(&Hash32(*blake3::hash(&data).as_bytes()))
                {
                    return None;
                }
                Some(data)
            })();
            self.cache.insert(path.to_owned(), data);
        }
        let data = self.cache.get(path)?.as_ref()?;
        Some(1 + data.get(..offset)?.iter().filter(|b| **b == b'\n').count())
    }
}
