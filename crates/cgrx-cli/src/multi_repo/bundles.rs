//! Opt-in tools for the full multi-repository server. Nested reads share the
//! original admission permit and repository cache, never a second MCP server.
use super::{JsonRpcError, JsonRpcRequest, Router, Tokenizer, Toolset, error, validate_root};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub(super) const NAMES: &[&str] = &[
    "batch",
    "search_bundle",
    "workspace_delta",
    "context_delta",
    "test_summary",
    "ci_summary",
    "job_summary",
];
const READS: &[&str] = &[
    "status",
    "get_outline",
    "get_code_snippet",
    "search_graph",
    "find_usages",
    "prepare_task_context",
    "prepare_edit_bundle",
    "prepare_change_plan",
    "review_change",
    "check_index_coverage",
    "analyze_change_impact",
    "generate_test_plan",
    "memory_recall",
];
const HELPER: &str = include_str!("../../../../scripts/cgrx_local.py");
const LIMIT: usize = 32768;

fn invalid(message: &str) -> JsonRpcError {
    error("cgrx.invalid_arguments", message)
}

#[derive(Default)]
pub(super) struct Bundles {
    pub(super) schemas: Vec<Value>,
    python: PathBuf,
    reads: Vec<String>,
    // Only digests and relative names are retained, never source or output logs.
    snapshots: VecDeque<(String, String, Value)>,
}

