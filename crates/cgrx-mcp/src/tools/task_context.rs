use super::{
    AgentMemoryQuery, JsonRpcError, MemoryRecallQuery, MemoryStore, Server, Tokenizer,
    backend_error, internal_error, now_unix_nanos,
};
use cgrx_core::{RelationKind, Scope};
use serde::Deserialize;
use serde_json::{Value, json};

const DEFAULT_BUDGET: u32 = 2000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Arguments {
    task: String,
    #[serde(default)]
    paths: Vec<String>,
    budget: Option<u32>,
    include_memory: Option<bool>,
    intelligence: Option<bool>,
    edits: Option<Value>,
}

fn invalid(message: impl Into<String>) -> JsonRpcError {
    JsonRpcError::typed(-32602, "cgrx.invalid_arguments", message.into())
}

fn recall(store: &MemoryStore, task: &str) -> std::io::Result<(Vec<Value>, bool)> {
    let result = store.agent_recall(&AgentMemoryQuery {
        recall: MemoryRecallQuery {
            query: Some(task.to_owned()),
            limit: 3,
            min_confidence: 0,
            privacy_tag: None,
            revision: None,
            now_unix_nanos: now_unix_nanos(),
        },
        updated_since_unix_nanos: None,
        updated_before_unix_nanos: None,
        memory_kind: None,
        task_id: None,
        path: None,
        symbol: None,
        include_stale: false,
        id: None,
        include_history: false,
    })?;
    let rows = result
        .results
        .into_iter()
        .filter(|hit| hit.record.source_ref.as_deref() != Some("task-feedback:incorrect"))
        .map(|hit| {
            let d = hit.record.decision;
            json!({"id":d.id,"fact":d.fact,"confidence":d.confidence,"freshness":hit.freshness})
        })
        .collect();
    Ok((rows, result.truncated))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Failure {
    log: String,
    budget: Option<u32>,
    include_memory: Option<bool>,
}

impl Server {
    pub(super) fn diagnose(&mut self, args: Failure, name: &str) -> Result<Value, JsonRpcError> {
        self.task_packet(
            Arguments {
                task: args.log,
                paths: vec![],
                budget: args.budget,
                include_memory: args.include_memory,
                intelligence: None,
                edits: None,
            },
            name,
        )
    }
    pub(super) fn task_packet(
        &mut self,
        args: Arguments,
        name: &str,
    ) -> Result<Value, JsonRpcError> {
        let budget = args.budget.unwrap_or(DEFAULT_BUDGET);
        let task = args.task.trim();
        let diagnose = matches!(name, "diagnose_failure" | "prepare_fix");
        if diagnose && (task.is_empty() || args.task.chars().count() > 65536) {
            return Err(invalid("log requires 1..65536 characters"));
        }
        if task.is_empty()
            || (!diagnose && args.task.chars().count() > 1024)
            || !(512..=8000).contains(&budget)
            || args.paths.len() > 32
            || args
                .paths
                .iter()
                .any(|p| p.trim().is_empty() || p.chars().count() > 1024)
        {
            return Err(invalid(
                "task requires 1..1024 characters, budget 512..8000 and at most 32 non-empty paths of up to 1024 characters",
            ));
        }
        let scope = Scope {
            include: args.paths,
            exclude: Vec::new(),
            relation_kinds: vec![
                RelationKind::Calls,
                RelationKind::Imports,
                RelationKind::References,
                RelationKind::Implements,
            ],
            max_depth: 1,
        };
        scope.validate_patterns().map_err(invalid)?;
        let backend = self
            .backend
            .as_mut()
            .ok_or_else(|| invalid("repository graph required"))?;
        if args.intelligence.is_some() && name != "prepare_task_context" {
            return Err(invalid("intelligence requires prepare_task_context"));
        }
        if let Some(ops) = args.edits {
            if name != "prepare_edit_bundle" {
                return Err(invalid("edits require prepare_edit_bundle"));
            }
            let mut value = backend
                .structural_preview(ops, &scope)
                .map_err(backend_error)?;
            bound_task_context(&mut value, args.budget)?;
            return Ok(value);
        }
        let enabled = args.include_memory.unwrap_or(true);
        let store = self.memory.as_ref().filter(|_| enabled);
        let (graph, memory) = std::thread::scope(|s| {
            let job = store.filter(|_| !diagnose).and_then(|m| {
                std::thread::Builder::new()
                    .spawn_scoped(s, move || recall(m, task))
                    .ok()
            });
            let graph = match name {
                "prepare_fix" => backend.prepare_fix(task, &scope),
                "find_implementation_examples" => backend.implementation_examples(task, &scope),
                "prepare_change_plan" => backend.prepare_change_plan(task, &scope),
                "prepare_task_context" if args.intelligence == Some(true) => {
                    backend.intelligent_context(task, &scope)
                }
                "prepare_task_context" => backend.prepare_task_context(task, &scope),
                _ => backend.edit_evidence(task, &scope, diagnose),
            };
            // Only indexed identifiers may reach memory, never log contents.
            let memory = if diagnose {
                graph
                    .as_ref()
                    .ok()
                    .and_then(|g| g["definitions"][0]["symbol"].as_str())
                    .and_then(|symbol| recall(store?, symbol).ok())
            } else {
                job.and_then(|j| j.join().ok()).and_then(Result::ok)
            };
            (graph, memory)
        });
        let mut value = graph.map_err(backend_error)?;
        value["memory_status"] = json!(if !enabled {
            "disabled"
        } else if diagnose && value["definitions"][0].is_null() {
            "skipped"
        } else if memory.is_some() {
            "ok"
        } else {
            "unavailable"
        });
        let (rows, more) = memory.unwrap_or_default();
        value["memory"] = Value::Array(rows);
        if more {
            value["truncated"] = json!(true);
        }
        bound_task_context(&mut value, args.budget)?;
        Ok(value)
    }
}

/// Apply the same limit after a multi-repository router adds its metadata.
pub fn bound_task_context(value: &mut Value, requested: Option<u32>) -> Result<(), JsonRpcError> {
    let budget = requested.unwrap_or(DEFAULT_BUDGET);
    let tokenizer = Tokenizer::o200k_base().map_err(internal_error)?;
    let fits = |v: &Value| tokenizer.count(&v.to_string()) <= budget;
    if fits(value) {
        return Ok(());
    }
    if value.get("replacements").is_some() {
        return Err(invalid("complete edit batch exceeds budget"));
    }
    value["truncated"] = json!(true);
    for key in ["brain", "predictions"] {
        if let Some(obj) = value.as_object_mut()
            && obj.remove(key).is_some()
            && fits(value)
        {
            return Ok(());
        }
    }
    if let Some(obj) = value.as_object_mut()
        && obj.remove("reference_hints").is_some()
        && fits(value)
    {
        return Ok(());
    }
    if value.get("candidates").is_some() {
        return bound_plan(value, fits);
    }
    // Reduce oversized sources together before discarding related evidence.
    if let Some(fix) = value.get_mut("fix").and_then(Value::as_object_mut) {
        fix.remove("history");
        if fits(value) {
            return Ok(());
        }
    }
    for key in ["examples", "declarations"] {
        let mut removed = false;
        if let Some(defs) = value["definitions"].as_array_mut() {
            for def in defs {
                removed |= def.as_object_mut().unwrap().remove(key).is_some();
            }
        }
        if removed && fits(value) {
            return Ok(());
        }
    }
    for limit in [1024, 384, 128] {
        let mut changed = false;
        if let Some(defs) = value["definitions"].as_array_mut() {
            for def in defs {
                if let Some(code) = def["source"].as_str()
                    && let Some((end, _)) = code.char_indices().nth(limit)
                {
                    def["source"] = json!(&code[..end]);
                    if def["verified"] == true {
                        def["end"] = json!(def["start"].as_u64().unwrap() + end as u64);
                    }
                    def["partial"] = json!(true);
                    changed = true;
                }
            }
        }
        if changed && fits(value) {
            return Ok(());
        }
    }
    // Keep at least one result per lane where possible. References use the
    // definition's position, so only remove definitions from the tail.
    for keep in [1, 0] {
        for lane in ["test_hints", "callers", "dependencies", "tests", "memory"] {
            while value[lane].as_array().is_some_and(|rows| rows.len() > keep) {
                value[lane].as_array_mut().unwrap().pop();
                if fits(value) {
                    return Ok(());
                }
            }
        }
    }
    while let Some(defs) = value["definitions"].as_array_mut() {
        if defs.pop().is_none() {
            break;
        }
        if defs.is_empty() && value.get("fix").is_some() {
            value["fix"] = json!({"status":"insufficient_context","options":[]});
        }
        if fits(value) {
            return Ok(());
        }
    }
    Err(invalid("budget too small for snapshot"))
}

// Each candidate owns all its steps. Removing a candidate never leaves
// dangling references to a definition or a branch of the call graph.
fn bound_plan(value: &mut Value, fits: impl Fn(&Value) -> bool) -> Result<(), JsonRpcError> {
    for candidate in value["candidates"].as_array_mut().unwrap() {
        if let Some(text) = candidate["source"].as_str()
            && let Some((end, _)) = text.char_indices().nth(128)
        {
            candidate["source"] = json!(&text[..end]);
            candidate["partial"] = json!(true);
        }
    }
    if fits(value) {
        return Ok(());
    }
    for keep in [1, 0] {
        while value["memory"]
            .as_array()
            .is_some_and(|notes| notes.len() > keep)
        {
            value["memory"].as_array_mut().unwrap().pop();
            if fits(value) {
                return Ok(());
            }
        }
        for action in [
            "compare_usage",
            "review_indirect_caller",
            "inspect_import_hint",
            "review_dependency",
            "review_caller",
            "inspect_test_hint",
            "run_test",
        ] {
            let mut removed = false;
            for candidate in value["candidates"].as_array_mut().unwrap() {
                let mut count = 0;
                candidate["steps"].as_array_mut().unwrap().retain(|step| {
                    if step["action"] != action {
                        return true;
                    }
                    count += 1;
                    removed |= count > keep;
                    count <= keep
                });
            }
            if removed && fits(value) {
                return Ok(());
            }
        }
        while value["candidates"].as_array().unwrap().len() > 1 {
            value["candidates"].as_array_mut().unwrap().pop();
            if fits(value) {
                return Ok(());
            }
        }
    }
    Err(invalid("budget too small for change plan"))
}
