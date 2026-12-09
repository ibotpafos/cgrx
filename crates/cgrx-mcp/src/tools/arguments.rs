use cgrx_core::{EvidenceSelector, Hash32, Mode, RelationKind, Scope};
use cgrx_store::{MemoryKind, MemorySourceKind};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::JsonRpcError;

#[derive(Deserialize)]
pub(super) struct ToolCall {
    pub(super) name: String,
    #[serde(default)]
    pub(super) arguments: Value,
}

#[derive(Deserialize)]
pub(super) struct OrientArguments {
    pub(super) task: String,
    #[serde(default)]
    pub(super) budget: Option<u32>,
    #[serde(default)]
    pub(super) budget_preset: Option<BudgetPreset>,
    #[serde(default = "default_orient_mode")]
    pub(super) mode: Mode,
    #[serde(
        default = "default_orient_scope",
        deserialize_with = "deserialize_orient_scope"
    )]
    pub(super) scope: Scope,
}

const fn default_orient_mode() -> Mode {
    Mode::Bounded
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct OrientScopeFields {
    include: Vec<String>,
    exclude: Vec<String>,
    relation_kinds: Vec<RelationKind>,
    max_depth: u8,
}

impl Default for OrientScopeFields {
    fn default() -> Self {
        Self {
            include: vec!["**".to_owned()],
            exclude: Vec::new(),
            relation_kinds: vec![RelationKind::Calls],
            max_depth: 1,
        }
    }
}

impl From<OrientScopeFields> for Scope {
    fn from(value: OrientScopeFields) -> Self {
        Self {
            include: value.include,
            exclude: value.exclude,
            relation_kinds: value.relation_kinds,
            max_depth: value.max_depth,
        }
    }
}

fn default_orient_scope() -> Scope {
    OrientScopeFields::default().into()
}

fn deserialize_orient_scope<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Scope, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Input {
        Path(String),
        Paths(Vec<String>),
        Fields(OrientScopeFields),
    }
    Ok(match Input::deserialize(deserializer)? {
        Input::Fields(fields) => fields.into(),
        Input::Path(path) => Scope {
            include: vec![path],
            ..default_orient_scope()
        },
        Input::Paths(paths) => Scope {
            include: paths,
            ..default_orient_scope()
        },
    })
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum BudgetPreset {
    Quick,
    Standard,
    Deep,
}

impl BudgetPreset {
    const fn tokens(self) -> u32 {
        match self {
            Self::Quick => 400,
            Self::Standard => 800,
            Self::Deep => 1_600,
        }
    }
}

impl OrientArguments {
    pub(super) fn resolved_budget(&self) -> Result<u32, JsonRpcError> {
        let budget = self
            .budget
            .or_else(|| self.budget_preset.map(BudgetPreset::tokens))
            .unwrap_or_else(|| adaptive_orient_budget(&self.task, self.mode, &self.scope));
        if budget == 0 {
            return Err(JsonRpcError::typed(
                -32602,
                "cgrx.invalid_arguments",
                "budget must be greater than zero",
            ));
        }
        Ok(budget)
    }
}

fn adaptive_orient_budget(task: &str, mode: Mode, scope: &Scope) -> u32 {
    let mut budget = match mode {
        Mode::Fast => 400,
        Mode::Bounded => 600,
        Mode::Precise => 1_000,
    };
    let normalized = task.to_ascii_lowercase();
    let complex = [
        "architecture",
        "refactor",
        "migration",
        "impact",
        "архитект",
        "рефактор",
        "миграц",
        "влияни",
    ]
    .iter()
    .any(|marker| normalized.contains(marker));
    if complex {
        budget = budget.max(1_000);
    } else if task.len() > 120
        || scope.include.len() > 2
        || (scope.max_depth > 2
            && scope
                .include
                .iter()
                .any(|path| matches!(path.as_str(), "**" | "**/*")))
    {
        budget = budget.max(800);
    }
    budget
}

#[derive(Deserialize)]
pub(super) struct ExpandArguments {
    pub(super) handle: String,
    pub(super) budget: u32,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SearchMatchMode {
    #[default]
    Lexical,
    Ast,
}

#[derive(Deserialize)]
pub(super) struct SearchGraphArguments {
    pub(super) query: String,
    #[serde(default)]
    pub(super) scope: Value,
    #[serde(default = "default_graph_limit")]
    pub(super) limit: u32,
    #[serde(default)]
    pub(super) offset: u32,
    #[serde(default)]
    pub(super) expected_snapshot: Option<Hash32>,
    #[serde(default)]
    pub(super) language: Option<String>,
    #[serde(default)]
    pub(super) include_body: bool,
    #[serde(default)]
    pub(super) include_signature: bool,
    #[serde(default)]
    pub(super) match_mode: SearchMatchMode,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IngestRuntimeEvidenceArguments {
    pub(super) input_path: String,
    #[serde(default = "default_runtime_format")]
    pub(super) format: String,
    #[serde(default)]
    pub(super) revision: Option<String>,
    #[serde(default)]
    pub(super) environment: Option<String>,
}

fn default_runtime_format() -> String {
    "auto".to_owned()
}

#[derive(Deserialize)]
pub(super) struct GetOutlineArguments {
    #[serde(default)]
    pub(super) path: Option<String>,
    #[serde(default)]
    pub(super) paths: Option<Vec<String>>,
    #[serde(default = "default_outline_limit")]
    pub(super) limit: u32,
}

#[derive(Deserialize)]
pub(super) struct GetArchitectureArguments {
    #[serde(default)]
    pub(super) scope: Value,
    #[serde(default = "default_package_depth")]
    pub(super) package_depth: u8,
    #[serde(default = "default_architecture_limit")]
    pub(super) limit: u32,
    #[serde(default)]
    pub(super) offset: u32,
}

pub(super) const fn default_package_depth() -> u8 {
    2
}

const fn default_architecture_limit() -> u32 {
    50
}

#[derive(Deserialize)]
pub(super) struct TracePathArguments {
    pub(super) symbol: String,
    #[serde(default)]
    pub(super) symbol_ref: Option<String>,
    #[serde(default)]
    pub(super) path: Option<String>,
    #[serde(default = "default_trace_direction")]
    pub(super) direction: String,
    #[serde(default = "default_trace_depth")]
    pub(super) depth: u8,
    #[serde(default)]
    pub(super) scope: Value,
    #[serde(default = "default_graph_limit")]
    pub(super) limit: u32,
    #[serde(default)]
    pub(super) evidence: EvidenceSelector,
}

#[derive(Deserialize)]
pub(super) struct FindUsagesArguments {
    pub(super) symbol: String,
    #[serde(default)]
    pub(super) symbol_ref: Option<String>,
    #[serde(default)]
    pub(super) path: Option<String>,
    #[serde(default)]
    pub(super) scope: Value,
    #[serde(default = "default_usage_depth")]
    pub(super) depth: u8,
    #[serde(default = "default_outline_limit")]
    pub(super) limit: u32,
    #[serde(default)]
    pub(super) evidence: EvidenceSelector,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SuggestRefactorsArguments {
    #[serde(default)]
    pub(super) scope: Value,
    #[serde(default)]
    pub(super) language: Option<String>,
    #[serde(default = "default_refactor_score")]
    pub(super) min_score: u16,
    #[serde(default = "default_graph_limit")]
    pub(super) limit: u32,
    #[serde(default)]
    pub(super) max_documents: usize,
    #[serde(default)]
    pub(super) max_pairs: usize,
}

const fn default_refactor_score() -> u16 {
    760
}

#[derive(Deserialize)]
pub(super) struct SnippetSelectorArgument {
    pub(super) symbol: String,
    #[serde(default)]
    pub(super) symbol_ref: Option<String>,
    #[serde(default)]
    pub(super) path: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct GetCodeSnippetArguments {
    #[serde(default)]
    pub(super) symbol: Option<String>,
    #[serde(default)]
    pub(super) symbol_ref: Option<String>,
    #[serde(default)]
    pub(super) path: Option<String>,
    #[serde(default)]
    pub(super) symbols: Option<Vec<SnippetSelectorArgument>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CheckIndexCoverageArguments {
    #[serde(default, rename = "repo")]
    pub(super) _repo: Option<String>,
    #[serde(default)]
    pub(super) paths: Vec<String>,
    #[serde(default)]
    pub(super) scopes: Vec<String>,
    #[serde(default)]
    pub(super) offset: usize,
    #[serde(default = "default_coverage_limit")]
    pub(super) limit: usize,
}

#[derive(Deserialize)]
pub(super) struct CheckFrameworkGatesArguments {
    #[serde(default)]
    pub(super) paths: Vec<String>,
    #[serde(default)]
    pub(super) scopes: Vec<String>,
    #[serde(default)]
    pub(super) fail_on: String,
    #[serde(default)]
    pub(super) max_framework_confidence: usize,
    #[serde(default)]
    pub(super) max_false_positive_matches: usize,
}

#[derive(Deserialize)]
pub(super) struct CheckSecurityGatesArguments {
    #[serde(default)]
    pub(super) fail_on: String,
    #[serde(default)]
    pub(super) max_secret_findings: usize,
    #[serde(default)]
    pub(super) max_dependency_findings: usize,
    #[serde(default)]
    pub(super) max_license_findings: usize,
    #[serde(default)]
    pub(super) allowlist_paths: Vec<String>,
    #[serde(default)]
    pub(super) allowlist_licenses: Vec<String>,
}

const fn default_coverage_limit() -> usize {
    100
}

const fn default_graph_limit() -> u32 {
    20
}

const fn default_outline_limit() -> u32 {
    200
}

const fn default_usage_depth() -> u8 {
    1
}

fn default_trace_direction() -> String {
    "both".to_owned()
}

const fn default_trace_depth() -> u8 {
    2
}

#[derive(Deserialize)]
pub(super) struct StatusArguments {
    #[serde(default = "default_status_paths_or_scope")]
    pub(super) paths_or_scope: Value,
}

fn default_status_paths_or_scope() -> Value {
    json!(["**/*"])
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MemorySpanArguments {
    pub(super) start_line: u32,
    pub(super) end_line: u32,
}

fn default_memory_confidence() -> u16 {
    800
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MemoryRecordArguments {
    pub(super) fact: String,
    #[serde(default = "default_memory_confidence")]
    pub(super) confidence: u16,
    #[serde(default)]
    pub(super) repo: Option<String>,
    #[serde(default)]
    pub(super) rev: Option<String>,
    #[serde(default)]
    pub(super) path: Option<String>,
    #[serde(default)]
    pub(super) span: Option<MemorySpanArguments>,
    #[serde(default)]
    pub(super) symbol: Option<String>,
    #[serde(default)]
    pub(super) symbol_ref: Option<String>,
    #[serde(default)]
    pub(super) valid_until_unix_nanos: Option<u64>,
    #[serde(default)]
    pub(super) ttl_seconds: Option<u64>,
    #[serde(default)]
    pub(super) privacy_tag: Option<String>,
    #[serde(default)]
    pub(super) memory_kind: MemoryKind,
    #[serde(default)]
    pub(super) source_kind: MemorySourceKind,
    #[serde(default)]
    pub(super) source_ref: Option<String>,
    #[serde(default)]
    pub(super) task_id: Option<String>,
    #[serde(default)]
    pub(super) event_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MemoryRecallArguments {
    #[serde(default)]
    pub(super) updated_since_unix_nanos: Option<u64>,
    #[serde(default)]
    pub(super) updated_before_unix_nanos: Option<u64>,
    #[serde(default)]
    pub(super) updated_within_seconds: Option<u64>,
    #[serde(default)]
    pub(super) include_code: bool,
    #[serde(default)]
    pub(super) include_shared: bool,
    #[serde(default)]
    pub(super) query: Option<String>,
    #[serde(default)]
    pub(super) path: Option<String>,
    #[serde(default)]
    pub(super) symbol: Option<String>,
    #[serde(default)]
    pub(super) min_confidence: Option<u16>,
    #[serde(default)]
    pub(super) privacy_tag: Option<String>,
    #[serde(default)]
    pub(super) revision: Option<String>,
    #[serde(default)]
    pub(super) limit: Option<usize>,
    #[serde(default)]
    pub(super) repo: Option<String>,
    #[serde(default)]
    pub(super) memory_kind: Option<MemoryKind>,
    #[serde(default)]
    pub(super) task_id: Option<String>,
    #[serde(default)]
    pub(super) include_stale: bool,
    #[serde(default)]
    pub(super) id: Option<String>,
    #[serde(default)]
    pub(super) include_history: bool,
    #[serde(default, alias = "token_budget")]
    pub(super) budget: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MemoryPatchArguments {
    #[serde(default)]
    pub(super) fact: Option<String>,
    #[serde(default)]
    pub(super) confidence: Option<u16>,
    #[serde(default)]
    pub(super) repo: Option<String>,
    #[serde(default)]
    pub(super) rev: Option<String>,
    #[serde(default)]
    pub(super) path: Option<String>,
    #[serde(default)]
    pub(super) span: Option<MemorySpanArguments>,
    #[serde(default)]
    pub(super) symbol: Option<String>,
    #[serde(default)]
    pub(super) symbol_ref: Option<String>,
    #[serde(default)]
    pub(super) valid_until_unix_nanos: Option<u64>,
    #[serde(default)]
    pub(super) ttl_seconds: Option<u64>,
    #[serde(default)]
    pub(super) privacy_tag: Option<String>,
    #[serde(default)]
    pub(super) memory_kind: Option<MemoryKind>,
    #[serde(default)]
    pub(super) source_kind: Option<MemorySourceKind>,
    #[serde(default)]
    pub(super) source_ref: Option<String>,
    #[serde(default)]
    pub(super) task_id: Option<String>,
    #[serde(default)]
    pub(super) event_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MemoryUpdateArguments {
    pub(super) id: String,
    pub(super) expected_version: u32,
    pub(super) reason: String,
    pub(super) record: MemoryPatchArguments,
    #[serde(default)]
    pub(super) repo: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MemoryForgetArguments {
    pub(super) id: String,
    pub(super) expected_version: u32,
    #[serde(default)]
    pub(super) repo: Option<String>,
}
