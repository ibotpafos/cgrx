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
        .map(|hit| {
            let d = hit.record.decision;
            json!({"id":d.id,"fact":d.fact,"confidence":d.confidence,"freshness":hit.freshness})
        })
        .collect();
    Ok((rows, result.truncated))
}

impl Server {
    pub(super) fn task_packet(
        &mut self,
        args: Arguments,
        plan: bool,
    ) -> Result<Value, JsonRpcError> {
        let budget = args.budget.unwrap_or(DEFAULT_BUDGET);
        let task = args.task.trim();
        if task.is_empty()
            || args.task.chars().count() > 1024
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
        let enabled = args.include_memory.unwrap_or(true);
        let store = self.memory.as_ref().filter(|_| enabled);
        let (graph, memory) = std::thread::scope(|s| {
            let job = store.and_then(|m| {
                std::thread::Builder::new()
                    .spawn_scoped(s, move || recall(m, task))
                    .ok()
            });
            let graph = if plan {
                backend.prepare_change_plan(task, &scope)
            } else {
                backend.prepare_task_context(task, &scope)
            };
            let memory = job.and_then(|j| j.join().ok()).and_then(Result::ok);
            (graph, memory)
        });
        let mut value = graph.map_err(backend_error)?;
        value["memory_status"] = json!(if !enabled {
            "disabled"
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
    value["truncated"] = json!(true);
    if value.get("candidates").is_some() {
        return bound_plan(value, fits);
    }
    // Reduce oversized sources together before discarding related evidence.
    for limit in [1024, 384, 128] {
        let mut changed = false;
        if let Some(defs) = value["definitions"].as_array_mut() {
            for def in defs {
                if let Some(code) = def["source"].as_str()
                    && let Some((end, _)) = code.char_indices().nth(limit)
                {
                    def["source"] = json!(&code[..end]);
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
