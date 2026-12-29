//! MCP adapter over the local runtime.
mod validation;
pub(crate) use validation::isolated_check;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::env;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use cgrx_cli::{OrientPreparation, Runtime, RuntimeEvidenceFormat, TestRunRecord};
use cgrx_core::{
    CapsuleStatus, EvidenceSelector, Hash32, QueryRequest, RelationKind, RepoSnapshot, Scope,
    SymbolSelector, canonical_hash,
};
use cgrx_mcp::{BackendError, ToolBackend, revision_bound_handle};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) struct RuntimeMcpBackend {
    quality_worker: Option<cgrx_cli::QualityWorker>,
    quality_refresh_due: Option<Instant>,
    risk_baseline: Option<cgrx_cli::RiskBaseline>,
    validation_cache: validation::Cache,
    runtime: Runtime,
    watch_root: Option<PathBuf>,
    managed_state: Option<PathBuf>,
    scip_index: Option<PathBuf>,
    imported_scip_hash: Option<Hash32>,
    observed_scip: Option<(ScipFileStamp, Hash32)>,
    expansions: BTreeMap<String, ExpansionState>,
    expansion_order: VecDeque<String>,
    orient_preparations: BTreeMap<Hash32, Arc<OrientPreparation>>,
    orient_preparation_order: VecDeque<Hash32>,
    next_handle_cursor: u64,
    skip_refresh: bool,
}

const ORIENT_PREPARATION_CACHE_LIMIT: usize = 8;
const EXPANSION_CACHE_LIMIT: usize = 32;

#[derive(Clone, Copy, Eq, PartialEq)]
struct ScipFileStamp {
    length: u64,
    modified: SystemTime,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
    #[cfg(unix)]
    changed_seconds: i64,
    #[cfg(unix)]
    changed_nanoseconds: i64,
}

impl ScipFileStamp {
    fn read(path: &Path) -> Result<Self, BackendError> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::metadata(path)
            .map_err(|error| BackendError::new("scip_read", error.to_string()))?;
        Ok(Self {
            length: metadata.len(),
            modified: metadata
                .modified()
                .map_err(|error| BackendError::new("scip_read", error.to_string()))?,
            #[cfg(unix)]
            device: metadata.dev(),
            #[cfg(unix)]
            inode: metadata.ino(),
            #[cfg(unix)]
            changed_seconds: metadata.ctime(),
            #[cfg(unix)]
            changed_nanoseconds: metadata.ctime_nsec(),
        })
    }
}

#[derive(Clone)]
struct ExpansionState {
    request: QueryRequest,
    emitted: BTreeSet<u64>,
    prepared: Arc<OrientPreparation>,
}

fn runtime_backend_error(error: cgrx_cli::RuntimeError) -> BackendError {
    BackendError::new(error.code(), error.to_string())
}

fn usize_argument(value: u32, name: &str) -> Result<usize, BackendError> {
    usize::try_from(value)
        .map_err(|_| BackendError::new("cgrx.invalid_arguments", format!("{name} is out of range")))
}

impl RuntimeMcpBackend {
    pub(super) fn new(runtime: Runtime, watch_root: Option<PathBuf>) -> Self {
        Self {
            quality_worker: None,
            quality_refresh_due: None,
            runtime,
            watch_root,
            managed_state: None,
            scip_index: None,
            imported_scip_hash: None,
            observed_scip: None,
            expansions: BTreeMap::new(),
            expansion_order: VecDeque::new(),
            orient_preparations: BTreeMap::new(),
            orient_preparation_order: VecDeque::new(),
            next_handle_cursor: 0,
            skip_refresh: false,
            risk_baseline: None,
            validation_cache: Default::default(),
        }
    }

    pub(super) fn managed(runtime: Runtime, root: PathBuf, state: PathBuf) -> Self {
        Self::managed_with_scip(runtime, root, state, None)
    }

    pub(super) fn managed_with_scip(
        runtime: Runtime,
        root: PathBuf,
        state: PathBuf,
        scip_index: Option<PathBuf>,
    ) -> Self {
        let imported_scip_hash = runtime.scip_input_hash();
        Self {
            quality_worker: None,
            quality_refresh_due: None,
            runtime,
            watch_root: Some(root),
            managed_state: Some(state),
            scip_index,
            imported_scip_hash,
            observed_scip: None,
            expansions: BTreeMap::new(),
            expansion_order: VecDeque::new(),
            orient_preparations: BTreeMap::new(),
            orient_preparation_order: VecDeque::new(),
            next_handle_cursor: 0,
            skip_refresh: false,
            risk_baseline: None,
            validation_cache: Default::default(),
        }
    }

    fn refresh(&mut self) -> Result<(), BackendError> {
        self.refresh_with_timing().map(|_| ())
    }

    fn refresh_with_timing(&mut self) -> Result<(u64, u64), BackendError> {
        let result = self.refresh_owned_graph();
        if let Some(worker) = &self.quality_worker {
            self.quality_refresh_due = Some(Instant::now() + worker.interval());
        }
        result
    }