impl Bundles {
    pub(super) fn configured(toolset: Toolset) -> Self {
        let python = PathBuf::from(std::env::var_os("CGRX_BUNDLE_PYTHON").unwrap_or_default());
        if toolset != Toolset::Full || !python.is_absolute() || !python.is_file() {
            return Self::default();
        }
        let reads: Vec<String> = std::env::var("CGRX_BUNDLE_READS")
            .unwrap_or_default()
            .split(',')
            .filter(|s| READS.contains(s))
            .map(String::from)
            .collect();
        let mut schemas = Vec::new();
        let string = json!({"type":"string"});
        let object = json!({"type":"object"});
        let array = json!({"type":"array","items":object});
        let mut add = |name: &str, description: &str, properties: Value, required: &[&str]| {
            schemas.push(json!({"name":name,"description":description,
                "inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}}));
        };
        if reads.iter().any(|s| s == "status") {
            add(
                "batch",
                "1-8 independent same-root reads. Brief status included. No writes or nested repo.",
                json!({"calls":{"type":"array","minItems":1,"maxItems":8,"items":{"type":"object","required":["name"],"properties":{"name":{"type":"string","enum":reads},"arguments":object},"additionalProperties":false}}}),
                &["calls"],
            );
            if ["search_graph", "prepare_task_context"]
                .iter()
                .all(|n| reads.iter().any(|s| s == n))
            {
                add(
                    "search_bundle",
                    "Auto routes simple identifiers to search and multi-term queries to search plus context. Use bundle for callers and tests.",
                    json!({"query":string,"mode":{"type":"string","enum":["auto","search","bundle"]},"paths":{"type":"array","items":string},"budget":{"type":"integer","minimum":1}}),
                    &["query"],
                );
            }
        }
        add(
            "workspace_delta",
            "Git status, numstat and diff check together. Use compact=true and a unique task scope for automatic deltas. Reset after handoff.",
            json!({"previous":string,"model_view":{"type":"boolean"},"compact":{"type":"boolean"},"scope":string,"reset":{"type":"boolean"}}),
            &[],
        );
        add(
            "context_delta",
            "Read tracked source ranges (1-based inclusive, up to 400 lines each) or compare keyed items. Unique task scope enables automatic deltas. Reset after compaction.",
            json!({"items":object,"ranges":{"type":"array","minItems":1,"maxItems":16,"items":{"type":"object","required":["path","start","end"],"properties":{"path":string,"start":{"type":"integer"},"end":{"type":"integer"}},"additionalProperties":false}},"scope":string,"previous":string,"reset":{"type":"boolean"}}),
            &[],
        );
        add(
            "test_summary",
            "Group sanitized test diagnostics with actual exit. For large logs use cgrx-local check locally.",
            json!({"exit":{"type":"integer"},"log":{"anyOf":[string,object,array]}}),
            &["exit", "log"],
        );
        add(
            "ci_summary",
            "Reduce complete check results and unresolved review threads. Preserve pagination gaps.",
            json!({"checks":array,"threads":array,"truncated":{"type":"boolean"},"previous":string,"scope":string,"reset":{"type":"boolean"}}),
            &["checks"],
        );
        add(
            "job_summary",
            "Collapse watcher events by id and status. Retain failures. No job execution.",
            json!({"events":array,"truncated":{"type":"boolean"}}),
            &["events"],
        );
        Self {
            schemas,
            python,
            reads,
            snapshots: VecDeque::new(),
        }
    }

    pub(super) fn contains(&self, name: &str) -> bool {
        self.schemas.iter().any(|s| s["name"] == name)
    }

    pub(super) fn validate(&self, name: &str, args: &Value) -> Result<(), JsonRpcError> {
        let schema = &self
            .schemas
            .iter()
            .find(|s| s["name"] == name)
            .expect("registered")["inputSchema"];
        let obj = args
            .as_object()
            .ok_or_else(|| invalid("provide an object with repo"))?;
        if obj
            .keys()
            .any(|k| k != "repo" && schema["properties"].get(k).is_none())
            || schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|k| !obj.contains_key(k.as_str().unwrap()))
        {
            return Err(invalid(
                "check required fields and remove unsupported arguments",
            ));
        }
        for (key, value) in obj {
            let rule = &schema["properties"][key];
            let valid = match rule["type"].as_str() {
                Some("integer") => {
                    value.is_i64() && (key != "budget" || value.as_i64().is_some_and(|x| x > 0))
                }
                Some("boolean") => value.is_boolean(),
                Some("array") => value.as_array().is_some_and(|v| {
                    v.iter().all(|x| {
                        if key == "paths" {
                            x.is_string()
                        } else {
                            x.is_object()
                        }
                    })
                }),
                Some("object") => value.is_object(),
                Some("string") => {
                    value.is_string()
                        && rule["enum"]
                            .as_array()
                            .is_none_or(|options| options.contains(value))
                }
                _ => true,
            };
            if !valid {
                return Err(invalid("invalid field type or option"));
            }
        }
        if args.to_string().len() > 512 * 1024 {
            return Err(invalid("input exceeds 512 KiB; summarize locally"));
        }
        if name == "context_delta" && (obj.contains_key("items") == obj.contains_key("ranges")) {
            return Err(invalid("provide either items or ranges"));
        }
        if name == "batch" {
            let calls = args["calls"]
                .as_array()
                .ok_or_else(|| invalid("calls must be an array"))?;
            if !(1..=8).contains(&calls.len()) {
                return Err(invalid("provide 1..8 independent reads"));
            }
            for c in calls {
                let n = c["name"].as_str().unwrap_or_default();
                if !self.reads.iter().any(|allowed| allowed == n)
                    || c.as_object()
                        .unwrap()
                        .keys()
                        .any(|k| k != "name" && k != "arguments")
                    || c.get("arguments")
                        .is_some_and(|a| !a.is_object() || a.get("repo").is_some())
                {
                    return Err(invalid(&format!(
                        "batch accepts same-repo reads only, no repo overrides. Enabled: {}",
                        self.reads.join(", ")
                    )));
                }
            }
        }
        Ok(())
    }

    fn summarize(
        &mut self,
        client: u64,
        root: &Path,
        name: &str,
        mut args: Value,
    ) -> Result<(Value, String), JsonRpcError> {
        let auto = args["scope"].as_str().is_some_and(|s| !s.trim().is_empty());
        let key = blake3::hash(
            json!([client, root, name, args["scope"], args["ranges"]])
                .to_string()
                .as_bytes(),
        )
        .to_hex()
        .to_string();
        let previous = args.as_object_mut().unwrap().remove("previous");
        let mut reset = false;
        if args["reset"] == true {
            reset = true;
        } else if let Some(handle) = previous {
            if let Some((_, _, snapshot)) = self
                .snapshots
                .iter()
                .find(|(k, h, _)| *k == key && handle == *h)
            {
                args["previous"] = snapshot.clone();
            } else {
                reset = true;
            }
        }
        if auto
            && !reset
            && args.get("previous").is_none()
            && let Some((_, _, snapshot)) = self.snapshots.iter().rev().find(|(k, _, _)| k == &key)
        {
            args["previous"] = snapshot.clone();
        }
        let failure = || {
            error(
                "cgrx.summary_failed",
                "invalid summary data or local read failed; inspect original evidence",
            )
        };
        let mut child = Command::new(&self.python)
            .args(["-I", "-S", "-c", HELPER, "--bridge", name])
            .current_dir(root)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| failure())?;
        let write = child
            .stdin
            .take()
            .unwrap()
            .write_all(args.to_string().as_bytes());
        let output = child.wait_with_output().map_err(|_| failure())?;
        if write.is_err() || !output.status.success() {
            return Err(failure());
        }
        let mut report: Value = serde_json::from_slice(&output.stdout).map_err(|_| failure())?;
        let snapshot = report
            .as_object_mut()
            .ok_or_else(failure)?
            .remove("snapshot");
        let full = report.as_object_mut().unwrap().remove("_full");
        let git_view = report.as_object_mut().unwrap().remove("_git_view");
        if let Some(s) = snapshot {
            let bytes = s.to_string();
            if bytes.len() <= 512 * 1024 && report.to_string().len() + 80 <= LIMIT {
                let h = blake3::hash(bytes.as_bytes()).to_hex()[..24].to_string();
                if self.snapshots.len() >= 16 {
                    self.snapshots.pop_front();
                }
                self.snapshots.push_back((key, h.clone(), s));
                report["handle"] = json!(h);
            }
        }
        if reset {
            report["reset"] = json!(true);
        }
        let baseline = match name {
            "workspace_delta" => String::new(),
            "context_delta" => full
                .as_ref()
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| args["items"].to_string()),
            _ => {
                args.as_object_mut().unwrap().remove("previous");
                args.to_string()
            }
        };
        if let Some(Value::String(view)) = git_view {
            report["_git_view"] = json!(view);
        }
        Ok((report, baseline))
    }
}

