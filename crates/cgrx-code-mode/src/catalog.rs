//! Method catalog, TypeScript projection, and read-only policy enforcement.

use serde_json::{Map, Value, json};

const SOLVE_SIGNATURE: &str =
    "solve(options: { task: string; budget?: number }): Promise<CgrxSolveContext>";
const SOLVE_DESCRIPTION: &str =
    "Gather compact task context with graph evidence, memory, tests, and implementation examples.";
use std::collections::{BTreeMap, BTreeSet};

const WRITE_TOOLS: &[&str] = &[
    "edit_apply",
    "edit_rollback",
    "computer",
    "browser",
    "memory_record",
    "memory_record_batch",
    "memory_update",
    "memory_forget",
    "update_quality_candidate_status",
    "ingest_runtime_evidence",
];

const CONDITIONAL_EFFECT_TOOLS: &[&str] = &[
    "validate_change",
    "run_task",
    "verify_change",
    "predict_breakage",
    "self_healing",
    "mutation_check",
    "verify_patch_independently",
];

/// Ergonomic short aliases exposed on `cgrx.*` inside the REPL.
pub const SHORT_ALIASES: &[(&str, &str)] = &[
    ("search", "search_graph"),
    ("outline", "get_outline"),
    ("snippet", "get_code_snippet"),
    ("usages", "find_usages"),
    ("trace", "trace_path"),
    ("context", "prepare_task_context"),
    ("impact", "analyze_change_impact"),
    ("architecture", "get_architecture"),
    ("coverage", "check_index_coverage"),
];

/// Memory namespace helpers exposed as `cgrx.memory.*` and `cgrx.sharedMemory.*`.
pub const MEMORY_ALIASES: &[(&str, &str)] = &[
    ("recall", "memory_recall"),
    ("record", "memory_record"),
    ("recordBatch", "memory_record_batch"),
    ("update", "memory_update"),
    ("forget", "memory_forget"),
];

#[derive(Clone, Debug)]
pub struct MethodSpec {
    pub name: String,
    pub alias: Option<&'static str>,
    pub category: &'static str,
    pub description: String,
    pub effect: bool,
    pub conditional_effect: bool,
    pub typescript: String,
}

#[derive(Clone, Debug)]
pub struct Catalog {
    methods: BTreeMap<String, MethodSpec>,
    read_only: bool,
}

impl Catalog {
    #[must_use]
    pub fn from_tools(tools: &[Value], read_only: bool) -> Self {
        let mut methods = BTreeMap::new();
        let edit_tools = if cfg!(any(target_os = "linux", target_os = "macos"))
            && tools.iter().any(|tool| tool["name"] == "status")
        {
            native_edit_tools()
        } else {
            Vec::new()
        };
        for tool in tools.iter().chain(&edit_tools) {
            let Some(name) = tool.get("name").and_then(Value::as_str) else {
                continue;
            };
            if !is_safe_identifier(name) {
                continue;
            }
            let is_write = WRITE_TOOLS.contains(&name);
            if read_only && is_write {
                continue;
            }
            let conditional = CONDITIONAL_EFFECT_TOOLS.contains(&name);
            let description = tool
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let input_schema = sanitize_schema_for_code_mode(
                tool.get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object"})),
                read_only && conditional,
            );
            let output_schema = tool.get("outputSchema");
            let required = input_schema
                .get("required")
                .and_then(Value::as_array)
                .is_some_and(|arr| !arr.is_empty());
            let typescript = format!(
                "{name}(args{}: {}): Promise<{}>",
                if required { "" } else { "?" },
                ts_type(&input_schema, 0),
                output_schema.map_or_else(|| "unknown".to_owned(), |s| ts_type(s, 0)),
            );
            let alias = SHORT_ALIASES
                .iter()
                .find_map(|(short, target)| (*target == name).then_some(*short));
            methods.insert(
                name.to_owned(),
                MethodSpec {
                    name: name.to_owned(),
                    alias,
                    category: categorize(name),
                    description,
                    effect: is_write || (conditional && !read_only),
                    conditional_effect: conditional,
                    typescript,
                },
            );
        }
        Self { methods, read_only }
    }

