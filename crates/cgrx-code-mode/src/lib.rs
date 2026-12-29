//! Native Rust Code Mode engine for CGRX (Claude Code–style stateful JS REPL).

mod budget;
mod catalog;
mod repl_rewrite;
mod runtime;

pub use budget::{DEFAULT_BUDGET, MAX_BUDGET, MIN_BUDGET, ensure_private_dir};
pub use catalog::Catalog;

use budget::Budgeter;
use cgrx_mcp::{JsonRpcResponse, Toolset};
use runtime::ReplRuntime;
use serde_json::{Value, json};
use std::path::PathBuf;

const MAX_PROGRAM_BYTES: usize = 32 * 1024;
const MAX_INPUT_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug)]
pub struct DispatcherConfig {
    pub toolset: Toolset,
    pub read_only: bool,
    pub multi_repo: bool,
    pub default_repo: Option<PathBuf>,
    pub workflow_store: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct ToolOutcome {
    pub data: Value,
    pub partial: bool,
}

#[derive(Clone, Debug)]
pub struct ToolError {
    pub code: String,
    pub message: String,
    pub data: Option<Value>,
}

pub type PendingRead = Box<dyn FnOnce() -> Result<ToolOutcome, ToolError>>;

/// Bridge from the QuickJS REPL to the underlying CGRX server/router/daemon.
pub trait ToolDispatcher {
    fn config(&self) -> &DispatcherConfig;
    /// Monotonic interval spent opening a managed index on this request's route.
    fn last_index_open(&self) -> Option<(std::time::Instant, std::time::Instant)> {
        None
    }
    fn queue_read(
        &mut self,
        _name: &str,
        _args: &Value,
        _skip_refresh: bool,
    ) -> Option<PendingRead> {
        None
    }
    fn call_underlying_tool(
        &mut self,
        name: &str,
        arguments: Value,
        skip_refresh: bool,
    ) -> Result<ToolOutcome, ToolError>;
}

/// Per-connection stateful Code Mode session (QuickJS-NG VM + catalog + budgeter).
pub struct CodeModeSession {
    config: DispatcherConfig,
    catalog: Catalog,
    runtime: ReplRuntime,
    budgeter: Budgeter,
    active_repo: Option<String>,
}

impl CodeModeSession {
    pub fn new(config: DispatcherConfig, underlying_tools: &[Value]) -> Result<Self, String> {
        let catalog = Catalog::from_tools(underlying_tools, config.read_only);
        let runtime = ReplRuntime::new(&catalog, config.multi_repo)?;
        let budgeter = Budgeter::new(config.workflow_store.clone())?;
        let active_repo = config
            .default_repo
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        Ok(Self {
            config,
            catalog,
            runtime,
            budgeter,
            active_repo,
        })
    }

    #[must_use]
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    #[must_use]
    pub fn typescript_declarations(&self) -> String {
        self.catalog.declarations()
    }

    /// Compact 3-tool MCP schema advertised by `tools/list` in Code Mode.
    #[must_use]
    pub fn advertised_tools(&self) -> Vec<Value> {
        advertised_tools_schema(self.config.multi_repo)
    }