    fn refresh_owned_graph(&mut self) -> Result<(u64, u64), BackendError> {
        if self.skip_refresh {
            return Ok((0, 0));
        }
        let started = Instant::now();
        let mut lock_wait_us = 0;
        let mut publication_guard = None;
        let mut lock_publication = |runtime: &Runtime| {
            let before_lock = Instant::now();
            let guard = runtime
                .quality_graph_guard()
                .map_err(runtime_backend_error)?;
            lock_wait_us += before_lock.elapsed().as_micros() as u64;
            Ok::<_, BackendError>(guard)
        };
        let current_scip_hash = self.current_scip_hash()?;
        let scip_changed =
            current_scip_hash.is_some() && current_scip_hash != self.imported_scip_hash;
        let Some(root) = &self.watch_root else {
            return Ok((0, started.elapsed().as_micros() as u64));
        };
        // The worktree overlay belongs to this runtime. Shared base publication
        // still serializes with other processes.
        let mut changed = match self.runtime.refresh(root) {
            Ok(changed) => changed,
            Err(error) if error.code() == "revision_changed" && self.managed_state.is_some() => {
                publication_guard = Some(lock_publication(&self.runtime)?);
                let state = self.managed_state.as_ref().expect("managed state exists");
                // An unchanged compiler artifact describes the old source
                // snapshot. Rebuild native evidence until new SCIP arrives.
                let mut next = Runtime::index_and_open_committed_head(root, state, None, None)
                    .map_err(runtime_backend_error)?;
                self.risk_baseline = None;
                next.refresh(root).map_err(runtime_backend_error)?;
                self.runtime.install_refreshed(next);
                true
            }
            Err(error) => return Err(BackendError::new(error.code(), error.to_string())),
        };
        // A newly generated artifact can restore semantic evidence without a
        // server restart, once the indexed working sources match committed HEAD.
        if scip_changed
            && self.runtime.changed_paths().is_empty()
            && let (Some(path), Some(state)) = (&self.scip_index, &self.managed_state)
        {
            if publication_guard.is_none() {
                publication_guard = Some(lock_publication(&self.runtime)?);
            }
            let mut next =
                Runtime::index_and_open_committed_head(root, state, Some(path), current_scip_hash)
                    .map_err(runtime_backend_error)?;
            next.refresh(root).map_err(runtime_backend_error)?;
            self.runtime.install_refreshed(next);
            self.imported_scip_hash = self.runtime.scip_input_hash();
            changed = true;
            self.risk_baseline = None;
        }
        if changed {
            self.runtime.refresh_task_vectors();
            if let Some(worker) = &self.quality_worker {
                worker.request_refresh();
            }
            self.expansions.clear();
            self.expansion_order.clear();
            self.orient_preparations.clear();
            self.orient_preparation_order.clear();
        }
        let refresh_us = (started.elapsed().as_micros() as u64).saturating_sub(lock_wait_us);
        drop(publication_guard);
        Ok((lock_wait_us, refresh_us))
    }

    fn current_scip_hash(&mut self) -> Result<Option<Hash32>, BackendError> {
        let Some(path) = &self.scip_index else {
            return Ok(None);
        };
        let stamp = ScipFileStamp::read(path)?;
        if let Some((previous, hash)) = self.observed_scip
            && stamp == previous
        {
            return Ok(Some(hash));
        }
        let hash = Runtime::scip_file_hash(path).map_err(runtime_backend_error)?;
        if ScipFileStamp::read(path)? != stamp {
            return Err(BackendError::new(
                "scip_changed_during_read",
                "compiler index changed while reading; retry after generation finishes",
            ));
        }
        self.observed_scip = Some((stamp, hash));
        Ok(Some(hash))
    }

    fn orient_preparation(
        &mut self,
        query: &QueryRequest,
    ) -> Result<(Arc<OrientPreparation>, bool), BackendError> {
        let mut cache_query = query.clone();
        cache_query.token_budget = 0;
        let cache_key = canonical_hash(&cache_query)
            .map_err(|error| BackendError::new("cgrx.orient_cache", error.to_string()))?;
        if let Some(prepared) = self.orient_preparations.get(&cache_key).cloned() {
            if let Some(index) = self
                .orient_preparation_order
                .iter()
                .position(|key| *key == cache_key)
            {
                self.orient_preparation_order.remove(index);
            }
            self.orient_preparation_order.push_back(cache_key);
            return Ok((prepared, true));
        }

        let prepared = Arc::new(
            self.runtime
                .prepare_orient(query)
                .map_err(runtime_backend_error)?,
        );
        while self.orient_preparations.len() >= ORIENT_PREPARATION_CACHE_LIMIT {
            let Some(evicted) = self.orient_preparation_order.pop_front() else {
                break;
            };
            if let Some(prepared) = self.orient_preparations.remove(&evicted) {
                // Handles pin their preparation by Arc; evicting the cache
                // entry alone would retain it indefinitely. Drop pinned
                // expansions too so the byte bound actually frees memory.
                self.expansions
                    .retain(|_, state| !Arc::ptr_eq(&state.prepared, &prepared));
                self.expansion_order
                    .retain(|handle| self.expansions.contains_key(handle));
            }
        }
        self.orient_preparations
            .insert(cache_key, Arc::clone(&prepared));
        self.orient_preparation_order.push_back(cache_key);
        Ok((prepared, false))
    }