    #[must_use]
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    #[must_use]
    pub fn method_names(&self) -> Vec<String> {
        self.methods.keys().cloned().collect()
    }

    #[must_use]
    pub fn contains(&self, canonical: &str) -> bool {
        self.methods.contains_key(canonical)
    }

    /// Resolve a canonical tool name, `cgrx.<name>`, `cgrx.memory.<op>`, or short alias.
    #[must_use]
    pub fn resolve(&self, raw: &str) -> Option<&MethodSpec> {
        let trimmed = raw.trim();
        let stripped = trimmed
            .strip_prefix("api.cgrx.")
            .or_else(|| trimmed.strip_prefix("cgrx."))
            .unwrap_or(trimmed);
        if let Some(spec) = self.methods.get(stripped) {
            return Some(spec);
        }
        if let Some((_, target)) = SHORT_ALIASES.iter().find(|(short, _)| *short == stripped) {
            return self.methods.get(*target);
        }
        if let Some(mem_op) = stripped
            .strip_prefix("memory.")
            .or_else(|| stripped.strip_prefix("sharedMemory."))
            && let Some((_, target)) = MEMORY_ALIASES.iter().find(|(op, _)| *op == mem_op)
        {
            return self.methods.get(*target);
        }
        None
    }

    /// Validate a method invocation against the active catalog and read-only policy.
    pub fn validate_call(
        &self,
        raw_name: &str,
        args: &Map<String, Value>,
    ) -> Result<&MethodSpec, String> {
        let spec = self
            .resolve(raw_name)
            .ok_or_else(|| format!("unknown or disabled method: {raw_name}"))?;
        if self.read_only {
            if WRITE_TOOLS.contains(&spec.name.as_str()) {
                return Err(format!(
                    "method '{}' is blocked in --read-only mode",
                    spec.name
                ));
            }
            if spec.conditional_effect {
                if args.get("run").and_then(Value::as_bool) == Some(true) {
                    return Err(format!(
                        "'run: true' on '{}' is blocked in --read-only mode",
                        spec.name
                    ));
                }
                if args.get("remember").and_then(Value::as_bool) == Some(true) {
                    return Err(format!(
                        "'remember: true' on '{}' is blocked in --read-only mode",
                        spec.name
                    ));
                }
            }
        }
        Ok(spec)
    }

    /// Search available methods by keyword. Empty query returns all methods grouped by priority.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<Value> {
        let terms: Vec<String> = query
            .to_ascii_lowercase()
            .split(|c: char| c.is_whitespace() || matches!(c, '.' | '_' | '-'))
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();