    /// Handle a Code Mode `tools/call` (`execute`, `search`, or `describe`).
    pub fn handle_call(
        &mut self,
        id: Value,
        tool_name: &str,
        arguments: Value,
        dispatcher: &mut dyn ToolDispatcher,
    ) -> JsonRpcResponse {
        let result = match tool_name {
            "search" => self.handle_search(&arguments),
            "describe" => self.handle_describe(&arguments),
            "execute" => self.handle_execute(&arguments, dispatcher),
            _ => Err(format!(
                "unknown Code Mode tool '{tool_name}'; available: execute, search, describe"
            )),
        };

        match result {
            Ok(payload) => {
                let text = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned());
                let is_error = payload.get("error").is_some();
                JsonRpcResponse::success(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": text }],
                        "structuredContent": payload,
                        "isError": is_error
                    }),
                )
            }
            Err(message) => {
                let payload = json!({ "error": message });
                let text = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_owned());
                JsonRpcResponse::success(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": text }],
                        "structuredContent": payload,
                        "isError": true
                    }),
                )
            }
        }
    }

    fn handle_search(&mut self, args: &Value) -> Result<Value, String> {
        let query = args.get("query").and_then(Value::as_str).unwrap_or("");
        if query.len() > 256 {
            return Err("invalid_query: exceeds 256 bytes".to_owned());
        }
        let matches = self.catalog.search(query);
        let workflows = self.budgeter.list_workflows(query);
        let truncated = matches.len() > 24 || workflows.len() > 16;
        let payload = json!({
            "methods": matches.into_iter().take(24).collect::<Vec<_>>(),
            "workflows": workflows.into_iter().take(16).collect::<Vec<_>>(),
            "read_only": self.catalog.is_read_only(),
            "truncated": truncated,
        });
        self.budgeter.fit_or_page(payload, DEFAULT_BUDGET)
    }

    fn handle_describe(&mut self, args: &Value) -> Result<Value, String> {
        let method = args
            .get("method")
            .and_then(Value::as_str)
            .ok_or_else(|| "invalid_arguments: method must be a string".to_owned())?;
        let spec = self
            .catalog
            .describe(method)
            .ok_or_else(|| format!("unknown_method: {method}"))?;
        self.budgeter.fit_or_page(spec, DEFAULT_BUDGET)
    }

    fn handle_execute(
        &mut self,
        args: &Value,
        dispatcher: &mut dyn ToolDispatcher,
    ) -> Result<Value, String> {
        let obj = args
            .as_object()
            .ok_or_else(|| "invalid_arguments: expected JSON object".to_owned())?;

        let budget = match obj.get("budget") {
            None => DEFAULT_BUDGET,
            Some(v) => {
                let n = v
                    .as_u64()
                    .ok_or_else(|| "invalid_budget: expected integer".to_owned())?
                    as usize;
                if !(MIN_BUDGET..=MAX_BUDGET).contains(&n) {
                    return Err(format!(
                        "invalid_budget: must be {MIN_BUDGET}..={MAX_BUDGET}"
                    ));
                }
                n
            }
        };

        if let Some(repo) = obj.get("repo") {
            let repo_str = repo
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "invalid_repo: expected non-empty path string".to_owned())?;
            self.active_repo = Some(repo_str.to_owned());
        }

        if obj.get("reset").and_then(Value::as_bool) == Some(true) {
            self.runtime.reset(&self.catalog, self.config.multi_repo)?;
            self.budgeter.clear_handles();
            if !obj.contains_key("code") && !obj.contains_key("workflow") {
                return Ok(json!({
                    "reset": true,
                    "vars": [],
                    "calls": 0,
                    "partial": false
                }));
            }
        }

        if let Some(handle_val) = obj.get("handle") {
            let handle = handle_val
                .as_str()
                .ok_or_else(|| "invalid_page: handle must be a string".to_owned())?;
            let offset = obj.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            return self.budgeter.read_page(handle, offset, budget);
        }

        let code = match (obj.get("code"), obj.get("workflow")) {
            (Some(c), None) => c
                .as_str()
                .ok_or_else(|| "invalid_program: code must be a string".to_owned())?
                .to_owned(),
            (None, Some(w)) => {
                let name = w
                    .as_str()
                    .ok_or_else(|| "invalid_workflow: workflow must be a string".to_owned())?;
                self.budgeter.load_workflow(name)?
            }
            (Some(_), Some(_)) => {
                return Err(
                    "choose_one_source: provide only one of code, workflow, or handle".to_owned(),
                );
            }
            (None, None) => {
                return Err(
                    "choose_one_source: provide code, workflow, handle, or reset:true".to_owned(),
                );
            }
        };

        if code.trim().is_empty() || code.len() > MAX_PROGRAM_BYTES {
            return Err(format!(
                "invalid_program: code must be 1..={MAX_PROGRAM_BYTES} bytes"
            ));
        }

        let input = obj.get("input").cloned().unwrap_or(Value::Null);
        let input_bytes = serde_json::to_string(&input).map(|s| s.len()).unwrap_or(0);
        if input_bytes > MAX_INPUT_BYTES {
            return Err(format!(
                "invalid_input: input exceeds {MAX_INPUT_BYTES} bytes"
            ));
        }

        let save_as = obj.get("saveAs").and_then(Value::as_str);

        let default_repo = self.active_repo.clone();
        let outcome = match self.runtime.execute_turn(
            &code,
            &input,
            default_repo.as_deref(),
            &self.catalog,
            dispatcher,
        ) {
            Ok(outcome) => outcome,
            Err(err) => {
                // If QuickJS hit OOM or interrupt corruption, rebuild clean VM so subsequent turns work.
                if err.contains("out of memory")
                    || err.contains("interrupted")
                    || err.contains("runtime_corrupt")
                {
                    let _ = self.runtime.reset(&self.catalog, self.config.multi_repo);
                }
                return Err(err);
            }
        };

        let mut payload = json!({
            "result": outcome.result,
            "calls": outcome.calls,
            "partial": !outcome.reasons.is_empty(),
            "vars": outcome.vars,
        });
        if !outcome.reasons.is_empty() {
            payload["next_action"] = json!(if outcome.reasons.contains("tool_error") {
                "inspect_errors"
            } else if outcome.reasons.len() == 1 && outcome.reasons.contains("pagination") {
                "fetch_next_page"
            } else {
                "narrow_scope"
            });
            payload["reasons"] = json!(outcome.reasons);
        }
        if !outcome.logs.is_empty() {
            payload["logs"] = json!(outcome.logs);
        }
        if !outcome.errors.is_empty() {
            payload["errors"] = json!(outcome.errors);
        }
        if let Some(name) = save_as {
            match self.budgeter.save_workflow(name, &code) {
                Ok(()) => payload["saved"] = json!(name),
                Err(e) => payload["saveError"] = json!(e),
            }
        }

        self.budgeter.fit_or_page(payload, budget)
    }
}