impl Router {
    pub(super) fn bundle(
        &mut self,
        request: JsonRpcRequest,
        repo_id: &mut Option<String>,
        cache: &mut &'static str,
    ) -> Result<Value, JsonRpcError> {
        let name = request.params["name"].as_str().unwrap();
        let mut args = request.params["arguments"].clone();
        let path = args
            .as_object_mut()
            .unwrap()
            .remove("repo")
            .ok_or_else(|| invalid("absolute Git root required"))?;
        let dir = Path::new(path.as_str().unwrap_or_default());
        if !dir.is_absolute() {
            return Err(invalid("use an absolute local Git root, not @shared"));
        }
        let root = dir.canonicalize().map_err(|_| invalid("invalid repo"))?;
        validate_root(&root)?;
        *repo_id = Some(
            blake3::hash(root.as_os_str().as_encoded_bytes())
                .to_hex()
                .to_string(),
        );
        let (mut data, baseline, reads) = if matches!(name, "batch" | "search_bundle") {
            self.local_reads(name, &args, &root, repo_id, cache)?
        } else {
            let (report, base) = self.bundles.summarize(self.client, &root, name, args)?;
            (report, base, 0)
        };
        let toon = data.as_object_mut().unwrap().remove("_toon");
        let git_view = data.as_object_mut().unwrap().remove("_git_view");
        let mut visible = data.to_string();
        let mut base = baseline;
        if data.get("reset").is_none()
            && let Some(Value::String(mut view)) = git_view
            && visible.len() <= LIMIT
        {
            if let Some(handle) = data["handle"].as_str() {
                view.push_str(&format!("\nhandle: \"{handle}\""));
            }
            if view.len() < visible.len()
                && let Ok(tok) = Tokenizer::o200k_base()
                && tok.count(&view) < tok.count(&visible)
            {
                base = visible;
                visible = view;
            }
        }
        if data.get("reset").is_none()
            && let Some(Value::String(mut table)) = toon
        {
            if let Some(handle) = data["handle"].as_str() {
                table.push_str(&format!("\nhandle: \"{handle}\""));
            }
            if table.len() < visible.len() {
                base = visible;
                visible = table;
            }
        }
        let overflow = visible.len() > LIMIT;
        if overflow {
            data = json!({"partial":true,"required_bytes":visible.len(),"action":"narrow scope or inspect original result; no verdict"});
            visible = data.to_string();
        }
        let mut metrics = json!({"local_reads":reads});
        if !overflow
            && base.len() <= 512 * 1024
            && let Ok(tok) = Tokenizer::o200k_base()
        {
            metrics["returned_tokens"] = json!(tok.count(&visible));
            if !base.is_empty() {
                metrics["baseline_tokens"] = json!(tok.count(&base));
            }
        }
        Ok(json!({"jsonrpc":"2.0","id":request.id,"result":{
            "content":[{"type":"text","text":visible}],"structuredContent":data,"_meta":metrics}}))
    }