        let mut scored: Vec<(usize, &MethodSpec)> = self
            .methods
            .values()
            .filter_map(|spec| {
                if terms.is_empty() {
                    return Some((1, spec));
                }
                let name_lc = spec.name.to_ascii_lowercase();
                let alias_lc = spec.alias.unwrap_or("").to_ascii_lowercase();
                let cat_lc = spec.category.to_ascii_lowercase();
                let desc_lc = spec.description.to_ascii_lowercase();
                let mut score = 0usize;
                for term in &terms {
                    if name_lc == *term || (!alias_lc.is_empty() && alias_lc == *term) {
                        score += 6;
                    } else if name_lc.contains(term)
                        || (!alias_lc.is_empty() && alias_lc.contains(term))
                    {
                        score += 3;
                    } else if cat_lc.contains(term) {
                        score += 2;
                    } else if desc_lc.contains(term) {
                        score += 1;
                    }
                }
                (score > 0).then_some((score, spec))
            })
            .collect();

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        let mut results: Vec<_> = scored
            .into_iter()
            .map(|(_, spec)| {
                let mut row = json!({
                    "method": format!("cgrx.{}", spec.name),
                    "category": spec.category,
                    "effect": spec.effect,
                });
                if let Some(alias) = spec.alias {
                    row["alias"] = json!(format!("cgrx.{alias}"));
                }
                if !spec.description.is_empty() {
                    let summary = first_sentence(&spec.description);
                    row["summary"] = json!(summary);
                }
                row
            })
            .collect();
        let solve_keywords = format!(
            "cgrx.solve context {}",
            SOLVE_DESCRIPTION.to_ascii_lowercase()
        );
        if self.contains("prepare_task_context")
            && terms.iter().all(|term| solve_keywords.contains(term))
        {
            results.insert(
                0,
                json!({
                    "method": "cgrx.solve", "category": "context", "effect": false,
                    "summary": SOLVE_DESCRIPTION,
                }),
            );
        }
        results
    }

    #[must_use]
    pub fn describe(&self, raw: &str) -> Option<Value> {
        if self.contains("prepare_task_context")
            && matches!(raw.trim(), "solve" | "cgrx.solve" | "api.cgrx.solve")
        {
            return Some(json!({
                "method": "cgrx.solve", "category": "context", "effect": false,
                "typescript": SOLVE_SIGNATURE, "description": SOLVE_DESCRIPTION,
            }));
        }
        let spec = self.resolve(raw)?;
        let mut out = json!({
            "method": format!("cgrx.{}", spec.name),
            "category": spec.category,
            "effect": spec.effect,
            "typescript": spec.typescript,
            "description": spec.description,
        });
        if let Some(alias) = spec.alias {
            out["alias"] = json!(format!("cgrx.{alias}"));
        }
        Some(out)
    }

    /// Generate TypeScript declarations for all enabled methods, aliases, and helpers.
    #[must_use]
    pub fn declarations(&self) -> String {
        let mut out = String::from(
            "// Generated TypeScript declarations for CGRX Native Code Mode\n\
             interface CgrxResult<T> {\n\
               ok: true;\n\
               value: T;\n\
             }\n\
             interface CgrxErrorResult {\n\
               ok: false;\n\
               error: { code: string; message: string; data?: unknown };\n\
             }\n\
             interface CgrxPromise<T> extends Promise<T> {\n\
               nothrow(): Promise<CgrxResult<T> | CgrxErrorResult>;\n\
             }\n\n\
             interface CgrxMemoryAPI {\n",
        );
        for (op, target) in MEMORY_ALIASES {
            if let Some(spec) = self.methods.get(*target) {
                let sig = spec
                    .typescript
                    .replacen(target, op, 1)
                    .replace("): Promise<", "): CgrxPromise<");
                out.push_str("  ");
                out.push_str(&sig);
                out.push_str(";\n");
            }
        }
        out.push_str("}\n\ninterface CgrxAPI {\n");
        let mut emitted = BTreeSet::new();
        for spec in self.methods.values() {
            let sig = spec.typescript.replace("): Promise<", "): CgrxPromise<");
            out.push_str("  ");
            out.push_str(&sig);
            out.push_str(";\n");
            emitted.insert(spec.name.as_str());
        }
        for (short, target) in SHORT_ALIASES {
            if emitted.contains(*target)
                && let Some(spec) = self.methods.get(*target)
            {
                let sig = spec
                    .typescript
                    .replacen(target, short, 1)
                    .replace("): Promise<", "): CgrxPromise<");
                out.push_str("  /** Alias for `cgrx.");
                out.push_str(target);
                out.push_str("`. */\n  ");
                out.push_str(&sig);
                out.push_str(";\n");
            }
        }
        if self.contains("prepare_task_context") {
            out.push_str("  ");
            out.push_str(SOLVE_SIGNATURE);
            out.push_str(";\n");
        }
        out.push_str(
            "  memory: CgrxMemoryAPI;\n\
               sharedMemory: CgrxMemoryAPI;\n\
               at(repo: string): CgrxAPI;\n\
               task: { prepare(options: { intent: string; paths?: string[]; base?: string; budget?: number; sourceBudget?: number; includeMemory?: boolean; maxTokens?: number; optimize?: boolean; known?: { repo: string; hashes: string[] } }): CgrxTask };\n\
               help(query?: string): { methods: Array<{ method: string; alias?: string; category: string; effect: boolean; summary?: string }> };\n\
               describe(method: string): { method: string; alias?: string; category: string; effect: boolean; typescript: string; description: string } | null;\n\
             }\n\n\
             declare const cgrx: CgrxAPI;\n\
             declare const api: { cgrx: CgrxAPI };\n\
             declare const input: unknown;\n",
        );
        if self.contains("prepare_task_context") {
            out.push_str(
                "interface CgrxSolveContext {
  snapshot?: unknown; semantic?: string; partial: boolean; constraints: string[];
  entry_points: Record<string, unknown>[]; dependencies: Record<string, unknown>[];
  consumers: Record<string, unknown>[]; memory: Record<string, unknown>[];
  similar_implementations: Record<string, unknown>[]; tests: Record<string, unknown>[];
  test_hints: Record<string, unknown>[]; reference_hints: Record<string, unknown>[];
}\n\n",
            );
        }
        out.push_str(
            "interface CgrxTask {
  call(method: string, args?: object, options?: { fresh?: boolean }): Promise<unknown>;
  emit(value: unknown, label?: string): unknown;
  read(key: number | string): unknown;
  resolve(link: string): Record<string, unknown>;
  feedback(path: string, helpful: boolean): void;
  known(): { repo: string; hashes: string[] };
  pack(value: unknown, options?: { reset?: boolean }): unknown;
  usage(report: CgrxUsage): void;
  importUsage(reports: CgrxUsage[]): void;
  analyze(): Promise<unknown>; plan(): Promise<unknown>; edit(edits: unknown[]): Promise<unknown>;
  test(): Promise<unknown>; review(): Promise<unknown>;
  run(options?: { stages?: (\"analyze\"|\"plan\"|\"test\"|\"review\"|\"verify\")[]; run?: boolean; confirm?: boolean; editId?: string }): Promise<unknown>;
  save(options: { key: string; confirm: true }): Promise<unknown>;
  restore(options: { key: string }): Promise<unknown>;
  learn(options: { path: string; fact: string; helpful: boolean; confirm: true }): Promise<unknown>;
  verify(options?: { run?: boolean; confirm?: boolean; remember?: boolean }): Promise<unknown>;
  pause(): void; resume(): void; summary(): Record<string, unknown>;
}
interface CgrxUsage {
  model: string; provider?: string; input: number; output: number; cached?: number;
  usd?: number; usdPerMillion?: [number, number, number?]; eventId?: string;
}\n",
        );
        out
    }
}