/// Static schema generator for `tools/list` and `cgrx schema`.
#[must_use]
pub fn advertised_tools_schema(multi_repo: bool) -> Vec<Value> {
    let mut execute_props = json!({
        "code": {
            "type": "string",
            "description": "JavaScript code to run in the persistent session REPL. Top-level variables persist across calls; supports await, Promise.all, .nothrow(), console.log, and implicit last-expression return."
        },
        "input": {
            "description": "Optional JSON payload bound to `input` for this turn."
        },
        "budget": {
            "type": "integer",
            "minimum": MIN_BUDGET,
            "maximum": MAX_BUDGET,
            "default": DEFAULT_BUDGET,
            "description": "Maximum o200k_base tokens for the response before automatic pagination."
        },
        "handle": {
            "type": "string",
            "description": "Pagination handle from a truncated response."
        },
        "offset": {
            "type": "integer",
            "minimum": 0,
            "description": "Byte offset for the next page of `handle`."
        },
        "reset": {
            "type": "boolean",
            "description": "Reset persistent REPL variables and handles before running."
        },
        "workflow": {
            "type": "string",
            "description": "Run a saved workflow by name (when --store is configured)."
        },
        "saveAs": {
            "type": "string",
            "description": "Save this script under a workflow name (when --store is configured)."
        }
    });
    if multi_repo {
        execute_props["repo"] = json!({
            "type": "string",
            "description": "Absolute canonical Git worktree root bound as default for cgrx.* calls (persists in session until changed; use cgrx.at(otherRepo) for cross-repo calls)."
        });
    }

    vec![
        json!({
            "name": "execute",
            "description": "Run JavaScript in a stateful session REPL with cgrx.* helpers (e.g. `const s = await cgrx.status({brief:true}); const g = await cgrx.search({query:'foo'}); ({freshness:s.freshness, hits:(g.rows ?? g.matches).length})`). Variables persist across calls; supports Promise.all, .nothrow(), console.log, and cgrx.help().",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": execute_props
            },
            "outputSchema": { "type": "object" }
        }),
        json!({
            "name": "search",
            "description": "Find available cgrx.* methods and saved workflows by keyword. Empty query lists all methods.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "query": { "type": "string", "default": "" }
                }
            },
            "outputSchema": { "type": "object" }
        }),
        json!({
            "name": "describe",
            "description": "Get TypeScript signature, arguments, and effect info for one cgrx method or alias.",
            "inputSchema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["method"],
                "properties": {
                    "method": { "type": "string" }
                }
            },
            "outputSchema": { "type": "object" }
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockDispatcher {
        config: DispatcherConfig,
        call_log: Vec<(String, Value)>,
    }

    impl ToolDispatcher for MockDispatcher {
        fn config(&self) -> &DispatcherConfig {
            &self.config
        }
        fn queue_read(&mut self, name: &str, args: &Value, _: bool) -> Option<PendingRead> {
            self.call_log.push((format!("queued:{name}"), args.clone()));
            let repo = args["repo"].clone();
            Some(Box::new(move || {
                Ok(ToolOutcome {
                    data: json!({"repo":repo}),
                    partial: false,
                })
            }))
        }
        fn call_underlying_tool(
            &mut self,
            name: &str,
            arguments: Value,
            _skip_refresh: bool,
        ) -> Result<ToolOutcome, ToolError> {
            self.call_log.push((name.to_owned(), arguments.clone()));
            match name {
                "status" => Ok(ToolOutcome {
                    data: json!({ "freshness": "FRESH", "repo": arguments.get("repo") }),
                    partial: false,
                }),
                "search_graph" => {
                    let q = arguments["query"].as_str().unwrap_or("");
                    if q == "boom" {
                        return Err(ToolError {
                            code: "cgrx.search_failed".to_owned(),
                            message: "simulated failure".to_owned(),
                            data: None,
                        });
                    }
                    Ok(ToolOutcome {
                        data: json!({
                            "matches": [
                                { "symbol": format!("{q}_fn"), "path": "src/lib.rs" },
                                { "symbol": format!("{q}_helper"), "path": "src/util.rs" }
                            ],
                            "partial": q == "partial_hit"
                        }),
                        partial: q == "partial_hit",
                    })
                }
                "get_outline" => Ok(ToolOutcome {
                    data: json!({ "path": arguments["path"], "symbols": ["a", "b"] }),
                    partial: false,
                }),
                "memory_record" => Ok(ToolOutcome {
                    data: json!({ "id": "mem_1", "repo": arguments.get("repo") }),
                    partial: false,
                }),
                _ => Err(ToolError {
                    code: "cgrx.tool_not_found".to_owned(),
                    message: format!("unknown {name}"),
                    data: None,
                }),
            }
        }
    }

    fn mock_tools() -> Vec<Value> {
        vec![
            json!({"name": "status", "description": "Check status", "inputSchema": {"type": "object", "properties": {"repo": {"type": "string"}, "brief": {"type": "boolean"}}}}),
            json!({"name": "search_graph", "description": "Search graph", "inputSchema": {"type": "object", "required": ["query"], "properties": {"repo": {"type": "string"}, "query": {"type": "string"}}}}),
            json!({"name": "get_outline", "description": "Outline file", "inputSchema": {"type": "object", "required": ["path"], "properties": {"repo": {"type": "string"}, "path": {"type": "string"}}}}),
            json!({"name": "memory_record", "description": "Record memory", "inputSchema": {"type": "object", "required": ["fact"], "properties": {"repo": {"type": "string"}, "fact": {"type": "string"}}}}),
        ]
    }

    fn run_exec(session: &mut CodeModeSession, disp: &mut MockDispatcher, args: Value) -> Value {
        let resp = session.handle_call(json!(1), "execute", args, disp);
        resp.result.expect("json-rpc success")["structuredContent"].clone()
    }

    #[test]
    fn stateful_repl_persists_vars_and_supports_parallel_and_nothrow() {
        let cfg = DispatcherConfig {
            toolset: Toolset::Full,
            read_only: false,
            multi_repo: true,
            default_repo: None,
            workflow_store: None,
        };
        let mut session = CodeModeSession::new(cfg.clone(), &mock_tools()).unwrap();
        let mut disp = MockDispatcher {
            config: cfg,
            call_log: Vec::new(),
        };

        // Turn 1: declare variables, run Promise.all, implicit return
        let t1 = run_exec(
            &mut session,
            &mut disp,
            json!({
                "repo": "/work/app",
                "code": "const [s, g] = await Promise.all([cgrx.status({brief:true}), cgrx.search({query:'alpha'})]); const top = g.matches[0]; ({ freshness: s.freshness, top: top.symbol })"
            }),
        );
        assert!(t1.get("error").is_none(), "t1: {t1}");
        assert_eq!(t1["result"]["freshness"], "FRESH");
        assert_eq!(t1["result"]["top"], "alpha_fn");
        assert_eq!(t1["calls"], 2);

        // Turn 2: reuse `top` from Turn 1 + test .nothrow() + sharedMemory + cross-repo `at()`
        let t2 = run_exec(
            &mut session,
            &mut disp,
            json!({
                "code": "const o = await cgrx.outline({ path: top.path }); const bad = await cgrx.search({ query: 'boom' }).nothrow(); const mem = await cgrx.sharedMemory.record({ fact: 'ok' }); const other = await cgrx.at('/work/lib').status({}); ({ count: o.symbols.length, badOk: bad.ok, badCode: bad.error.code, memRepo: mem.repo, otherRepo: other.repo })"
            }),
        );
        assert!(t2.get("error").is_none(), "t2: {t2}");
        assert_eq!(t2["result"]["count"], 2);
        assert_eq!(t2["result"]["badOk"], false);
        assert_eq!(t2["result"]["badCode"], "cgrx.search_failed");
        assert_eq!(t2["result"]["memRepo"], "@shared");
        assert_eq!(t2["result"]["otherRepo"], "/work/lib");
        assert_eq!(t2["partial"], true);
        assert_eq!(t2["reasons"], json!(["tool_error"]));
        assert_eq!(t2["next_action"], "inspect_errors");
        let invalid = run_exec(
            &mut session,
            &mut disp,
            json!({"code":
                "await cgrx.search('invalid').nothrow()"
            }),
        );
        assert_eq!(invalid["reasons"], json!(["tool_error"]));
        assert_eq!(invalid["errors"][0]["code"], "cgrx.invalid_arguments");

        disp.call_log.clear();
        let pair = run_exec(
            &mut session,
            &mut disp,
            json!({"code":
                "(await Promise.all([cgrx.at('/b').status({}),cgrx.at('/a').status({})])).map(x=>x.repo)"
            }),
        );
        assert_eq!(pair["result"], json!(["/b", "/a"]));
        assert_eq!(
            disp.call_log.iter().map(|x| &x.0).collect::<Vec<_>>(),
            ["queued:status", "queued:status"]
        );
        disp.call_log.clear();
        run_exec(
            &mut session,
            &mut disp,
            json!({"code":
                "await Promise.all([cgrx.at('/b').status({}),cgrx.at('/a').memory.record({fact:'ordered'})])"
            }),
        );
        assert_eq!(
            disp.call_log.iter().map(|x| &x.0).collect::<Vec<_>>(),
            ["status", "memory_record"]
        );

        // Turn 3: reset clears variables
        let t3 = run_exec(&mut session, &mut disp, json!({ "reset": true }));
        assert_eq!(t3["reset"], true);
        let t4 = run_exec(&mut session, &mut disp, json!({ "code": "typeof top" }));
        assert_eq!(t4["result"], "undefined");
    }

    #[test]
    fn enforces_cpu_limit_and_recovers_cleanly() {
        let cfg = DispatcherConfig {
            toolset: Toolset::Standard,
            read_only: true,
            multi_repo: false,
            default_repo: None,
            workflow_store: None,
        };
        let mut session = CodeModeSession::new(cfg.clone(), &mock_tools()).unwrap();
        let mut disp = MockDispatcher {
            config: cfg,
            call_log: Vec::new(),
        };

        let loop_res = run_exec(
            &mut session,
            &mut disp,
            json!({ "code": "while (true) {}" }),
        );
        assert!(
            loop_res.get("error").is_some(),
            "expected interrupt: {loop_res}"
        );

        // Session must recover on next turn.
        let ok = run_exec(&mut session, &mut disp, json!({ "code": "1 + 41" }));
        assert_eq!(ok["result"], 42);
    }

    #[test]
    fn partial_flag_survives_local_js_filtering() {
        let cfg = DispatcherConfig {
            toolset: Toolset::Standard,
            read_only: false,
            multi_repo: false,
            default_repo: None,
            workflow_store: None,
        };
        let mut session = CodeModeSession::new(cfg.clone(), &mock_tools()).unwrap();
        let mut disp = MockDispatcher {
            config: cfg,
            call_log: Vec::new(),
        };

        let res = run_exec(
            &mut session,
            &mut disp,
            json!({ "code": "const g = await cgrx.search({ query: 'partial_hit' }); g.matches.length" }),
        );
        assert_eq!(res["result"], 2);
        assert_eq!(res["partial"], true);
    }
}