    fn issue_handle(&mut self, request: &QueryRequest) -> Result<String, BackendError> {
        let query_hash = canonical_hash(request)
            .map_err(|error| BackendError::new("cgrx.handle", error.to_string()))?;
        let cursor = self.next_handle_cursor;
        self.next_handle_cursor = self
            .next_handle_cursor
            .checked_add(1)
            .ok_or_else(|| BackendError::new("cgrx.handle", "handle cursor exhausted"))?;
        revision_bound_handle(self.runtime.snapshot(), query_hash, cursor)
            .map_err(|error| BackendError::new("cgrx.handle", error.to_string()))
    }

    fn remember_expansion(&mut self, handle: String, state: ExpansionState) {
        // Each continuation can pin a complete source preparation. Bound the
        // number independently of the ordinary preparation LRU; old handles
        // expire with the existing typed handle_not_found behavior.
        while self.expansions.len() >= EXPANSION_CACHE_LIMIT {
            let Some(oldest) = self.expansion_order.pop_front() else {
                break;
            };
            self.expansions.remove(&oldest);
        }
        self.expansion_order.push_back(handle.clone());
        self.expansions.insert(handle, state);
    }
}

fn has_budget_exclusions(report: &cgrx_cli::OrientReport) -> bool {
    report.compiled.packed.excluded.iter().any(|record| {
        matches!(
            record.reason.as_str(),
            "budget" | "required_anchor_exceeds_budget"
        )
    })
}

impl ToolBackend for RuntimeMcpBackend {
    fn relieve_memory(&mut self) {
        self.runtime.cancel_pending_similarity();
    }

    fn maintenance_wait(&self) -> Option<Duration> {
        self.quality_refresh_due
            .map(|due| due.saturating_duration_since(Instant::now()))
    }

    fn maintain(&mut self) {
        if self.maintenance_wait().is_some_and(|wait| wait.is_zero()) {
            // The same owner refreshes on requests and on idle ticks.
            let _ = self.refresh();
        }
    }

    fn set_skip_refresh(&mut self, skip: bool) {
        self.skip_refresh = skip;
    }