fn sanitize_schema_for_code_mode(mut schema: Value, strip_effects: bool) -> Value {
    if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        props.remove("repo");
        if strip_effects {
            props.remove("run");
            props.remove("remember");
        }
    }
    if let Some(req) = schema.get_mut("required").and_then(Value::as_array_mut) {
        req.retain(|v| v.as_str() != Some("repo"));
    }
    schema
}

fn native_edit_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "edit_preview",
            "description": "Preview a bounded syntax-node replacement or extraction in the bound worktree.",
            "inputSchema": {
                "type": "object",
                "required": ["path", "operation", "node_kind", "start_byte", "end_byte"],
                "properties": {
                    "path": {"type": "string"},
                    "operation": {"enum": ["replace_node", "extract"]},
                    "node_kind": {"type": "string"},
                    "start_byte": {"type": "integer"},
                    "end_byte": {"type": "integer"},
                    "replacement": {"type": "string"},
                    "name": {"type": "string"},
                    "return_type": {"type": "string"}
                }
            }
        }),
        json!({
            "name": "edit_apply",
            "description": "Apply a native edit preview with confirm:true and matching execute.input.edit_authorization.",
            "inputSchema": {
                "type": "object",
                "required": ["id", "confirm"],
                "properties": {"id": {"type": "string"}, "confirm": {"enum": [true]}, "require_rollback": {"type": "boolean"}}
            }
        }),
        json!({
            "name": "edit_rollback",
            "description": "Restore an applied native edit with confirm:true and matching execute.input.edit_authorization.",
            "inputSchema": {
                "type": "object",
                "required": ["id", "confirm"],
                "properties": {"id": {"type": "string"}, "confirm": {"enum": [true]}}
            }
        }),
    ]
}

