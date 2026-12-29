//! Embedded QuickJS-NG stateful REPL runtime (`rquickjs`).

mod data_flow;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod edit;

use crate::catalog::{Catalog, MEMORY_ALIASES, SHORT_ALIASES};
use crate::repl_rewrite::rewrite_repl_code;
use crate::{ToolDispatcher, ToolError};
use rquickjs::{Context, Function, Runtime};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const HEAP_LIMIT_BYTES: usize = 32 * 1024 * 1024;
const STACK_LIMIT_BYTES: usize = 512 * 1024;
const CPU_LIMIT_MS: u64 = 500;
const WALL_LIMIT: Duration = Duration::from_secs(45);
const MAX_INDEX_WAIT: Duration = Duration::from_secs(120);
const MAX_CALLS_PER_TURN: usize = 24;
const MAX_STEPS_PER_TURN: usize = 64;
const MAX_INTERMEDIATE_BYTES: usize = 4 * 1024 * 1024;
const MAX_RESULT_CHARS: usize = 512 * 1024;
const MAX_CONSOLE_LOGS: usize = 32;
const MAX_CONSOLE_BYTES: usize = 16 * 1024;

struct TurnDeadline {
    deadline: Instant,
    hard_limit: Instant,
}

impl TurnDeadline {
    fn new(start: Instant) -> Self {
        let deadline = start + WALL_LIMIT;
        Self {
            deadline,
            hard_limit: deadline + MAX_INDEX_WAIT,
        }
    }

    fn expired(&self, now: Instant) -> bool {
        now > self.deadline
    }

    fn account_open(&mut self, wait: Instant, now: Instant, open: Option<(Instant, Instant)>) {
        if let Some((start, end)) = open {
            // Receive windows are disjoint even when queued indexes open in parallel.
            let blocked = end.min(now).saturating_duration_since(start.max(wait));
            self.deadline = (self.deadline + blocked).min(self.hard_limit);
        }
    }
}

#[cfg(test)]
#[test]
fn cold_open_extends_only_the_blocked_interval_and_has_a_turn_cap() {
    let start = Instant::now();
    let at = |s| start + Duration::from_secs(s);
    let mut budget = TurnDeadline::new(start);
    budget.account_open(at(0), at(46), None);
    assert!(budget.expired(at(46)));
    budget.account_open(at(0), at(72), Some((at(2), at(70))));
    assert!(!budget.expired(at(72)));
    assert!(budget.expired(at(114)));
    // Two queued reads opened concurrently. Only the second wait's tail counts.
    budget.account_open(at(72), at(85), Some((at(1), at(80))));
    assert!(!budget.expired(at(120)));
    assert!(budget.expired(at(122)));
    budget.account_open(at(85), at(90), Some((at(10), at(70))));
    assert!(budget.expired(at(122)));
    budget.account_open(at(90), at(200), Some((at(90), at(200))));
    assert!(budget.expired(at(166)));
}

#[derive(Debug)]
pub struct TurnOutcome {
    pub result: Value,
    pub logs: Vec<String>,
    pub calls: usize,
    pub reasons: BTreeSet<&'static str>,
    pub vars: Vec<String>,
    pub errors: Vec<Value>,
}

/// Shared CPU budget state consulted by the QuickJS interrupt handler.
struct CpuGuard {
    active: AtomicBool,
    started_nanos: AtomicU64,
    remaining_nanos: AtomicU64,
    epoch: Instant,
}

impl CpuGuard {
    fn new() -> Self {
        Self {
            active: AtomicBool::new(false),
            started_nanos: AtomicU64::new(0),
            remaining_nanos: AtomicU64::new(CPU_LIMIT_MS * 1_000_000),
            epoch: Instant::now(),
        }
    }

    fn reset_turn(&self) {
        self.remaining_nanos
            .store(CPU_LIMIT_MS * 1_000_000, Ordering::Relaxed);
        self.active.store(false, Ordering::Relaxed);
    }

    fn resume(&self) {
        let now = self.epoch.elapsed().as_nanos() as u64;
        self.started_nanos.store(now, Ordering::Relaxed);
        self.active.store(true, Ordering::Relaxed);
    }