    fn local_reads(
        &mut self,
        name: &str,
        args: &Value,
        root: &Path,
        repo_id: &mut Option<String>,
        cache: &mut &'static str,
    ) -> Result<(Value, String, usize), JsonRpcError> {
        let mut mode = "batch";
        let mut calls = vec![json!({"name":"status","arguments":{"brief":true}})];
        if name == "batch" {
            calls.extend(args["calls"].as_array().unwrap().iter().cloned());
        } else {
            let q = args["query"].as_str().unwrap().trim();
            if q.is_empty() {
                return Err(invalid("provide a search query"));
            }
            let requested = args["mode"].as_str().unwrap_or("auto");
            mode = match requested {
                "auto" if q.chars().all(|c| c.is_alphanumeric() || c == '_') => "search",
                "auto" => "bundle",
                other => other,
            };
            let mut query = json!({"query":q,"brief":true,"limit":5,"include_body":true});
            if let Some(paths) = args.get("paths") {
                query["scope"] = json!({"include":paths});
            }
            calls.push(json!({"name":"search_graph","arguments":query}));
            if mode == "bundle" {
                calls.push(json!({"name":"prepare_task_context","arguments":{
                    "task":q,"paths":args.get("paths").cloned().unwrap_or(json!([])),
                    "budget":args.get("budget").cloned().unwrap_or(json!(1800)),"include_memory":false}}));
            }
        }
        let mut seen: BTreeMap<(String, String), usize> = BTreeMap::new();
        let mut results: Vec<Value> = Vec::new();
        let mut errors = Vec::new();
        let mut partial = false;
        let mut baseline = String::new();
        let auto = name == "search_bundle" && args["mode"].as_str().unwrap_or("auto") == "auto";
        let mut expanded = false;
        let mut extra = 0;
        let mut idx = 0;
        while idx < calls.len() {
            let c = &calls[idx];
            let n = c["name"].as_str().unwrap();
            let mut params = c.get("arguments").cloned().unwrap_or(json!({}));
            params["repo"] = json!(root);
            let key = (n.to_owned(), params.to_string());
            if let Some(i) = seen.get(&key) {
                results.push(results[*i].clone());
                idx += 1;
                continue;
            }
            seen.insert(key, idx);
            let validation = cgrx_mcp::validate_memory_arguments(n, &params);
            let req = JsonRpcRequest {
                jsonrpc: "2.0".into(),
                method: "tools/call".into(),
                id: Some(json!(idx)),
                params: json!({"name":n,"arguments":params}),
            };
            let reply = validation.and_then(|_| self.call(req.clone(), repo_id, cache, true));
            let mut response = match reply {
                Ok(r) => r,
                Err(e) => json!({"error":e}),
            };
            if !response["result"]["structuredContent"].is_object()
                || response["result"]["isError"] == true
            {
                if idx == 0 {
                    return Err(error(
                        "cgrx.status_failed",
                        "cannot establish current repository status",
                    ));
                }
                errors
                    .push(json!({"index":idx-1,"tool":n,"code":response["error"]["data"]["code"]}));
                results.push(Value::Null);
                idx += 1;
                continue;
            }
            let mut value = response["result"]["structuredContent"].take();
            if auto && n == "search_graph" && value["page"]["has_more"] == true {
                let mut wider = req;
                wider.params["arguments"]["limit"] = json!(16);
                extra += 1;
                if let Ok(mut next) = self.call(wider, repo_id, cache, true)
                    && next["result"]["structuredContent"].is_object()
                    && next["result"]["isError"] != true
                    && next["result"]["structuredContent"].to_string().len() < LIMIT / 2
                {
                    value = next["result"]["structuredContent"].take();
                    response = next;
                    expanded = true;
                }
            }
            if auto
                && n == "search_graph"
                && mode == "search"
                && (value["n"] == 0
                    || value["total"] == 0
                    || value["rows"].as_array().is_some_and(Vec::is_empty)
                    || value["results"].as_array().is_some_and(Vec::is_empty)
                    || value["partial"] == true)
            {
                calls.push(json!({"name":"prepare_task_context","arguments":{"task":args["query"],"paths":args.get("paths").cloned().unwrap_or(json!([])),"budget":args.get("budget").cloned().unwrap_or(json!(1800)),"include_memory":false}}));
                expanded = true;
            }
            partial |= value["page"]["has_more"] == true;
            partial |=
                value["partial"] == true || value["truncated"] == true || value["more"] == true;
            baseline.push_str(
                response["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap_or_default(),
            );
            if idx == 0 {
                for field in ["changed", "gaps"] {
                    if let Some(rows) = value[field].as_array_mut()
                        && rows.len() > 4
                    {
                        rows.truncate(4);
                        value["more"] = json!(true);
                        partial = true;
                    }
                }
            }
            results.push(value);
            idx += 1;
        }
        let status = results.remove(0);
        let report = json!({"mode":mode,"expanded":expanded,"status":status,"results":results,"errors":errors,
            "partial":partial||!errors.is_empty(),"deduplicated":calls.len()-seen.len()});
        Ok((
            report,
            if errors.is_empty() {
                baseline
            } else {
                String::new()
            },
            seen.len() + extra,
        ))
    }
}