fn categorize(name: &str) -> &'static str {
    if matches!(name, "edit_preview" | "edit_apply" | "edit_rollback") {
        return "edit";
    }
    if name.starts_with("memory_") {
        "memory"
    } else if matches!(
        name,
        "status" | "search_graph" | "get_outline" | "get_code_snippet" | "search_bundle"
    ) {
        "discovery"
    } else if matches!(
        name,
        "find_usages"
            | "trace_path"
            | "get_architecture"
            | "orient"
            | "expand"
            | "papr_search_calls"
    ) {
        "graph"
    } else if matches!(
        name,
        "prepare_task_context"
            | "prepare_change_plan"
            | "prepare_edit_bundle"
            | "diagnose_failure"
            | "prepare_fix"
            | "find_implementation_examples"
            | "context_delta"
            | "workspace_delta"
    ) {
        "context"
    } else if matches!(
        name,
        "analyze_change_impact"
            | "review_change"
            | "generate_test_plan"
            | "validate_change"
            | "batch"
            | "test_summary"
            | "ci_summary"
            | "job_summary"
    ) {
        "change"
    } else if matches!(
        name,
        "check_index_coverage"
            | "check_framework_gates"
            | "check_security_gates"
            | "check_change_gates"
            | "check_repository_gates"
            | "scan_risks"
            | "suggest_refactors"
            | "list_quality_candidates"
            | "get_candidate_details"
            | "get_quality_index_status"
            | "update_quality_candidate_status"
            | "ingest_runtime_evidence"
    ) {
        "quality"
    } else {
        "assurance"
    }
}

fn first_sentence(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.len() <= 120 {
        return trimmed.to_owned();
    }
    if let Some(idx) = trimmed.find(". ")
        && idx < 120
    {
        return trimmed[..=idx].to_owned();
    }
    let mut end = 117;
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &trimmed[..end])
}

fn is_safe_identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 79
        && !matches!(name, "__proto__" | "constructor" | "prototype")
        && name.bytes().enumerate().all(|(i, b)| {
            if i == 0 {
                b.is_ascii_alphabetic() || b == b'_'
            } else {
                b.is_ascii_alphanumeric() || b == b'_'
            }
        })
}