    fn pause(&self) {
        if self.active.swap(false, Ordering::Relaxed) {
            let now = self.epoch.elapsed().as_nanos() as u64;
            let start = self.started_nanos.load(Ordering::Relaxed);
            let elapsed = now.saturating_sub(start);
            let rem = self.remaining_nanos.load(Ordering::Relaxed);
            self.remaining_nanos
                .store(rem.saturating_sub(elapsed), Ordering::Relaxed);
        }
    }

    fn should_interrupt(&self) -> bool {
        if !self.active.load(Ordering::Relaxed) {
            return false;
        }
        let now = self.epoch.elapsed().as_nanos() as u64;
        let start = self.started_nanos.load(Ordering::Relaxed);
        let elapsed = now.saturating_sub(start);
        elapsed >= self.remaining_nanos.load(Ordering::Relaxed)
    }
}

pub struct ReplRuntime {
    rt: Runtime,
    ctx: Context,
    guard: Arc<CpuGuard>,
    user_vars: BTreeSet<String>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    edits: edit::EditSession,
}

impl ReplRuntime {
    pub fn new(catalog: &Catalog, multi_repo: bool) -> Result<Self, String> {
        let rt = Runtime::new().map_err(|e| format!("quickjs runtime init failed: {e}"))?;
        rt.set_memory_limit(HEAP_LIMIT_BYTES);
        rt.set_max_stack_size(STACK_LIMIT_BYTES);
        let guard = Arc::new(CpuGuard::new());
        let guard_ref = Arc::clone(&guard);
        rt.set_interrupt_handler(Some(Box::new(move || guard_ref.should_interrupt())));

        let ctx = Context::full(&rt).map_err(|e| format!("quickjs context init failed: {e}"))?;
        let mut this = Self {
            rt,
            ctx,
            guard,
            user_vars: BTreeSet::new(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            edits: edit::EditSession::default(),
        };
        this.install_bootstrap(catalog, multi_repo)?;
        Ok(this)
    }

    pub fn reset(&mut self, catalog: &Catalog, multi_repo: bool) -> Result<(), String> {
        *self = Self::new(catalog, multi_repo)?;
        Ok(())
    }

    #[must_use]
    pub fn vars(&self) -> Vec<String> {
        self.user_vars.iter().take(24).cloned().collect()
    }

    fn install_bootstrap(&mut self, catalog: &Catalog, multi_repo: bool) -> Result<(), String> {
        let methods_json = serde_json::to_string(&catalog.method_names()).unwrap();
        let short_aliases: Vec<(&str, &str)> = SHORT_ALIASES
            .iter()
            .copied()
            .filter(|(_, target)| catalog.contains(target))
            .collect();
        let short_json = serde_json::to_string(&short_aliases).unwrap();
        let mem_aliases: Vec<(&str, &str)> = MEMORY_ALIASES
            .iter()
            .copied()
            .filter(|(_, target)| catalog.contains(target))
            .collect();
        let mem_json = serde_json::to_string(&mem_aliases).unwrap();
        let help_items = catalog.search("");
        let help_json = serde_json::to_string(&help_items).unwrap();
        let mut describe_map: Map<String, Value> = catalog
            .method_names()
            .into_iter()
            .filter_map(|name| catalog.describe(&name).map(|d| (name, d)))
            .collect();
        if let Some(solve) = catalog.describe("solve") {
            describe_map.insert("solve".to_owned(), solve);
        }
        let describe_json = serde_json::to_string(&describe_map).unwrap();

        let logic = include_str!("logic.js");
        let desktop = include_str!("desktop.js");
        let workflows = concat!(
            include_str!("focus.js"),
            "\n",
            include_str!("optimizer.js"),
            "\n",
            include_str!("workflows.js")
        );
        let data_flow = include_str!("data_flow.js");
        let cross_repo_graph = if multi_repo {
            include_str!("cross_repo_graph.js")
        } else {
            ""
        };
        let bootstrap = format!(
            r#"(function() {{
  "use strict";
  const METHODS = {methods_json};
  const SHORT_ALIASES = {short_json};
  const MEM_ALIASES = {mem_json};
  const HELP_ITEMS = {help_json};
  const DESCRIBE_MAP = {describe_json};
  const ALIAS_TO_CANON = Object.create(null);
  for (const [shortName, target] of SHORT_ALIASES) ALIAS_TO_CANON[shortName] = target;
  for (const [op, target] of MEM_ALIASES) {{
    ALIAS_TO_CANON["memory." + op] = target;
    ALIAS_TO_CANON["sharedMemory." + op] = target;
  }}

  class CgrxError extends Error {{
    constructor(code, message, data) {{
      super(message || code || "cgrx error");
      this.name = "CgrxError";
      this.code = code || "cgrx.error";
      if (data !== undefined) this.data = data;
    }}
  }}
  globalThis.CgrxError = CgrxError;

  let pending = new Map();
  let queue = [];
  let serial = 0;
  let logs = [];
  let logBytes = 0;

  function formatArg(v) {{
    if (typeof v === "string") return v;
    try {{ return JSON.stringify(v); }} catch {{ return String(v); }}
  }}
  function pushLog(prefix, args) {{
    if (logs.length >= {MAX_CONSOLE_LOGS} || logBytes >= {MAX_CONSOLE_BYTES}) return;
    const line = prefix + args.map(formatArg).join(" ");
    const remaining = {MAX_CONSOLE_BYTES} - logBytes;
    const clipped = line.length > remaining ? line.slice(0, remaining) + "..." : line;
    logs.push(clipped);
    logBytes += clipped.length;
  }}
  Object.defineProperty(globalThis, "console", {{
    value: Object.freeze({{
      log: (...a) => pushLog("", a),
      info: (...a) => pushLog("", a),
      warn: (...a) => pushLog("[warn] ", a),
      error: (...a) => pushLog("[error] ", a),
    }}),
    writable: false,
    configurable: false,
  }});

  function enqueue(method, args, repoOverride) {{
    const p = new Promise((resolve, reject) => {{
      if (++serial > {MAX_CALLS_PER_TURN}) {{
        reject(new CgrxError("call_limit", "exceeded max {MAX_CALLS_PER_TURN} CGRX calls per turn"));
        return;
      }}
      pending.set(serial, {{ resolve, reject }});
      queue.push({{
        id: serial,
        method,
        args: args === undefined || args === null ? {{}} : args,
        repoOverride: repoOverride || null,
      }});
    }});
    p.nothrow = () => p.then(
      (value) => ({{ ok: true, value }}),
      (err) => ({{
        ok: false,
        error: {{
          code: err && err.code ? err.code : "cgrx.error",
          message: err && err.message ? err.message : String(err),
          ...(err && err.data !== undefined ? {{ data: err.data }} : {{}}),
        }},
      }}),
    );
    return p;
  }}

  function makeMemoryProxy(repoOverride) {{
    const m = Object.create(null);
    for (const [op, target] of MEM_ALIASES) {{
      m[op] = (args) => enqueue(target, args, repoOverride);
    }}
    return Object.freeze(m);
  }}

  function makeCgrxProxy(repoOverride) {{
    const obj = Object.create(null);
    for (const name of METHODS) {{
      obj[name] = (args) => enqueue(name, args, repoOverride);
    }}
    for (const [shortName, target] of SHORT_ALIASES) {{
      obj[shortName] = (args) => enqueue(target, args, repoOverride);
    }}
    obj.memory = makeMemoryProxy(repoOverride);
    obj.sharedMemory = makeMemoryProxy("@shared");
    {workflows}
    {cross_repo_graph}
    {data_flow}
    if (obj.computer && METHODS.length > 1) {{
      {desktop}
      {logic}
    }}
    obj.at = (repo) => {{
      if (typeof repo !== "string" || !repo.length) {{
        throw new CgrxError("invalid_repo", "cgrx.at(repo) requires a non-empty path");
      }}
      return makeCgrxProxy(repo);
    }};
    obj.help = (query = "") => {{
      const q = String(query || "").trim().toLowerCase();
      if (!q) return {{ methods: HELP_ITEMS }};
      const terms = q.split(/[\s._-]+/).filter(Boolean);
      const filtered = HELP_ITEMS.filter((item) => {{
        const hay = (item.method + " " + (item.alias || "") + " " + item.category + " " + (item.summary || "")).toLowerCase();
        return terms.every((t) => hay.includes(t));
      }});
      return {{ methods: filtered }};
    }};
    obj.describe = (method) => {{
      const clean = String(method || "").trim().replace(/^(api\.)?cgrx\./, "");
      const canon = DESCRIBE_MAP[clean] ? clean : ALIAS_TO_CANON[clean];
      return canon ? DESCRIBE_MAP[canon] : null;
    }};
    return Object.freeze(obj);
  }}

  const rootCgrx = makeCgrxProxy(null);
  Object.defineProperty(globalThis, "cgrx", {{
    value: rootCgrx,
    writable: false,
    configurable: false,
  }});
  Object.defineProperty(globalThis, "api", {{
    value: Object.freeze({{ cgrx: rootCgrx }}),
    writable: false,
    configurable: false,
  }});
  const BUILTIN_GLOBALS = new Set(Object.keys(globalThis));

  let turnComplete = false;
  let turnValue = undefined;
  let turnError = null;

  globalThis.__cgrx_start = (fn, inputJson) => {{
    pending = new Map();
    queue = [];
    serial = 0;
    logs = [];
    logBytes = 0;
    turnComplete = false;
    turnValue = undefined;
    turnError = null;
    const input = JSON.parse(inputJson);
    Promise.resolve()
      .then(() => fn(input))
      .then(
        (v) => {{ turnComplete = true; turnValue = v; }},
        (e) => {{
          turnComplete = true;
          turnError = {{
            code: e && e.code ? String(e.code) : "guest_error",
            message: e && e.message ? String(e.message) : String(e),
          }};
        }},
      );
  }};

  globalThis.__cgrx_deliver = (repliesJson) => {{
    const replies = JSON.parse(repliesJson);
    for (const r of replies) {{
      const entry = pending.get(r.id);
      if (!entry) continue;
      pending.delete(r.id);
      if (r.ok) {{
        entry.resolve(r.data);
      }} else {{
        entry.reject(new CgrxError(r.error.code, r.error.message, r.error.data));
      }}
    }}
  }};

  globalThis.__cgrx_poll = () => {{
    const requests = queue;
    queue = [];
    let serializedResult = null;
    if (turnComplete && !turnError) {{
      if (turnValue === undefined) {{
        serializedResult = "null";
      }} else {{
        try {{
          serializedResult = JSON.stringify(turnValue);
          if (serializedResult === undefined) serializedResult = "null";
        }} catch (e) {{
          turnError = {{ code: "non_serializable_result", message: String(e) }};
        }}
      }}
    }}
    let liveVars = Object.keys(globalThis).filter(
      (k) => !BUILTIN_GLOBALS.has(k) && !k.startsWith("__cgrx_"),
    );
    return JSON.stringify({{
      complete: turnComplete,
      error: turnError,
      resultJson: serializedResult,
      logs: turnComplete ? logs : [],
      liveVars: turnComplete ? liveVars : [],
      requests,
      waiting: pending.size,
    }});
  }};
}})();"#,
        );

        self.ctx.with(|ctx| {
            let count = rquickjs::Function::new(ctx.clone(), |text: String| {
                if text.len() > 262144 {
                    return None;
                }
                cgrx_capsule::Tokenizer::o200k_base()
                    .ok()
                    .map(|t| t.count(&text))
            })
            .map_err(|e| e.to_string())?;
            ctx.globals()
                .set("__cgrx_count", count)
                .map_err(|e| e.to_string())?;
            let digest = rquickjs::Function::new(ctx.clone(), |text: String| {
                use sha2::{Digest, Sha256};
                format!("{:x}", Sha256::digest(text.as_bytes()))
            })
            .map_err(|e| e.to_string())?;
            ctx.globals()
                .set("__cgrx_digest", digest)
                .map_err(|e| e.to_string())?;
            let parse_flow = rquickjs::Function::new(ctx.clone(), data_flow::parse)
                .map_err(|e| e.to_string())?;
            ctx.globals()
                .set("__cgrx_parse_flow", parse_flow)
                .map_err(|e| e.to_string())?;
            ctx.eval::<(), _>(bootstrap.as_str()).map_err(|e| {
                let detail = format_js_exception(&ctx, e);
                format!("code-mode bootstrap failed: {detail}")
            })
        })
    }

    pub fn execute_turn(
        &mut self,
        code: &str,
        input: &Value,
        default_repo: Option<&str>,
        catalog: &Catalog,
        dispatcher: &mut dyn ToolDispatcher,
    ) -> Result<TurnOutcome, String> {
        let rewritten = rewrite_repl_code(code)?;
        let input_json = serde_json::to_string(input).map_err(|e| e.to_string())?;

        self.guard.reset_turn();
        let mut budget = TurnDeadline::new(Instant::now());
        let mut total_calls = 0usize;
        let mut total_intermediate_bytes = 0usize;
        let mut reasons = BTreeSet::new();
        let mut recorded_errors: Vec<Value> = Vec::new();
        // Track repos already refreshed during this atomic execute turn so
        // Promise.all / multi-step scripts avoid redundant git status spawns.
        let mut refreshed_repos: BTreeSet<String> = BTreeSet::new();

        // Compile & kick off the async turn function.
        self.guard.resume();
        let start_res: Result<(), String> = self.ctx.with(|ctx| {
            let func: Function = ctx
                .eval(rewritten.source.as_str())
                .map_err(|e| format!("syntax_error: {}", format_js_exception(&ctx, e)))?;
            let start_fn: Function = ctx
                .globals()
                .get("__cgrx_start")
                .map_err(|e| format!("runtime_corrupt: {e}"))?;
            start_fn
                .call::<_, ()>((func, input_json.as_str()))
                .map_err(|e| format!("guest_error: {}", format_js_exception(&ctx, e)))?;
            Ok(())
        });
        self.drain_jobs()?;
        self.guard.pause();
        start_res?;

        let mut pending_replies: Vec<Value> = Vec::new();
        for _step in 0..MAX_STEPS_PER_TURN {
            if budget.expired(Instant::now()) {
                return Err("timed_out".to_owned());
            }

            if !pending_replies.is_empty() {
                let replies_json = serde_json::to_string(&pending_replies).unwrap();
                pending_replies.clear();
                self.guard.resume();
                let deliver_res: Result<(), String> = self.ctx.with(|ctx| {
                    let deliver_fn: Function = ctx
                        .globals()
                        .get("__cgrx_deliver")
                        .map_err(|e| format!("runtime_corrupt: {e}"))?;
                    deliver_fn
                        .call::<_, ()>((replies_json.as_str(),))
                        .map_err(|e| format!("guest_error: {}", format_js_exception(&ctx, e)))
                });
                if let Err(err) = deliver_res {
                    self.guard.pause();
                    return Err(err);
                }
                if let Err(err) = self.drain_jobs() {
                    self.guard.pause();
                    return Err(err);
                }
                self.guard.pause();
            }

            self.guard.resume();
            let state_json: String = self.ctx.with(|ctx| {
                let poll_fn: Function = ctx
                    .globals()
                    .get("__cgrx_poll")
                    .map_err(|e| format!("runtime_corrupt: {e}"))?;
                poll_fn
                    .call::<_, String>(())
                    .map_err(|e| format!("guest_error: {}", format_js_exception(&ctx, e)))
            })?;
            self.guard.pause();

            let state: Value =
                serde_json::from_str(&state_json).map_err(|e| format!("bridge_error: {e}"))?;

            if state["complete"].as_bool() == Some(true) {
                self.user_vars.clear();
                if let Some(vars) = state["liveVars"].as_array() {
                    for v in vars.iter().filter_map(Value::as_str) {
                        self.user_vars.insert(v.to_owned());
                    }
                }
                if let Some(err) = state.get("error").filter(|v| !v.is_null()) {
                    let code = err["code"].as_str().unwrap_or("guest_error");
                    let msg = err["message"].as_str().unwrap_or("execution failed");
                    return Err(format!("{code}: {msg}"));
                }
                if state["waiting"].as_u64().unwrap_or(0) > 0 {
                    return Err(
                        "unawaited_calls: returned while CGRX calls were still pending".to_owned(),
                    );
                }
                let result_str = state["resultJson"].as_str().unwrap_or("null");
                if result_str.len() > MAX_RESULT_CHARS {
                    return Err(format!(
                        "result_too_large: serialized result exceeds {MAX_RESULT_CHARS} bytes; filter in JS before returning"
                    ));
                }
                let result: Value = serde_json::from_str(result_str).unwrap_or(Value::Null);
                let logs: Vec<String> = state["logs"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                return Ok(TurnOutcome {
                    result,
                    logs,
                    calls: total_calls,
                    reasons,
                    vars: self.vars(),
                    errors: recorded_errors,
                });
            }

            let requests = state["requests"].as_array().cloned().unwrap_or_default();
            if requests.is_empty() {
                // One more microtask drain in case promises are chained without external I/O.
                self.guard.resume();
                let progressed = self.drain_jobs()?;
                self.guard.pause();
                if !progressed {
                    return Err("unresolved_promise: script did not settle".to_owned());
                }
                continue;
            }

            if total_calls + requests.len() > MAX_CALLS_PER_TURN {
                return Err(format!(
                    "call_limit: exceeded {MAX_CALLS_PER_TURN} calls per turn"
                ));
            }

            let mut calls = Vec::with_capacity(requests.len());
            for req in requests {
                if budget.expired(Instant::now()) {
                    return Err("timed_out".to_owned());
                }
                let req_id = req["id"].as_u64().unwrap_or(0);
                let method = req["method"].as_str().unwrap_or("");
                let repo_override = req["repoOverride"].as_str();
                total_calls += 1;
                let mut args_map = match req["args"].as_object() {
                    Some(map) => map.clone(),
                    None => {
                        let error = json!({"code": "cgrx.invalid_arguments", "message": "arguments must be an object"});
                        reasons.insert("tool_error");
                        recorded_errors.push(error.clone());
                        pending_replies.push(json!({
                            "id": req_id,
                            "ok": false,
                            "error": error
                        }));
                        continue;
                    }
                };

                let spec = match catalog.validate_call(method, &args_map) {
                    Ok(spec) => spec,
                    Err(reason) => {
                        reasons.insert("tool_error");
                        let err_obj = json!({ "code": "cgrx.denied", "message": reason });
                        recorded_errors.push(err_obj.clone());
                        pending_replies
                            .push(json!({ "id": req_id, "ok": false, "error": err_obj }));
                        continue;
                    }
                };

                // Bind repo for multi-repo or explicit repo override (e.g. `@shared` or `cgrx.at(...)`).
                if let Some(override_repo) = repo_override {
                    args_map.insert("repo".to_owned(), Value::String(override_repo.to_owned()));
                } else if dispatcher.config().multi_repo && !args_map.contains_key("repo") {
                    if let Some(repo) = default_repo {
                        args_map.insert("repo".to_owned(), Value::String(repo.to_owned()));
                    } else {
                        reasons.insert("tool_error");
                        let err_obj = json!({
                            "code": "cgrx.missing_repo",
                            "message": "pass repo to execute or call cgrx.at('/abs/repo')"
                        });
                        recorded_errors.push(err_obj.clone());
                        pending_replies
                            .push(json!({ "id": req_id, "ok": false, "error": err_obj }));
                        continue;
                    }
                }

                let repo_key = args_map
                    .get("repo")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let may_mutate_files = spec.conditional_effect
                    && args_map.get("run").and_then(Value::as_bool) == Some(true);
                calls.push((
                    req_id,
                    spec,
                    Value::Object(args_map),
                    repo_key,
                    may_mutate_files,
                    None,
                ));
            }

            // Only independent graph reads may be in flight together. Keep refresh pins,
            // writes and conditional effects ordered for every other group.
            let mut repos = BTreeSet::new();
            if calls.len() > 1
                && calls.iter().all(|(_, spec, _, repo, _, _)| {
                    !spec.effect
                        && !spec.conditional_effect
                        && repos.insert(repo.clone())
                        && matches!(
                            spec.name.as_str(),
                            "status"
                                | "search_graph"
                                | "get_outline"
                                | "find_usages"
                                | "trace_path"
                                | "get_code_snippet"
                        )
                })
            {
                for (_, spec, args, repo, _, pending) in &mut calls {
                    *pending =
                        dispatcher.queue_read(&spec.name, args, refreshed_repos.contains(repo));
                }
            }

            for (req_id, spec, args, repo_key, may_mutate_files, pending) in calls {
                let wait = Instant::now();
                if budget.expired(wait) {
                    return Err("timed_out".to_owned());
                }
                let skip_refresh = !may_mutate_files && refreshed_repos.contains(&repo_key);
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                let native_edit = edit::is_edit(&spec.name);
                #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                let native_edit = false;
                let result = match pending {
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    None if native_edit => {
                        if spec.effect {
                            refreshed_repos.clear();
                        }
                        self.edits
                            .call(&spec.name, args, input, default_repo, dispatcher)
                    }
                    Some(receive) => receive(),
                    None => dispatcher.call_underlying_tool(&spec.name, args, skip_refresh),
                };
                budget.account_open(wait, Instant::now(), dispatcher.last_index_open());
                match result {
                    Ok(outcome) => {
                        if may_mutate_files {
                            refreshed_repos.remove(&repo_key);
                        } else if !native_edit
                            && !matches!(spec.name.as_str(), "computer" | "browser")
                            && !spec.name.starts_with("memory_")
                        {
                            // Memory-only calls can bypass the graph refresh entirely.
                            refreshed_repos.insert(repo_key);
                        }
                        let bytes = serde_json::to_string(&outcome.data)
                            .map(|s| s.len())
                            .unwrap_or(0);
                        total_intermediate_bytes += bytes;
                        if total_intermediate_bytes > MAX_INTERMEDIATE_BYTES {
                            return Err(format!(
                                "intermediate_limit: aggregate tool payloads exceeded {MAX_INTERMEDIATE_BYTES} bytes"
                            ));
                        }
                        collect_reasons(&outcome.data, outcome.partial, &mut reasons);
                        pending_replies.push(json!({
                            "id": req_id,
                            "ok": true,
                            "data": outcome.data
                        }));
                    }
                    Err(ToolError {
                        code,
                        message,
                        data,
                    }) => {
                        reasons.insert("tool_error");
                        let mut err_obj = json!({ "code": code, "message": message });
                        if let Some(d) = data {
                            err_obj["data"] = d;
                        }
                        recorded_errors.push(err_obj.clone());
                        pending_replies.push(json!({
                            "id": req_id,
                            "ok": false,
                            "error": err_obj
                        }));
                    }
                }
            }
        }

        Err("step_limit: script exceeded maximum async turns".to_owned())
    }

    fn drain_jobs(&self) -> Result<bool, String> {
        let had_pending = self.rt.is_job_pending();
        self.ctx.with(|ctx| {
            ctx.drain_jobs().map_err(|_| {
                if self.guard.should_interrupt() {
                    "cpu_limit: script interrupted after 500ms guest CPU time".to_owned()
                } else {
                    "guest_error: pending job failed".to_owned()
                }
            })
        })?;
        Ok(had_pending)
    }
}