    fn ingest_runtime_evidence(
        &mut self,
        input_path: &str,
        format: &str,
        revision: Option<&str>,
        environment: Option<&str>,
    ) -> Result<Value, BackendError> {
        let (Some(root), Some(state)) = (self.watch_root.clone(), self.managed_state.clone())
        else {
            return Err(BackendError::new(
                "cgrx.runtime_evidence_unavailable",
                "runtime evidence import requires serve --root or --multi-repo",
            ));
        };
        // Import against the current graph like every other tool: evidence
        // accepted under a stale snapshot would be invisible to later queries.
        self.refresh()?;
        let candidate = Path::new(input_path);
        let candidate = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            root.join(candidate)
        };
        let canonical = candidate.canonicalize().map_err(|_| {
            BackendError::new(
                "cgrx.invalid_runtime_path",
                "runtime input file does not exist",
            )
        })?;
        let import_root = state.join(".cgrx/imports").canonicalize().ok();
        let allowed_root = root.canonicalize().unwrap_or_else(|_| root.clone());
        if !canonical.is_file()
            || (!canonical.starts_with(&allowed_root)
                && !import_root
                    .as_ref()
                    .is_some_and(|allowed| canonical.starts_with(allowed)))
        {
            return Err(BackendError::new(
                "cgrx.invalid_runtime_path",
                "runtime input must be a file inside the repository or managed imports directory",
            ));
        }
        let file = fs::File::open(&canonical)
            .map_err(|error| BackendError::new("cgrx.runtime_input", error.to_string()))?;
        let metadata = file
            .metadata()
            .map_err(|error| BackendError::new("cgrx.runtime_input", error.to_string()))?;
        if metadata.len() > cgrx_core::MAX_TRACE_BYTES as u64 {
            return Err(BackendError::new(
                "cgrx.runtime_evidence_too_large",
                "runtime input exceeds the configured byte limit",
            ));
        }
        let mut input = Vec::new();
        file.take(cgrx_core::MAX_TRACE_BYTES as u64 + 1)
            .read_to_end(&mut input)
            .map_err(|error| BackendError::new("cgrx.runtime_input", error.to_string()))?;
        if input.len() > cgrx_core::MAX_TRACE_BYTES {
            return Err(BackendError::new(
                "cgrx.runtime_evidence_too_large",
                "runtime input exceeds the configured byte limit",
            ));
        }
        let format = match format {
            "auto" => RuntimeEvidenceFormat::Auto,
            "ndjson" => RuntimeEvidenceFormat::Ndjson,
            "otlp-json" => RuntimeEvidenceFormat::OtlpJson,
            _ => {
                return Err(BackendError::new(
                    "cgrx.invalid_arguments",
                    "format must be auto, ndjson, or otlp-json",
                ));
            }
        };
        let report = self
            .runtime
            .import_runtime_evidence(&root, &input, format, revision, environment)
            .map_err(runtime_backend_error)?;
        serde_json::to_value(report)
            .map_err(|error| BackendError::new("cgrx.runtime_evidence", error.to_string()))
    }

    fn validate_change(
        &mut self,
        base: Option<&str>,
        run: bool,
        incremental: bool,
    ) -> Result<Value, BackendError> {
        let impact = self.scan_risks("impact", 50, None, base)?;
        let root = self.watch_root.as_ref().expect("managed risk scan");
        let mut next = std::mem::take(&mut self.validation_cache);
        let mut report =
            validation::validate(root, &impact, run, incremental, &mut next, &self.runtime)?;
        if report["executed"] == true {
            self.refresh()?;
            if json!(self.runtime.snapshot()) != impact["snapshot"] {
                report["status"] = json!("stale");
            }
        }
        if report["status"] != "stale" {
            self.validation_cache = next;
        }
        Ok(report)
    }
    fn scan_risks(
        &mut self,
        mode: &str,
        limit: usize,
        runs: Option<Value>,
        base: Option<&str>,
    ) -> Result<Value, BackendError> {
        self.scan_risks_page(mode, limit, runs, base, None)
    }

    fn scan_risks_page(
        &mut self,
        mode: &str,
        limit: usize,
        runs: Option<Value>,
        base: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        let (Some(state), Some(root)) = (&self.managed_state, &self.watch_root) else {
            return Err(BackendError::new(
                "cgrx.risk_scan_unavailable",
                "risk scan requires serve --root or --multi-repo",
            ));
        };
        let revision = match base {
            None | Some("HEAD") => self.runtime.snapshot().repo_revision.clone(),
            Some(base) => Runtime::resolve_commit(root, base).map_err(runtime_backend_error)?,
        };
        let cache_hit = self
            .risk_baseline
            .as_ref()
            .is_some_and(|baseline| baseline.revision() == revision);
        if !cache_hit && revision == self.runtime.snapshot().repo_revision {
            // Another MCP process may have published a different extraction
            // policy to this shared HEAD cache since this backend opened it.
            let runtime = super::open_managed_runtime(root, state)
                .map_err(|detail| BackendError::new("cgrx.risk_scan_unavailable", detail))?;
            if runtime.snapshot().repo_revision != self.runtime.snapshot().repo_revision {
                return Err(BackendError::new(
                    "revision_changed",
                    "repository HEAD changed while preparing risk baseline; retry",
                ));
            }
            self.risk_baseline = Some(runtime.risk_baseline_for(&self.runtime));
        } else if !cache_hit {
            if mode == "review"
                && let Some(result) = self
                    .runtime
                    .review_historical_paths(root, &revision, limit, cursor)
                    .map_err(runtime_backend_error)?
            {
                return Ok(result);
            }
            self.risk_baseline = Some(
                Runtime::risk_baseline_at_commit_for(root, &revision, Some(&self.runtime))
                    .map_err(runtime_backend_error)?,
            );
        }
        let baseline = self.risk_baseline.as_ref().expect("baseline loaded");
        if matches!(mode, "impact" | "review" | "test_plan") {
            let mut result = self
                .runtime
                .refreshed_analysis_page(baseline, root, limit, mode != "impact", cursor)
                .map_err(runtime_backend_error)?;
            if mode == "test_plan" {
                let mut preview = validation::validate(
                    root,
                    &result,
                    false,
                    false,
                    &mut validation::Cache::new(),
                    &self.runtime,
                )?;
                self.runtime
                    .populate_test_plan(&result, &mut preview, limit);
                return Ok(preview);
            }
            result["baseline_cache_hit"] = json!(cache_hit);
            return Ok(result);
        }
        let mut result = match runs {
            Some(value) => {
                let parsed =
                    serde_json::from_value::<Vec<TestRunRecord>>(value).map_err(|error| {
                        BackendError::new("cgrx.invalid_arguments", error.to_string())
                    })?;
                self.runtime
                    .scan_risks_with_test_runs(baseline, root, limit, &parsed)
                    .map_err(|e| BackendError::new(e.code(), e.to_string()))?
            }
            None => self
                .runtime
                .scan_risks(baseline, root, limit)
                .map_err(|e| BackendError::new(e.code(), e.to_string()))?,
        };
        result["baseline_cache_hit"] = json!(cache_hit);
        Ok(result)
    }

    fn snapshot(&self) -> &RepoSnapshot {
        self.runtime.snapshot()
    }

    fn papr_search_calls(&mut self, query: &str) -> Result<Value, BackendError> {
        let local_root = env::var_os("CGRX_PAPR_ROOT").map(PathBuf::from);
        let root = self
            .watch_root
            .as_deref()
            .or(local_root.as_deref())
            .ok_or_else(|| {
                BackendError::new(
                    "cgrx.papr_unavailable",
                    "local Papr repository not configured",
                )
            })?;
        let root = root.to_path_buf();
        match self.runtime.papr_search_calls(&root, query) {
            Err(error) if error.code() == "cgrx.papr_graph_stale" && self.watch_root.is_some() => {
                self.refresh()?;
                self.runtime
                    .papr_search_calls(&root, query)
                    .map_err(runtime_backend_error)
            }
            result => result.map_err(runtime_backend_error),
        }
    }

    fn prepare_fix(&mut self, log: &str, scope: &Scope) -> Result<Value, BackendError> {
        let mut packet = self.edit_evidence(log, scope, true)?;
        let root = self.watch_root.as_deref().expect("local evidence");
        self.runtime.populate_fix(root, &mut packet);
        Ok(packet)
    }

    fn edit_evidence(
        &mut self,
        input: &str,
        scope: &Scope,
        diagnose: bool,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        let root = self.watch_root.as_deref().ok_or_else(|| {
            BackendError::new("cgrx.context_unavailable", "local repository required")
        })?;
        self.runtime
            .edit_evidence(root, input, scope, diagnose)
            .map_err(runtime_backend_error)
    }

    fn implementation_examples(
        &mut self,
        task: &str,
        scope: &Scope,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        self.runtime
            .implementation_examples(task, scope)
            .map_err(runtime_backend_error)
    }

    fn prepare_change_plan(&mut self, task: &str, scope: &Scope) -> Result<Value, BackendError> {
        self.refresh()?;
        self.runtime
            .prepare_change_plan(task, scope)
            .map_err(runtime_backend_error)
    }

    fn intelligent_context(&mut self, task: &str, scope: &Scope) -> Result<Value, BackendError> {
        self.refresh()?;
        self.runtime
            .intelligent_context(task, scope)
            .map_err(runtime_backend_error)
    }
    fn structural_preview(&mut self, ops: Value, scope: &Scope) -> Result<Value, BackendError> {
        self.refresh()?;
        let root = self.watch_root.as_deref().ok_or_else(|| {
            BackendError::new("cgrx.context_unavailable", "local repository required")
        })?;
        self.runtime
            .structural_preview(root, ops, scope)
            .map_err(runtime_backend_error)
    }
    fn prepare_task_context(&mut self, task: &str, scope: &Scope) -> Result<Value, BackendError> {
        self.refresh()?;
        self.runtime
            .prepare_mcp_task_context(task, scope)
            .map_err(runtime_backend_error)
    }

    fn orient(&mut self, query: QueryRequest) -> Result<Value, BackendError> {
        self.refresh()?;
        let budget = query.token_budget;
        let (prepared, preparation_cache_hit) = self.orient_preparation(&query)?;
        let report = self
            .runtime
            .orient_prepared(&prepared, query.token_budget)
            .map_err(runtime_backend_error)?;
        let emitted = report
            .compiled
            .packed
            .records
            .iter()
            .map(|record| record.node_id)
            .collect();
        let next_handles = if !has_budget_exclusions(&report) {
            Vec::new()
        } else {
            let handle = self.issue_handle(&query)?;
            self.remember_expansion(
                handle.clone(),
                ExpansionState {
                    request: query,
                    emitted,
                    prepared,
                },
            );
            vec![handle]
        };
        let mut value = serde_json::to_value(report)
            .map_err(|error| BackendError::new("cgrx.serialize", error.to_string()))?;
        value
            .as_object_mut()
            .expect("orient report serializes as an object")
            .insert("next_handles".to_owned(), json!(next_handles));
        value
            .as_object_mut()
            .expect("orient report serializes as an object")
            .insert(
                "preparation_cache_hit".to_owned(),
                json!(preparation_cache_hit),
            );
        value
            .as_object_mut()
            .expect("orient report serializes as an object")
            .insert("budget".to_owned(), json!(budget));
        Ok(value)
    }

    fn expand(&mut self, handle: &str, budget: u32) -> Result<Value, BackendError> {
        self.refresh()?;
        let mut state = self.expansions.get(handle).cloned().ok_or_else(|| {
            BackendError::new(
                "cgrx.handle_not_found",
                "handle is unknown, consumed, or belongs to another snapshot",
            )
        })?;
        state.request.token_budget =
            state
                .request
                .token_budget
                .checked_add(budget)
                .ok_or_else(|| {
                    BackendError::new("cgrx.budget_exhausted", "cumulative budget overflow")
                })?;
        let report = self
            .runtime
            .orient_prepared(&state.prepared, state.request.token_budget)
            .map_err(runtime_backend_error)?;
        let records: Vec<_> = report
            .compiled
            .packed
            .records
            .iter()
            .filter(|record| !state.emitted.contains(&record.node_id))
            .cloned()
            .collect();
        state
            .emitted
            .extend(records.iter().map(|record| record.node_id));
        let has_more = has_budget_exclusions(&report);
        let cumulative_budget = state.request.token_budget;
        self.expansions.remove(handle);
        self.expansion_order.retain(|key| key != handle);
        let next_handles = if has_more {
            let next_handle = self.issue_handle(&state.request)?;
            self.remember_expansion(next_handle.clone(), state);
            vec![next_handle]
        } else {
            Vec::new()
        };
        let status = if records.is_empty() && !has_more {
            CapsuleStatus::NoExtraContext
        } else {
            report.compiled.status
        };
        let result = json!({
            "handle":handle,
            "snapshot":report.snapshot,
            "status":status,
            "records":records,
            "next_handles":next_handles,
            "cumulative_budget":cumulative_budget
        });
        Ok(result)
    }

    fn search_graph(
        &mut self,
        query: &str,
        scope: Value,
        limit: u32,
        language: Option<&str>,
        include_body: bool,
    ) -> Result<Value, BackendError> {
        self.search_graph_page(query, scope, limit, 0, language, include_body)
    }

    fn search_graph_page(
        &mut self,
        query: &str,
        scope: Value,
        limit: u32,
        offset: u32,
        language: Option<&str>,
        include_body: bool,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        let scope = graph_scope(&scope)?;
        let limit = usize_argument(limit, "limit")?;
        let offset = usize_argument(offset, "offset")?;
        self.runtime
            .search_graph_page(query, &scope, limit, offset, language, include_body)
            .map_err(runtime_backend_error)
    }

    fn get_outline(&mut self, path: &str, limit: u32) -> Result<Value, BackendError> {
        self.refresh()?;
        let limit = usize_argument(limit, "limit")?;
        self.runtime
            .get_outline(path, limit)
            .map_err(runtime_backend_error)
    }

    fn search_ast_graph_page(
        &mut self,
        query: &str,
        scope: Value,
        page: (u32, u32),
        language: &str,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        let root = self.watch_root.as_deref().ok_or_else(|| {
            BackendError::new(
                "cgrx.ast_search_unavailable",
                "structural search requires a managed source repository",
            )
        })?;
        let scope = graph_scope(&scope)?;
        self.runtime
            .search_ast_graph_page(
                root,
                query,
                &scope,
                (
                    usize_argument(page.0, "limit")?,
                    usize_argument(page.1, "offset")?,
                ),
                language,
            )
            .map_err(runtime_backend_error)
    }

    fn get_architecture(
        &mut self,
        scope: Value,
        package_depth: u8,
        limit: u32,
        offset: u32,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        let scope = graph_scope(&scope)?;
        let limit = usize_argument(limit, "limit")?;
        let offset = usize_argument(offset, "offset")?;
        self.runtime
            .get_architecture_for_repo(
                &scope,
                usize::from(package_depth),
                limit,
                offset,
                self.watch_root.as_deref(),
            )
            .map_err(runtime_backend_error)
    }

    fn trace_path(
        &mut self,
        symbol: &str,
        path: Option<&str>,
        direction: &str,
        depth: u8,
        scope: Value,
        limit: u32,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        let scope = graph_scope(&scope)?;
        let limit = usize_argument(limit, "limit")?;
        self.runtime
            .trace_path(symbol, path, direction, depth, &scope, limit)
            .map_err(runtime_backend_error)
    }

    fn trace_path_with_evidence(
        &mut self,
        symbol: &str,
        path: Option<&str>,
        direction: &str,
        depth: u8,
        scope: Value,
        limit: u32,
        evidence: EvidenceSelector,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        let scope = graph_scope(&scope)?;
        let limit = usize_argument(limit, "limit")?;
        self.runtime
            .trace_path_with_evidence(symbol, path, direction, depth, &scope, limit, evidence)
            .map_err(runtime_backend_error)
    }

    fn find_usages(
        &mut self,
        symbol: &str,
        path: Option<&str>,
        scope: Value,
        depth: u8,
        limit: u32,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        let scope = graph_scope(&scope)?;
        let limit = usize_argument(limit, "limit")?;
        self.runtime
            .find_usages(symbol, path, &scope, depth, limit)
            .map_err(runtime_backend_error)
    }

    fn find_usages_with_evidence(
        &mut self,
        symbol: &str,
        path: Option<&str>,
        scope: Value,
        depth: u8,
        limit: u32,
        evidence: EvidenceSelector,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        let scope = graph_scope(&scope)?;
        let limit = usize_argument(limit, "limit")?;
        self.runtime
            .find_usages_with_evidence(symbol, path, &scope, depth, limit, evidence)
            .map_err(runtime_backend_error)
    }

    fn quality_tool(&mut self, operation: &str, arguments: Value) -> Result<Value, BackendError> {
        self.refresh()?;
        let root = self.watch_root.as_ref().ok_or_else(|| {
            BackendError::new("cgrx.quality_unavailable", "managed repository required")
        })?;
        if self.quality_worker.is_none() {
            let worker = self.runtime.start_quality_worker(root);
            self.quality_refresh_due = Some(Instant::now() + worker.interval());
            self.quality_worker = Some(worker);
        }
        self.runtime
            .quality_tool(root, operation, arguments)
            .map_err(|e| BackendError::new(e.code(), e.to_string()))
    }

    fn suggest_refactors(
        &mut self,
        scope: Value,
        language: Option<&str>,
        min_score: u16,
        limit: u32,
        max_documents: usize,
        max_pairs: usize,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        let scope = graph_scope(&scope)?;
        let limit = usize_argument(limit, "limit")?;
        self.runtime
            .suggest_refactors(&scope, language, min_score, limit, max_documents, max_pairs)
            .map_err(runtime_backend_error)
    }

    fn get_code_snippet(
        &mut self,
        symbol: &str,
        path: Option<&str>,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        self.runtime
            .get_code_snippet(symbol, path)
            .map_err(runtime_backend_error)
    }

    fn get_code_snippet_selected(
        &mut self,
        selector: SymbolSelector<'_>,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        self.runtime
            .get_code_snippet_selected(selector)
            .map_err(runtime_backend_error)
    }

    fn snippet_batch(
        &mut self,
        selectors: &[SymbolSelector<'_>],
        edits: &[(Hash32, &str)],
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        self.runtime
            .snippet_batch(self.watch_root.as_deref(), selectors, edits)
            .map_err(runtime_backend_error)
    }

    fn memory_symbol_ref(&self, path: &str, link: &cgrx_store::MemoryCodeLink) -> Option<String> {
        self.runtime.memory_symbol_ref(path, link)
    }

    fn memory_code_candidates(
        &self,
        path: &str,
        link: &cgrx_store::MemoryCodeLink,
        limit: usize,
    ) -> (Vec<cgrx_store::MemoryCodeCandidate>, bool) {
        self.runtime.memory_code_candidates(path, link, limit)
    }

    fn trace_path_selected(
        &mut self,
        selector: SymbolSelector<'_>,
        direction: &str,
        depth: u8,
        scope: Value,
        limit: u32,
        evidence: EvidenceSelector,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        let scope = graph_scope(&scope)?;
        let limit = usize_argument(limit, "limit")?;
        self.runtime
            .trace_path_selected_with_evidence(selector, direction, depth, &scope, limit, evidence)
            .map_err(runtime_backend_error)
    }

    fn find_usages_selected(
        &mut self,
        selector: SymbolSelector<'_>,
        scope: Value,
        depth: u8,
        limit: u32,
        evidence: EvidenceSelector,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        let scope = graph_scope(&scope)?;
        let limit = usize_argument(limit, "limit")?;
        self.runtime
            .find_usages_selected_with_evidence(selector, &scope, depth, limit, evidence)
            .map_err(runtime_backend_error)
    }

    fn check_index_coverage(
        &mut self,
        paths: &[String],
        scopes: &[String],
        offset: usize,
        limit: usize,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        self.runtime
            .check_index_coverage(paths, scopes, offset, limit)
            .map_err(runtime_backend_error)
    }

    fn check_framework_gates(
        &mut self,
        paths: &[String],
        scopes: &[String],
        fail_on: &str,
        max_framework_confidence: usize,
        max_false_positive_matches: usize,
    ) -> Result<Value, BackendError> {
        self.refresh()?;
        self.runtime
            .check_framework_gates(
                paths,
                scopes,
                fail_on,
                max_framework_confidence,
                max_false_positive_matches,
            )
            .map_err(runtime_backend_error)
    }

    fn check_security_gates(
        &mut self,
        fail_on: &str,
        max_secret_findings: usize,
        max_dependency_findings: usize,
        max_license_findings: usize,
        allowlist_paths: &[String],
        allowlist_licenses: &[String],
    ) -> Result<Value, BackendError> {
        let root = self.watch_root.clone().ok_or_else(|| {
            BackendError::new(
                "cgrx.no_watch_root",
                "security gates require a managed repository root",
            )
        })?;
        self.refresh()?;
        let config = cgrx_cli::SecurityAuditConfig {
            snapshot_path: root.to_string_lossy().into_owned(),
            fail_on: if fail_on.is_empty() {
                "error".to_owned()
            } else {
                fail_on.to_owned()
            },
            allowlist_paths: allowlist_paths.to_vec(),
            allowlist_licenses: allowlist_licenses.to_vec(),
            max_secret_findings,
            max_dependency_findings,
            max_license_findings,
        };
        self.runtime
            .check_security_gates(&config)
            .map_err(runtime_backend_error)
    }

    fn status(&mut self, paths_or_scope: Value) -> Result<Value, BackendError> {
        const COVERAGE_OUTPUT_LIMIT: usize = 8;
        let (lock_wait_us, refresh_us) = self.refresh_with_timing()?;
        let scope = status_scope(&paths_or_scope)?;
        let scoped;
        let all_paths = scope.include.is_empty()
            || scope
                .include
                .iter()
                .any(|p| matches!(p.as_str(), "**/*" | "**" | "."));
        let coverage = if all_paths && scope.exclude.is_empty() {
            self.runtime.coverage()
        } else {
            scoped = self.runtime.coverage_for_scope(&scope);
            &scoped
        };
        let coverage_gap_count = coverage.excluded_paths.len()
            + coverage.parser_error_ranges.len()
            + coverage.stale_paths.len()
            + usize::from(coverage.traversal_truncated)
            + coverage.dynamic_dispatch.len();
        let coverage_gaps_truncated = coverage_gap_count > COVERAGE_OUTPUT_LIMIT;
        let coverage_gaps: Vec<_> = coverage
            .excluded_paths
            .iter()
            .map(|path| json!({"code":"EXCLUDED_PATH","path":path}))
            .chain(coverage.parser_error_ranges.iter().map(|range| {
                json!({
                    "code":"PARSER_ERROR_RANGE",
                    "path":range.path,
                    "start":range.start,
                    "end":range.end
                })
            }))
            .chain(
                coverage
                    .stale_paths
                    .iter()
                    .map(|path| json!({"code":"STALE_PATH","path":path})),
            )
            .chain(coverage.traversal_truncated.then(|| {
                json!({
                    "code":"TRAVERSAL_TRUNCATED",
                    "scope":scope
                })
            }))
            .chain(
                coverage
                    .dynamic_dispatch
                    .iter()
                    .map(|location| json!({"code":"DYNAMIC_DISPATCH","location":location})),
            )
            .take(COVERAGE_OUTPUT_LIMIT)
            .collect();
        let dynamic_dispatch_paths = coverage
            .dynamic_dispatch
            .iter()
            .map(|location| {
                location
                    .rsplit_once(':')
                    .map_or(location.as_str(), |(path, _)| path)
            })
            .collect::<std::collections::HashSet<_>>()
            .len();
        let coverage_summary = json!({
            "excluded_paths": coverage.excluded_paths.len(),
            "parser_error_ranges": coverage.parser_error_ranges.len(),
            "stale_paths": coverage.stale_paths.len(),
            "dynamic_dispatch_sites": coverage.dynamic_dispatch.len(),
            "dynamic_dispatch_paths": dynamic_dispatch_paths,
            "traversal_truncated": coverage.traversal_truncated
        });
        let bounded_coverage = json!({
            "excluded_paths":coverage.excluded_paths.iter().take(COVERAGE_OUTPUT_LIMIT).collect::<Vec<_>>(),
            "parser_error_ranges":coverage.parser_error_ranges.iter().take(COVERAGE_OUTPUT_LIMIT).collect::<Vec<_>>(),
            "stale_paths":coverage.stale_paths.iter().take(COVERAGE_OUTPUT_LIMIT).collect::<Vec<_>>(),
            "traversal_truncated":coverage.traversal_truncated,
            "dynamic_dispatch":coverage.dynamic_dispatch.iter().take(COVERAGE_OUTPUT_LIMIT).collect::<Vec<_>>()
        });
        let mut result = json!({
            "snapshot":self.runtime.snapshot(),
            "graph":{
                "nodes":self.runtime.graph_node_count(),
                "edges":self.runtime.graph_edge_count()
            },
            "similarity_index":self.runtime.similarity_index_status(),
            "swift_compiler":self.runtime.swift_compiler_status(),
            "auto_compiler":self.runtime.auto_compiler_status(),
            "freshness":if self.watch_root.is_some() { "WATCHED" } else { "PINNED" },
            "changed_paths":self.runtime.git_changed_paths(),
            "coverage":bounded_coverage,
            "coverage_summary":coverage_summary,
            "coverage_gap_count":coverage_gap_count,
            "coverage_gaps":coverage_gaps,
            "coverage_gaps_truncated":coverage_gaps_truncated
        });
        let runtime_evidence = self
            .runtime
            .runtime_evidence_status()
            .map_err(runtime_backend_error)?;
        if runtime_evidence.edges > 0
            || runtime_evidence.unresolved > 0
            || runtime_evidence.ambiguous > 0
        {
            result["runtime_evidence"] = serde_json::to_value(runtime_evidence)
                .map_err(|error| BackendError::new("cgrx.runtime_evidence", error.to_string()))?;
        }
        if env::var_os("CGRX_STATUS_TIMINGS").is_some() {
            result["refresh_timing"] = json!({"lock_wait_us":lock_wait_us,"refresh_us":refresh_us});
        }
        Ok(result)
    }
}