fn ts_type(schema: &Value, depth: usize) -> String {
    if depth > 6 {
        return "unknown".to_owned();
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        if values.is_empty() {
            return "never".to_owned();
        }
        return values
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join(" | ");
    }
    if schema.get("properties").is_none()
        && let Some(members) = schema
            .get("oneOf")
            .or_else(|| schema.get("anyOf"))
            .and_then(Value::as_array)
    {
        return members
            .iter()
            .map(|m| ts_type(m, depth + 1))
            .collect::<Vec<_>>()
            .join(" | ");
    }
    if let Some(types) = schema.get("type").and_then(Value::as_array) {
        return types
            .iter()
            .map(|t| ts_type(&json!({ "type": t }), depth + 1))
            .collect::<Vec<_>>()
            .join(" | ");
    }
    let kind = schema.get("type").and_then(Value::as_str);
    if kind == Some("array") {
        let item = schema
            .get("items")
            .map_or_else(|| "unknown".to_owned(), |s| ts_type(s, depth + 1));
        return format!("Array<{item}>");
    }
    if kind == Some("object") || schema.get("properties").is_some() {
        let Some(props) = schema.get("properties").and_then(Value::as_object) else {
            return "Record<string, unknown>".to_owned();
        };
        let required: BTreeSet<&str> = schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let fields: Vec<String> = props
            .iter()
            .map(|(k, v)| {
                let opt = if required.contains(k.as_str()) {
                    ""
                } else {
                    "?"
                };
                format!("{k}{opt}: {}", ts_type(v, depth + 1))
            })
            .collect();
        return format!("{{ {} }}", fields.join("; "));
    }
    match kind {
        Some("integer") => "number".to_owned(),
        Some("string" | "boolean" | "number" | "null") => kind.unwrap().to_owned(),
        _ => "unknown".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tools() -> Vec<Value> {
        vec![
            json!({
                "name": "status",
                "description": "Check repository freshness.",
                "inputSchema": {
                    "type": "object",
                    "required": ["repo"],
                    "properties": {
                        "repo": {"type": "string"},
                        "brief": {"type": "boolean"}
                    }
                },
                "outputSchema": {"type": "object"}
            }),
            json!({
                "name": "search_graph",
                "description": "Search symbols in the graph.",
                "inputSchema": {
                    "type": "object",
                    "required": ["repo", "query"],
                    "properties": {
                        "repo": {"type": "string"},
                        "query": {"type": "string"}
                    }
                },
                "outputSchema": {"type": "object"}
            }),
            json!({
                "name": "memory_record",
                "description": "Persist a verified fact.",
                "inputSchema": {
                    "type": "object",
                    "required": ["repo", "fact", "confidence"],
                    "properties": {
                        "repo": {"type": "string"},
                        "fact": {"type": "string"},
                        "confidence": {"type": "integer"}
                    }
                }
            }),
            json!({
                "name": "validate_change",
                "description": "Validate working tree changes.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "repo": {"type": "string"},
                        "run": {"type": "boolean"}
                    }
                }
            }),
        ]
    }

    #[test]
    fn catalog_resolves_aliases_and_enforces_read_only() {
        let rw = Catalog::from_tools(&sample_tools(), false);
        assert!(rw.resolve("search").is_some());
        assert!(rw.resolve("cgrx.search_graph").is_some());
        assert!(rw.resolve("memory.record").is_some());

        let ro = Catalog::from_tools(&sample_tools(), true);
        assert!(ro.resolve("memory_record").is_none());
        let mut run_args = Map::new();
        run_args.insert("run".to_owned(), json!(true));
        assert!(ro.validate_call("validate_change", &run_args).is_err());
        let ok_args = Map::new();
        assert!(ro.validate_call("validate_change", &ok_args).is_ok());
    }

    #[test]
    fn declarations_strip_repo_and_include_aliases() {
        let cat = Catalog::from_tools(&sample_tools(), false);
        let dts = cat.declarations();
        assert!(dts.contains("search_graph(args: { query: string }): CgrxPromise<"));
        assert!(dts.contains("search(args: { query: string }): CgrxPromise<"));
        assert!(dts.contains("status(args?: { brief?: boolean }): CgrxPromise<"));
        assert!(dts.contains("at(repo: string): CgrxAPI;"));
    }

    #[test]
    fn solve_is_discoverable_only_with_task_context() {
        let absent = Catalog::from_tools(&sample_tools(), true);
        assert!(absent.describe("solve").is_none());
        let cat = Catalog::from_tools(
            &[
                json!({"name":"prepare_task_context","description":"Read task context",
                "inputSchema":{"type":"object","properties":{}}}),
            ],
            true,
        );
        assert_eq!(cat.describe("cgrx.solve").unwrap()["effect"], false);
        assert_eq!(cat.search("solve")[0]["method"], "cgrx.solve");
        assert!(cat.declarations().contains("solve(options:"));
        assert!(cat.resolve("solve").is_none());
    }
}