fn format_js_exception(ctx: &rquickjs::Ctx<'_>, err: rquickjs::Error) -> String {
    if matches!(err, rquickjs::Error::Exception) {
        let exc = ctx.catch();
        if let Some(obj) = exc.as_object() {
            let msg: Option<String> = obj.get("message").ok();
            let name: Option<String> = obj.get("name").ok();
            if let Some(m) = msg {
                return match name {
                    Some(n) if !n.is_empty() => format!("{n}: {m}"),
                    _ => m,
                };
            }
        }
        if let Some(s) = exc.as_string().and_then(|s| s.to_string().ok()) {
            return s;
        }
    }
    err.to_string()
}

fn collect_reasons(data: &Value, partial: bool, reasons: &mut BTreeSet<&'static str>) {
    if data.pointer("/page/has_more") == Some(&Value::Bool(true)) {
        reasons.insert("pagination");
    } else if data["truncated"] == true || data["more"] == true || data["hints_truncated"] == true {
        reasons.insert("truncation");
    }
    if data["errors"]
        .as_array()
        .is_some_and(|errors| !errors.is_empty())
    {
        reasons.insert("tool_error");
    }
    if partial
        || data["partial"] == true
        || matches!(data["status"].as_str(), Some("inconclusive" | "partial"))
    {
        reasons.insert("incomplete");
    }
}