fn graph_scope(value: &Value) -> Result<Scope, BackendError> {
    if value.is_null() {
        return Ok(Scope {
            include: Vec::new(),
            exclude: Vec::new(),
            relation_kinds: vec![RelationKind::Calls],
            max_depth: 4,
        });
    }
    status_scope(value)
}

fn status_scope(paths_or_scope: &Value) -> Result<Scope, BackendError> {
    if paths_or_scope.is_object() {
        let partial: PartialScope =
            serde_json::from_value(paths_or_scope.clone()).map_err(|error| {
                BackendError::new(
                    "cgrx.invalid_arguments",
                    format!("invalid status scope: {error}"),
                )
            })?;
        let scope = Scope {
            include: partial.include.unwrap_or_default(),
            exclude: partial.exclude.unwrap_or_default(),
            relation_kinds: partial
                .relation_kinds
                .unwrap_or_else(|| vec![RelationKind::Calls]),
            max_depth: partial.max_depth.unwrap_or(4),
        };
        scope
            .validate_patterns()
            .map_err(|error| BackendError::new("cgrx.invalid_arguments", error))?;
        return Ok(scope);
    }
    let include = if let Some(path) = paths_or_scope.as_str() {
        vec![path.to_owned()]
    } else if let Some(paths) = paths_or_scope.as_array() {
        paths
            .iter()
            .map(|path| {
                path.as_str().map(str::to_owned).ok_or_else(|| {
                    BackendError::new(
                        "cgrx.invalid_arguments",
                        "status paths_or_scope array must contain only strings",
                    )
                })
            })
            .collect::<Result<Vec<_>, _>>()?
    } else {
        return Err(BackendError::new(
            "cgrx.invalid_arguments",
            "status paths_or_scope must be a path, path array, or scope object",
        ));
    };
    let scope = Scope {
        include,
        exclude: Vec::new(),
        relation_kinds: vec![RelationKind::Calls],
        max_depth: 4,
    };
    scope
        .validate_patterns()
        .map_err(|error| BackendError::new("cgrx.invalid_arguments", error))?;
    Ok(scope)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PartialScope {
    include: Option<Vec<String>>,
    exclude: Option<Vec<String>>,
    relation_kinds: Option<Vec<RelationKind>>,
    max_depth: Option<u8>,
}
